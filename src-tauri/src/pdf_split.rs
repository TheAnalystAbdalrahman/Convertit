//! Extracts page ranges of one PDF into new PDFs next to it (#26), one file per range.
//!
//! A range is a first page and, unless it runs to the end, a last page: `1-3`, `5` or `8-`.
//! Ranges may overlap. Each one is its own job, so a batch keeps the parts already saved when
//! it is cancelled. A job reads the source's page count, refuses a range past the end,
//! copies the pages into a reserved temporary file with
//!
//! ```text
//! qpdf --no-warn --empty --pages --file=<source> --range=<first>-<last> -- <temporary file>
//! ```
//!
//! checks that it holds exactly those pages, and publishes it as `<stem> pages 1-3.pdf` or
//! `<stem> page 5.pdf`, or the first free name after it. The source is only read.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::convert_job::{self, CancelWatch, JobEnd, JobUpdate};
use crate::engine_process::{self, Limits};
use crate::free_space;
use crate::media_split;
use crate::output_file::{PublishError, ReservedOutput};
use crate::pdf_engine::PdfEngine;
use crate::pdf_info::{self, PdfError};

/// The most ranges one split may produce.
pub const MAX_RANGES: usize = 1000;

/// Copying pages renders nothing, so even a very long document finishes well within this.
const SPLIT_LIMITS: Limits = Limits {
    timeout: Duration::from_secs(30 * 60),
    max_stdout: 64 * 1024,
    max_stderr: 256 * 1024,
};

/// Pages `first` to `last` of a PDF, 1-based; `last: None` runs to the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PageRange {
    pub first: u32,
    pub last: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RangeError {
    /// No range was given.
    None,
    /// More than [`MAX_RANGES`].
    TooMany,
    /// Page 0: pages count from 1.
    Zero(PageRange),
    /// A range that ends before it starts.
    Reversed(PageRange),
    /// A page after the last one.
    PastEnd { page: u32, pages: u32 },
}

impl fmt::Display for RangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("Choose at least one range of pages."),
            Self::TooMany => write!(
                f,
                "A PDF can be split into at most {MAX_RANGES} files at a time."
            ),
            Self::Zero(_) => f.write_str("Pages are counted from 1."),
            Self::Reversed(range) => write!(
                f,
                "The range {}-{} ends before it starts.",
                range.first,
                range.last.unwrap_or_default()
            ),
            Self::PastEnd { page, pages: 1 } => {
                write!(f, "There is no page {page}: this PDF has 1 page.")
            }
            Self::PastEnd { page, pages } => {
                write!(f, "There is no page {page}: this PDF has {pages} pages.")
            }
        }
    }
}

impl std::error::Error for RangeError {}

/// Checks `ranges` without the page count: how many, page 0 and reversed ranges.
pub fn check_ranges(ranges: &[PageRange]) -> Result<(), RangeError> {
    if ranges.is_empty() {
        return Err(RangeError::None);
    }
    if ranges.len() > MAX_RANGES {
        return Err(RangeError::TooMany);
    }
    for &range in ranges {
        if range.first == 0 || range.last == Some(0) {
            return Err(RangeError::Zero(range));
        }
        if range.last.is_some_and(|last| last < range.first) {
            return Err(RangeError::Reversed(range));
        }
    }
    Ok(())
}

/// The first and last page of `range` in a PDF with `pages` pages.
pub fn resolve(range: PageRange, pages: u32) -> Result<(u32, u32), RangeError> {
    check_ranges(&[range])?;
    let last = range.last.unwrap_or(pages);
    if range.first > pages {
        return Err(RangeError::PastEnd {
            page: range.first,
            pages,
        });
    }
    if last > pages {
        return Err(RangeError::PastEnd { page: last, pages });
    }
    Ok((range.first, last))
}

/// The name of the file holding `first` to `last` of `stem`: `report pages 1-3.pdf` or
/// `report page 5.pdf`, shortened as [`media_split::named_part`] does.
pub fn part_name(stem: &str, first: u32, last: u32) -> String {
    let pages = if first == last {
        format!("page {first}")
    } else {
        format!("pages {first}-{last}")
    };
    media_split::named_part(stem, &pages, "pdf")
}

/// The fixed argument vector for copying `first` to `last` of `source` into `output`.
pub fn split_args(
    source: &Path,
    first: u32,
    last: u32,
    output: &Path,
) -> Result<Vec<OsString>, PdfError> {
    let mut file = OsString::from("--file=");
    file.push(pdf_info::engine_path(source)?);
    Ok(vec![
        "--no-warn".into(),
        "--empty".into(),
        "--pages".into(),
        file,
        format!("--range={first}-{last}").into(),
        "--".into(),
        pdf_info::engine_path(output)?.into_os_string(),
    ])
}

