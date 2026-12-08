//! Packs chosen files and folders into a new zip next to the first of them (#135).
//!
//! The zip is named after the first chosen item: `Photos.zip` for a folder, `report.zip`
//! for `report.pdf`, or the first free name after it, so nothing is ever replaced. It is
//! written to a temporary file in that folder first, checked to hold exactly what was
//! planned, and only then given its name; cancelling or failing removes the temporary file.
//! The chosen files and folders are only read.

// The commands that start this job come in the next step of #135.
#![allow(dead_code)]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::convert_job::{self, JobEnd, JobUpdate};
use crate::media_convert::Progress;
use crate::output_file::{PublishError, ReservedOutput};
use crate::zip_create::{self, Plan, Stopped};

/// Bytes a zip adds for each entry beyond its name, twice over (local header and central
/// directory, with Zip64 and the data descriptor), rounded up.
const ENTRY_ROOM: u64 = 256;

/// Packs `sources` into a new zip next to the first. `reserved` hears about the temporary
/// output before anything is written to it, and `report` hears the progress. Setting
/// `cancel` stops the job at the next step. Ends as finished, cancelled or failed; a failure
/// leaves no temporary file behind.
pub fn run(
    sources: &[PathBuf],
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
    if sources.is_empty() {
        return stop("Nothing was chosen to zip.".into());
    }
    let plan = match zip_create::plan(sources, cancel) {
        Ok(plan) => plan,
        Err(Stopped::Cancelled) => return JobEnd::Cancelled { cleaned: true },
        Err(Stopped::Failed(message)) => return stop(message),
    };
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }
    // The zip is named after, and saved next to, the first chosen item that is packed: a
    // link chosen before it is left out, so it says nothing about the zip.
    let Some(first) = plan.entries.first() else {
        return stop("Nothing was chosen to zip.".into());
    };
    let Some(dir) = first
        .source
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
    else {
        return stop("The zip cannot be saved next to a whole drive.".into());
    };
    if let Err(message) = crate::free_space::check(dir, Some(estimate(&plan))) {
        return stop(message);
    }
    let not_created = |error: PublishError| {
        format!("The zip could not be created next to the first item. {error}")
    };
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
    if let Err(message) = pack(&plan, reservation.temp_path(), cancel, report) {
        return convert_job::discard(reservation, cancel, message);
    }
    if cancelled() {
        return convert_job::discard(reservation, cancel, String::new());
    }
    report(JobUpdate::Validating);
    if let Err(message) = check(&plan, reservation.temp_path(), cancel) {
        return convert_job::discard(reservation, cancel, message);
    }
    if cancelled() {
        return convert_job::discard(reservation, cancel, String::new());
    }
    let name = first
        .source
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    // A folder's whole name comes before `.zip`; a file's extension is replaced.
    let named = if first.len.is_none() {
        format!("{name}.zip")
    } else {
        name.into_owned()
    };
    // Planned from a name in another folder, so the planner does not skip the name as the
    // first item's own.
    let end = convert_job::publish_planned(reservation, dir, &Path::new("zip").join(named), "zip");
    match (end, plan.left_out) {
        (JobEnd::Finished { output, larger, .. }, left @ 1..) => JobEnd::Finished {
            output,
            larger,
            note: Some(if left == 1 {
                "1 link was left out: links are never followed.".into()
            } else {
                format!("{left} links were left out: links are never followed.")
            }),
        },
        (end, _) => end,
    }
}

/// How large the zip can get: Deflate stores data it cannot shrink with a few bytes per
/// block more, and each entry adds its headers and its name twice.
fn estimate(plan: &Plan) -> u64 {
    plan.entries
        .iter()
        .fold(plan.total.saturating_add(plan.total / 100), |sum, entry| {
            sum.saturating_add(ENTRY_ROOM + 2 * entry.name.len() as u64)
        })
}