/// Copies `range` of `source` into a new PDF next to it. `reserved` is told about the
/// temporary output before qpdf writes to it, so a crash leaves it recorded for cleanup.
pub fn run(
    qpdf: &PdfEngine,
    source: &Path,
    range: PageRange,
    cancel: &AtomicBool,
    reserved: &mut dyn FnMut(&ReservedOutput) -> Result<(), String>,
    report: &mut dyn FnMut(JobUpdate),
) -> JobEnd {
    let cancelled = || cancel.load(Ordering::SeqCst);
    let stop = |message: String| {
        if cancelled() {
            JobEnd::Cancelled { cleaned: true }
        } else {
            JobEnd::Failed {
                message,
                cleaned: true,
            }
        }
    };
    let pages = match pdf_info::page_count_watched(qpdf, source, &mut CancelWatch(cancel)) {
        Ok(info) => info.pages,
        Err(error) => return stop(error.to_string()),
    };
    let (first, last) = match resolve(range, pages) {
        Ok(pages) => pages,
        Err(error) => return stop(error.to_string()),
    };
    let Some(dir) = source.parent() else {
        return stop("The file has no folder.".into());
    };
    // The part holds some of the source's pages: at most about as large as the source.
    if let Err(message) = free_space::check(dir, fs::metadata(source).ok().map(|m| m.len())) {
        return stop(message);
    }
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }
    let not_created =
        |error: PublishError| format!("The part could not be created next to the file. {error}");
    let mut reservation = match ReservedOutput::create(dir) {
        Ok(reservation) => reservation,
        Err(error) => return stop(not_created(error)),
    };
    if let Err(message) = reserved(&reservation) {
        return convert_job::discard(reservation, cancel, message);
    }
    if let Err(error) = reservation.keep() {
        return convert_job::discard(reservation, cancel, not_created(error));
    }
    let reserved = reservation;
    let args = match split_args(source, first, last, reserved.temp_path()) {
        Ok(args) => args,
        Err(error) => return convert_job::discard(reserved, cancel, error.to_string()),
    };

    report(JobUpdate::Cutting);
    let run = engine_process::run_engine_watched(
        &qpdf.qpdf(),
        &args,
        &SPLIT_LIMITS,
        &mut CancelWatch(cancel),
    );
    match run {
        // 3: done, with warnings about a file qpdf repaired as it read it.
        Ok(output) if matches!(output.status.code(), Some(0 | 3)) => {}
        Ok(_) => {
            return convert_job::discard(
                reserved,
                cancel,
                "The PDF engine could not copy these pages.".into(),
            );
        }
        Err(error) => {
            return convert_job::discard(reserved, cancel, PdfError::Run(error).to_string());
        }
    }
    if cancelled() {
        return convert_job::discard(reserved, cancel, String::new());
    }

    report(JobUpdate::Validating);
    let expected = last - first + 1;
    let checked =
        pdf_info::page_count_watched(qpdf, reserved.temp_path(), &mut CancelWatch(cancel));
    let message = match checked {
        Ok(info) if info.pages == expected => None,
        Ok(info) => Some(format!(
            "The new PDF has {} pages instead of {expected}, so it was not kept.",
            info.pages
        )),
        Err(error) => Some(format!("The new PDF could not be checked. {error}")),
    };
    if let Some(message) = message {
        return convert_job::discard(reserved, cancel, message);
    }
    if cancelled() {
        return convert_job::discard(reserved, cancel, String::new());
    }
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    // Planned from a name in another folder, so the planner does not skip the name as the
    // source's own.
    let named = PathBuf::from("parts").join(part_name(&stem, first, last));
    convert_job::publish_planned(reserved, dir, &named, "pdf")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_info::test_pdf::{self, TempDir, pages_of};

    fn range(first: u32, last: Option<u32>) -> PageRange {
        PageRange { first, last }
    }

    /// A small deterministic generator, so property checks need no extra crate and fail
    /// the same way every run.
    struct Numbers(u64);

    impl Numbers {
        fn below(&mut self, end: u32) -> u32 {
            // xorshift64
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % u64::from(end)) as u32
        }
    }

    #[test]
    fn any_range_resolves_inside_the_pdf_or_says_why_not() {
        let mut numbers = Numbers(0x9E37_79B9_7F4A_7C15);
        // Each planned name, with the pages it was planned for: two different ranges never
        // share one.
        let mut planned = std::collections::HashMap::new();
        for _ in 0..20_000 {
            let pages = 1 + numbers.below(50);
            let first = numbers.below(60);
            let last = match numbers.below(3) {
                0 => None,
                _ => Some(numbers.below(60)),
            };
            let range = range(first, last);
            match resolve(range, pages) {
                Ok((from, to)) => {
                    // A resolved range is never empty, reversed or past the end.
                    assert!(
                        1 <= from && from <= to && to <= pages,
                        "{range:?} of {pages}"
                    );
                    assert_eq!(from, first);
                    assert_eq!(to, last.unwrap_or(pages));
                    let name = part_name("a", from, to);
                    let expected = if from == to {
                        format!("a page {from}.pdf")
                    } else {
                        format!("a pages {from}-{to}.pdf")
                    };
                    assert_eq!(name, expected);
                    let earlier = planned.insert(name.clone(), (from, to));
                    assert!(
                        earlier.is_none_or(|earlier| earlier == (from, to)),
                        "{name} planned for {earlier:?} and {from}-{to}"
                    );
                }
                Err(RangeError::Zero(_)) => assert!(first == 0 || last == Some(0)),
                Err(RangeError::Reversed(_)) => {
                    assert!(first > 0 && last.is_some_and(|last| last > 0 && last < first))
                }
                Err(RangeError::PastEnd { page, pages: of }) => {
                    assert_eq!(of, pages);
                    assert!(page > pages && (page == first || Some(page) == last));
                }
                Err(other) => panic!("{other:?} for one range"),
            }
        }
    }

    #[test]
    fn ranges_are_checked_before_and_against_the_page_count() {
        assert_eq!(check_ranges(&[]), Err(RangeError::None));
        assert_eq!(
            check_ranges(&vec![range(1, None); MAX_RANGES + 1]),
            Err(RangeError::TooMany)
        );
        assert!(check_ranges(&vec![range(1, Some(1)); MAX_RANGES]).is_ok());
        assert_eq!(
            check_ranges(&[range(0, Some(2))]),
            Err(RangeError::Zero(range(0, Some(2))))
        );
        assert_eq!(
            check_ranges(&[range(1, Some(2)), range(5, Some(3))]),
            Err(RangeError::Reversed(range(5, Some(3))))
        );
        assert_eq!(resolve(range(8, None), 12), Ok((8, 12)));
        assert_eq!(resolve(range(1, Some(12)), 12), Ok((1, 12)));
        assert_eq!(resolve(range(1, None), 1), Ok((1, 1)));
        assert_eq!(
            resolve(range(13, None), 12),
            Err(RangeError::PastEnd {
                page: 13,
                pages: 12
            })
        );
        assert_eq!(
            resolve(range(3, Some(14)), 12),
            Err(RangeError::PastEnd {
                page: 14,
                pages: 12
            })
        );
        assert_eq!(
            RangeError::PastEnd { page: 2, pages: 1 }.to_string(),
            "There is no page 2: this PDF has 1 page."
        );
        assert_eq!(
            RangeError::Reversed(range(5, Some(3))).to_string(),
            "The range 5-3 ends before it starts."
        );
    }

    #[test]
    fn parts_are_named_after_their_pages() {
        assert_eq!(part_name("report", 1, 3), "report pages 1-3.pdf");
        assert_eq!(part_name("report", 5, 5), "report page 5.pdf");
        let long = part_name(&"ü".repeat(300), 1, 20_000);
        assert!(long.ends_with(" pages 1-20000.pdf"), "{long}");
        assert!(long.encode_utf16().count() <= 255 - 8);
    }

    #[test]
    fn arguments_name_the_file_and_its_range() {
        let args = split_args(
            Path::new(r"\\?\C:\docs\1-3.pdf"),
            2,
            4,
            Path::new(r"\\?\C:\docs\.convertit-1-2.part"),
        )
        .unwrap();
        let expected: Vec<OsString> = [
            "--no-warn",
            "--empty",
            "--pages",
            r"--file=C:\docs\1-3.pdf",
            "--range=2-4",
            "--",
            r"C:\docs\.convertit-1-2.part",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        assert_eq!(args, expected);
    }

    fn split(engine: &PdfEngine, source: &Path, range: PageRange) -> (JobEnd, Vec<JobUpdate>) {
        let mut updates = Vec::new();
        let end = run(
            engine,
            source,
            range,
            &AtomicBool::new(false),
            &mut |_| Ok(()),
            &mut |update| updates.push(update),
        );
        (end, updates)
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".part"))
            .collect()
    }

    #[test]
    fn real_engine_cancelled_split_keeps_finished_parts_and_leaves_the_source() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("split-cancel");
        let big = temp.0.join("big.pdf");
        // Copying 80,000 pages keeps qpdf busy for several seconds.
        fs::write(&big, test_pdf::build(80_000, true)).unwrap();
        let before = fs::read(&big).unwrap();
        // A batch as the Split page starts one: a one-page part that finishes, then every
        // page, cancelled with Cancel all while qpdf is writing it.
        let ranges = [range(1, Some(1)), range(1, None)];
        let jobs = convert_job::ActiveJob::default();
        let slot = jobs.begin(ranges.len()).unwrap();
        let ends = std::sync::Mutex::new(ranges.map(|_| None::<JobEnd>).to_vec());
        let ended = AtomicBool::new(false);
        let cancelled_at = std::sync::Mutex::new(None);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                // Cancels only once qpdf has written part of the whole copy, so it is still
                // running when the cancel arrives.
                while !ended.load(Ordering::SeqCst) {
                    let writing = fs::read_dir(&temp.0).unwrap().any(|entry| {
                        let entry = entry.unwrap();
                        entry.file_name().to_string_lossy().ends_with(".part")
                            && entry.metadata().is_ok_and(|data| data.len() > 0)
                    });
                    if writing && ends.lock().unwrap()[0].is_some() {
                        *cancelled_at.lock().unwrap() = Some(std::time::Instant::now());
                        assert!(jobs.cancel(slot.id));
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            crate::batch::run_all(ranges.len(), 1, |item| {
                let end = run(
                    &engine,
                    &big,
                    ranges[item],
                    &slot.cancel[item],
                    &mut |_| Ok(()),
                    &mut |_| {},
                );
                ends.lock().unwrap()[item] = Some(end);
            });
            ended.store(true, Ordering::SeqCst);
        });
        let finished = std::time::Instant::now();
        slot.release();
        let ends = ends.into_inner().unwrap();
        let Some(JobEnd::Finished { output, .. }) = &ends[0] else {
            panic!("{:?}", ends[0]);
        };
        assert_eq!(ends[1], Some(JobEnd::Cancelled { cleaned: true }));
        // qpdf was stopped, not waited for.
        let cancelled_at = cancelled_at.into_inner().unwrap().expect("never cancelled");
        let stopping = finished.duration_since(cancelled_at);
        assert!(stopping < Duration::from_secs(5), "{stopping:?}");
        // The finished part stays, whole; nothing else is left but the source.
        assert_eq!(pages_of(&engine, output).len(), 1);
        assert!(leftovers(&temp.0).is_empty());
        let mut names: Vec<_> = walk(&temp.0);
        names.sort();
        let mut expected = vec![big.clone(), output.clone()];
        expected.sort();
        assert_eq!(names, expected);
        assert_eq!(fs::read(&big).unwrap(), before);
    }

    /// Every file under `dir`, at any depth.
    fn walk(dir: &Path) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .unwrap()
            .flat_map(|entry| {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path)
                } else {
                    vec![path]
                }
            })
            .collect()
    }

    #[test]
    fn real_engine_gives_every_repeated_range_its_own_file() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("split-repeat");
        let source = temp.0.join("a.pdf");
        fs::write(&source, test_pdf::sized(&[(201, 0), (202, 0), (203, 0)])).unwrap();
        // The same range, an equal one written another way, and overlapping ones: no two
        // outputs share a name, and none replaces another.
        let ranges = [
            range(1, Some(2)),
            range(1, Some(2)),
            range(2, Some(3)),
            range(2, None),
            range(3, Some(3)),
            range(3, None),
        ];
        let mut outputs = Vec::new();
        for range in ranges {
            let mut updates = Vec::new();
            let end = run(
                &engine,
                &source,
                range,
                &AtomicBool::new(false),
                &mut |_| Ok(()),
                &mut |update| updates.push(update),
            );
            let JobEnd::Finished { output, .. } = end else {
                panic!("{range:?}: {end:?}")
            };
            outputs.push(output.file_name().unwrap().to_string_lossy().into_owned());
        }
        assert_eq!(
            outputs,
            [
                "a pages 1-2.pdf",
                "a pages 1-2 (1).pdf",
                "a pages 2-3.pdf",
                "a pages 2-3 (1).pdf",
                "a page 3.pdf",
                "a page 3 (1).pdf",
            ]
        );
        let widths: Vec<_> = outputs
            .iter()
            .map(|name| pages_of(&engine, &temp.0.join(name)))
            .collect();
        assert_eq!(widths[1], [(201.0, 0), (202.0, 0)]);
        assert_eq!(widths[3], [(202.0, 0), (203.0, 0)]);
        assert_eq!(widths[5], [(203.0, 0)]);
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 1 + ranges.len());
    }

    #[test]
    fn real_engine_never_gives_two_parts_of_any_batch_one_file() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("split-batches");
        let source = temp.0.join("a.pdf");
        let widths = [(201, 0), (202, 0), (203, 0), (204, 0)];
        fs::write(&source, test_pdf::sized(&widths)).unwrap();
        let mut numbers = Numbers(0x2545_F491_4F6C_DD1D);
        let mut made = Vec::new();
        // Random batches into one folder, three parts at a time as the Split page runs
        // them, so equal and overlapping ranges race for the same names.
        for _ in 0..6 {
            let ranges: Vec<_> = (0..2 + numbers.below(4))
                .map(|_| {
                    let first = 1 + numbers.below(4);
                    let last = match numbers.below(3) {
                        0 => None,
                        _ => Some(first + numbers.below(5 - first)),
                    };
                    range(first, last)
                })
                .collect();
            let ends = std::sync::Mutex::new(
                (0..ranges.len())
                    .map(|_| None::<JobEnd>)
                    .collect::<Vec<_>>(),
            );
            crate::batch::run_all(ranges.len(), 3, |item| {
                let end = run(
                    &engine,
                    &source,
                    ranges[item],
                    &AtomicBool::new(false),
                    &mut |_| Ok(()),
                    &mut |_| {},
                );
                ends.lock().unwrap()[item] = Some(end);
            });
            for (range, end) in ranges.iter().zip(ends.into_inner().unwrap()) {
                let Some(JobEnd::Finished { output, .. }) = end else {
                    panic!("{range:?}: {end:?}")
                };
                made.push((*range, output));
            }
        }
        let mut outputs: Vec<_> = made.iter().map(|(_, output)| output.clone()).collect();
        outputs.sort();
        outputs.dedup();
        assert_eq!(outputs.len(), made.len(), "{made:?}");
        // Every part still holds its own pages: none was replaced by another.
        for (range, output) in &made {
            let last = range.last.unwrap_or(4) as usize;
            let expected: Vec<_> = widths[range.first as usize - 1..last]
                .iter()
                .map(|&(width, turn)| (f64::from(width), i64::from(turn)))
                .collect();
            assert_eq!(pages_of(&engine, output), expected, "{range:?}");
        }
        assert!(leftovers(&temp.0).is_empty());
        assert_eq!(walk(&temp.0).len(), 1 + made.len());
    }

    #[test]
    fn real_engine_extracts_each_range_into_its_own_file() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("split");
        let source = temp.0.join("report ü.pdf");
        let widths = [(201, 0), (202, 90), (203, 0), (204, 0)];
        fs::write(&source, test_pdf::sized(&widths)).unwrap();
        let before = fs::read(&source).unwrap();

        let (end, updates) = split(&engine, &source, range(2, Some(3)));
        let JobEnd::Finished { output, .. } = end else {
            panic!("{end:?}")
        };
        assert_eq!(output, temp.0.join("report ü pages 2-3.pdf"));
        assert_eq!(updates, vec![JobUpdate::Cutting, JobUpdate::Validating]);
        assert_eq!(pdf_info::page_count(&engine, &output).unwrap().pages, 2);
        assert_eq!(pages_of(&engine, &output), [(202.0, 90), (203.0, 0)]);

        let (end, _) = split(&engine, &source, range(3, None));
        let JobEnd::Finished { output, .. } = end else {
            panic!("{end:?}")
        };
        assert_eq!(output, temp.0.join("report ü pages 3-4.pdf"));
        assert_eq!(pages_of(&engine, &output), [(203.0, 0), (204.0, 0)]);
        // The same range again takes the next free name.
        let (end, _) = split(&engine, &source, range(2, Some(3)));
        let JobEnd::Finished { output, .. } = end else {
            panic!("{end:?}")
        };
        assert_eq!(output, temp.0.join("report ü pages 2-3 (1).pdf"));
        let (end, _) = split(&engine, &source, range(4, Some(4)));
        let JobEnd::Finished { output, .. } = end else {
            panic!("{end:?}")
        };
        assert_eq!(output, temp.0.join("report ü page 4.pdf"));
        assert_eq!(pages_of(&engine, &output), [(204.0, 0)]);

        let (end, updates) = split(&engine, &source, range(5, None));
        assert_eq!(
            end,
            JobEnd::Failed {
                message: "There is no page 5: this PDF has 4 pages.".into(),
                cleaned: true
            }
        );
        assert!(updates.is_empty());
        assert_eq!(fs::read(&source).unwrap(), before);
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 5);
    }
}