/// Writes the zip of `plan` into the temporary file at `temp`, reporting each whole
/// percent packed.
fn pack(
    plan: &Plan,
    temp: &Path,
    cancel: &AtomicBool,
    report: &mut dyn FnMut(JobUpdate),
) -> Result<(), String> {
    let not_written = |error: io::Error| crate::image_convert::not_written(error.kind());
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .truncate(true)
        .open(temp)
        .map_err(not_written)?;
    let mut shown = None;
    // With nothing but empty files and folders, packing is whole only once it is done.
    let whole = plan.total.max(1);
    let mut progress = |done: u64| {
        let percent = u128::from(done.min(whole)) * 100 / u128::from(whole);
        if shown != Some(percent) {
            shown = Some(percent);
            report(JobUpdate::Progress(Progress {
                out_seconds: None,
                fraction: Some(percent as f64 / 100.0),
                done: false,
            }));
        }
    };
    progress(0);
    let written = match zip_create::write(plan, file, cancel, &mut progress) {
        Ok(file) => file.sync_all().map_err(not_written),
        Err(Stopped::Cancelled) => Err(String::new()),
        Err(Stopped::Failed(message)) => Err(message),
    };
    if written.is_ok() {
        progress(whole);
    }
    written
}

/// Checks that the zip at `temp` lists exactly the planned entries, by name and length.
/// Setting `cancel` stops it at the next entry, with an empty message, as packing does.
fn check(plan: &Plan, temp: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let wrong = || "The zip was not written as it should be.".to_string();
    let file = fs::File::open(temp).map_err(|_| "The zip could not be read back.".to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|_| wrong())?;
    if archive.len() != plan.entries.len() {
        return Err(wrong());
    }
    for (index, entry) in plan.entries.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return Err(String::new());
        }
        let stored = archive.by_index_raw(index).map_err(|_| wrong())?;
        let matches = stored.name().is_ok_and(|name| name == entry.name)
            && match entry.len {
                Some(len) => stored.is_file() && stored.size() == len,
                None => stored.is_dir(),
            };
        if !matches {
            return Err(wrong());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_info::test_pdf::TempDir;
    use sha2::Digest;
    use std::io::Read;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn zip(sources: &[PathBuf], cancel: &AtomicBool) -> (JobEnd, Vec<JobUpdate>, usize) {
        let mut updates = Vec::new();
        let mut reservations = 0;
        let end = run(
            sources,
            cancel,
            &mut |_| {
                reservations += 1;
                Ok(())
            },
            &mut |update| updates.push(update),
        );
        (end, updates, reservations)
    }

    fn finished(end: &JobEnd) -> &Path {
        match end {
            JobEnd::Finished { output, .. } => output,
            other => panic!("not finished: {other:?}"),
        }
    }

    #[test]
    fn a_folder_is_zipped_next_to_it_under_its_whole_name() {
        let dir = TempDir::new("zip-job");
        let photos = dir.0.join("my.photos");
        fs::create_dir(&photos).unwrap();
        fs::write(photos.join("a.txt"), "alpha").unwrap();
        fs::write(dir.0.join("notes.txt"), "beta").unwrap();
        let sources = [photos.clone(), dir.0.join("notes.txt")];

        let (end, updates, reservations) = zip(&sources, &AtomicBool::new(false));
        let output = finished(&end).to_path_buf();
        assert_eq!(output, dir.0.join("my.photos.zip"));
        assert_eq!(reservations, 1);
        assert!(updates.contains(&JobUpdate::Validating));
        let fractions: Vec<f64> = updates
            .iter()
            .filter_map(|update| match update {
                JobUpdate::Progress(progress) => progress.fraction,
                _ => None,
            })
            .collect();
        assert_eq!(fractions.first(), Some(&0.0));
        assert_eq!(fractions.last(), Some(&1.0));

        let mut archive = zip::ZipArchive::new(fs::File::open(&output).unwrap()).unwrap();
        let mut text = String::new();
        archive
            .by_name("my.photos/a.txt")
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "alpha");
        assert_eq!(archive.len(), 3);
        assert_eq!(
            names(&dir.0),
            ["my.photos", "my.photos.zip", "notes.txt"],
            "the sources are left as they were and no temporary file is left"
        );

        // A second zip never replaces the first.
        let (end, _, _) = zip(&sources, &AtomicBool::new(false));
        assert_eq!(finished(&end), dir.0.join("my.photos (1).zip"));
    }

    #[cfg(windows)]
    #[test]
    fn links_left_out_are_noted() {
        let dir = TempDir::new("zip-job");
        let photos = dir.0.join("photos");
        fs::create_dir(&photos).unwrap();
        fs::write(photos.join("a.txt"), "alpha").unwrap();
        for door in ["door", "other door"] {
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(photos.join(door))
                .arg(&dir.0)
                .output()
                .unwrap();
            assert!(made.status.success(), "{made:?}");
        }
        let (end, _, _) = zip(std::slice::from_ref(&photos), &AtomicBool::new(false));
        let JobEnd::Finished { note, .. } = &end else {
            panic!("not finished: {end:?}");
        };
        assert_eq!(
            note.as_deref(),
            Some("2 links were left out: links are never followed.")
        );
        fs::remove_dir(photos.join("door")).unwrap();
        fs::remove_dir(photos.join("other door")).unwrap();
    }

    /// A link chosen first is left out, so the zip takes its name and folder from the first
    /// item that is packed, whether a file or a folder.
    #[test]
    fn a_link_chosen_first_does_not_name_or_place_the_zip() {
        let dir = TempDir::new("zip-job");
        let links = dir.0.join("links");
        let work = dir.0.join("work");
        fs::create_dir(&links).unwrap();
        fs::create_dir_all(work.join("Photos")).unwrap();
        fs::write(work.join("notes.txt"), "notes").unwrap();
        let door = links.join("my.door");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&door)
            .arg(&work)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let (end, _, _) = zip(
            &[door.clone(), work.join("notes.txt")],
            &AtomicBool::new(false),
        );
        assert_eq!(finished(&end), work.join("notes.zip"));
        let (end, _, _) = zip(
            &[door.clone(), work.join("Photos")],
            &AtomicBool::new(false),
        );
        assert_eq!(finished(&end), work.join("Photos.zip"));
        assert_eq!(names(&links), ["my.door"]);
        fs::remove_dir(&door).unwrap();
    }

    /// Only empty files and folders: progress starts at none and is whole once packed.
    #[test]
    fn empty_items_are_whole_only_once_packed() {
        let dir = TempDir::new("zip-job");
        let empty = dir.0.join("empty");
        fs::create_dir(&empty).unwrap();
        fs::write(empty.join("nothing.txt"), "").unwrap();
        let (end, updates, _) = zip(std::slice::from_ref(&empty), &AtomicBool::new(false));
        finished(&end);
        let fractions: Vec<f64> = updates
            .iter()
            .filter_map(|update| match update {
                JobUpdate::Progress(progress) => progress.fraction,
                _ => None,
            })
            .collect();
        assert_eq!(fractions, [0.0, 1.0]);
    }

    #[test]
    fn the_estimate_never_overflows() {
        let plan = Plan {
            total: u64::MAX,
            ..Plan::default()
        };
        assert_eq!(estimate(&plan), u64::MAX);
    }

    #[test]
    fn a_file_gives_its_name_without_its_extension() {
        let dir = TempDir::new("zip-job");
        fs::write(dir.0.join("report.pdf"), "%PDF").unwrap();
        let (end, _, _) = zip(&[dir.0.join("report.pdf")], &AtomicBool::new(false));
        assert_eq!(finished(&end), dir.0.join("report.zip"));
    }

    #[test]
    fn a_refused_plan_writes_nothing() {
        let dir = TempDir::new("zip-job");
        fs::create_dir(dir.0.join("a")).unwrap();
        fs::create_dir(dir.0.join("b")).unwrap();
        fs::write(dir.0.join("a").join("same.txt"), "1").unwrap();
        fs::write(dir.0.join("b").join("Same.txt"), "2").unwrap();
        let sources = [
            dir.0.join("a").join("same.txt"),
            dir.0.join("b").join("Same.txt"),
        ];
        let (end, _, reservations) = zip(&sources, &AtomicBool::new(false));
        assert_eq!(
            end,
            JobEnd::Failed {
                message: "Two chosen items would both be stored as \"Same.txt\". Choose only one \
                          of them."
                    .into(),
                cleaned: true
            }
        );
        assert_eq!(reservations, 0);
        assert_eq!(names(&dir.0.join("a")), ["same.txt"]);

        let (end, _, _) = zip(&[dir.0.join("missing")], &AtomicBool::new(false));
        assert!(
            matches!(end, JobEnd::Failed { cleaned: true, .. }),
            "{end:?}"
        );
        assert_eq!(names(&dir.0), ["a", "b"]);
    }

    #[test]
    fn cancelling_removes_the_temporary_zip() {
        let dir = TempDir::new("zip-job");
        let big = dir.0.join("big");
        fs::create_dir(&big).unwrap();
        for name in ["1", "2", "3"] {
            fs::write(big.join(name), vec![7u8; 3 * 1024 * 1024]).unwrap();
        }
        let cancel = AtomicBool::new(false);
        let mut temp = None;
        let end = run(
            std::slice::from_ref(&big),
            &cancel,
            &mut |reserved| {
                temp = Some(reserved.temp_path().to_path_buf());
                Ok(())
            },
            &mut |update| {
                // Cancelled once some of the data is packed.
                if let JobUpdate::Progress(Progress {
                    fraction: Some(fraction),
                    ..
                }) = update
                    && fraction > 0.2
                {
                    cancel.store(true, Ordering::SeqCst);
                }
            },
        );
        assert_eq!(end, JobEnd::Cancelled { cleaned: true });
        assert!(temp.is_some_and(|temp| !temp.exists()));
        assert_eq!(names(&dir.0), ["big"]);
    }

    #[test]
    fn cancelling_before_packing_reserves_nothing() {
        let dir = TempDir::new("zip-job");
        fs::write(dir.0.join("a.txt"), "alpha").unwrap();
        let (end, updates, reservations) = zip(&[dir.0.join("a.txt")], &AtomicBool::new(true));
        assert_eq!(end, JobEnd::Cancelled { cleaned: true });
        assert_eq!((updates.len(), reservations), (0, 0));
        assert_eq!(names(&dir.0), ["a.txt"]);
    }

    #[test]
    fn a_failure_after_reserving_removes_the_temporary_zip() {
        let dir = TempDir::new("zip-job");
        fs::write(dir.0.join("a.txt"), "alpha").unwrap();
        let end = run(
            &[dir.0.join("a.txt")],
            &AtomicBool::new(false),
            &mut |_| Err("The job history could not be saved.".into()),
            &mut |_| {},
        );
        assert_eq!(
            end,
            JobEnd::Failed {
                message: "The job history could not be saved.".into(),
                cleaned: true
            }
        );
        assert_eq!(names(&dir.0), ["a.txt"]);
    }

    #[test]
    fn the_check_refuses_a_zip_that_differs_from_the_plan() {
        let dir = TempDir::new("zip-job");
        fs::write(dir.0.join("a.txt"), "alpha").unwrap();
        let plan = zip_create::plan(&[dir.0.join("a.txt")], &AtomicBool::new(false)).unwrap();
        let temp = dir.0.join("out.zip");
        fs::File::create(&temp).unwrap();
        pack(&plan, &temp, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(check(&plan, &temp, &AtomicBool::new(false)), Ok(()));
        // Cancel stops the check with the empty message packing gives on cancel.
        assert_eq!(
            check(&plan, &temp, &AtomicBool::new(true)),
            Err(String::new())
        );

        let mut longer = zip_create::plan(&[dir.0.join("a.txt")], &AtomicBool::new(false)).unwrap();
        longer.entries[0].len = Some(6);
        let mut renamed =
            zip_create::plan(&[dir.0.join("a.txt")], &AtomicBool::new(false)).unwrap();
        renamed.entries[0].name = "b.txt".into();
        for plan in [longer, renamed] {
            assert_eq!(
                check(&plan, &temp, &AtomicBool::new(false)),
                Err("The zip was not written as it should be.".into())
            );
        }
        fs::write(&temp, "not a zip").unwrap();
        assert!(check(&plan, &temp, &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn the_estimate_leaves_room_for_headers_and_data_that_does_not_shrink() {
        let dir = TempDir::new("zip-job");
        // Hashes look random, so Deflate cannot shrink them.
        let noise: Vec<u8> = (0..6_250u32)
            .flat_map(|i| sha2::Sha256::digest(i.to_le_bytes()))
            .collect();
        fs::write(dir.0.join("noise.bin"), &noise).unwrap();
        // Many small files, where the headers and names outweigh the data.
        for i in 0..400 {
            fs::write(
                dir.0
                    .join(format!("a small file with a long name {i:03}.txt")),
                "x",
            )
            .unwrap();
        }
        let sources: Vec<PathBuf> = names(&dir.0).iter().map(|name| dir.0.join(name)).collect();
        let plan = zip_create::plan(&sources, &AtomicBool::new(false)).unwrap();
        let (end, _, _) = zip(&sources, &AtomicBool::new(false));
        let written = fs::metadata(finished(&end)).unwrap().len();
        assert!(
            written <= estimate(&plan),
            "{written} > {}",
            estimate(&plan)
        );
    }
}
