//! Turns photos into one PDF that is no larger than a size limit (#259).
//!
//! Each photo becomes a page. The limit, less what the file itself takes, is shared between
//! the pages: each gets an equal part of what is left when its turn comes, so bytes a page
//! does not use go to the pages after it. A page is scaled down until a JPEG of it fits its
//! part at a quality worth reading ([`GOOD_QUALITY`]), or it reaches [`MIN_LONG_SIDE`]. If a
//! page still does not fit, nothing is written and the job says the limit is too small.
//!
//! Photos are read upright (their orientation applied), transparent ones are put on white,
//! and colour profiles are not carried over. The sources are only read. The PDF is written
//! to a temporary file next to the first photo, checked against the limit, and then named
//! "<first photo> joined.pdf", or the first free name after it.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use image::DynamicImage;
use image::imageops::FilterType;

use crate::convert_job::{self, JobEnd, JobUpdate};
use crate::free_space;
use crate::heif_decode;
use crate::heif_engine::HeifEngine;
use crate::image_convert;
use crate::image_pdf::{self, Page, Placed};
use crate::jpeg_fit::{self, FitError};
use crate::media_convert::Progress;
use crate::media_join::MAX_JOIN_FILES;
use crate::output_file::{PublishError, ReservedOutput};

/// The smallest size limit, in bytes. Below it even one page is unreadable.
pub const MIN_LIMIT: u64 = 50_000;
/// The largest size limit, in bytes. The pages are held in memory until the file is written.
pub const MAX_LIMIT: u64 = 200_000_000;

/// A page is not scaled up, and not kept larger than this on its long side, in pixels:
/// about 280 dots an inch on an A4 page.
const MAX_LONG_SIDE: u32 = 3300;
/// A page is not scaled below this on its long side, in pixels.
const MIN_LONG_SIDE: u32 = 400;
/// The quality a smaller page is preferred to. Below it, JPEG blocks hide more than fewer
/// pixels would.
const GOOD_QUALITY: u8 = 30;
/// How much of the long side is kept each time a page is scaled down again.
const SHRINK: f64 = 0.8;
/// The bytes a pixel is first given, as bits. Low on purpose: a page starts larger than it
/// is likely to end, and is scaled down to the largest size that reaches [`GOOD_QUALITY`].
/// Small print stays readable longer with more pixels than with a higher quality.
const START_BITS_PER_PIXEL: f64 = 0.25;
/// A page's long side in points: an A4 page's.
const PAGE_LONG_SIDE: f64 = 842.0;

/// A page as a JPEG, and its size in pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageJpeg {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub quality: u8,
}

/// Why a page was not made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageError {
    /// The page does not fit its part of the limit at any size tried.
    TooSmall,
    Cancelled,
    /// The page cannot be written as a JPEG.
    Encode,
}

/// The bytes the pages' JPEGs may take together in a file of `limit` bytes with `pages`
/// pages. `None` when the file's own text leaves nothing.
pub fn image_budget(limit: u64, pages: usize) -> Option<u64> {
    limit
        .checked_sub(image_pdf::overhead(pages, pages))
        .filter(|&left| left > 0)
}

/// `image` as grey or RGB, 8 bits a sample, a transparent one on white.
fn opaque(image: DynamicImage) -> DynamicImage {
    match image {
        DynamicImage::ImageLuma8(_) | DynamicImage::ImageRgb8(_) => image,
        other if image_convert::has_transparency(&other) => {
            DynamicImage::ImageRgb8(image_convert::flatten_on_white(&other))
        }
        other @ (DynamicImage::ImageLuma16(_)
        | DynamicImage::ImageLumaA8(_)
        | DynamicImage::ImageLumaA16(_)) => DynamicImage::ImageLuma8(other.to_luma8()),
        other => DynamicImage::ImageRgb8(other.to_rgb8()),
    }
}

/// `image` with its long side `long` pixels, or as it is if it is no longer than that.
fn scaled(image: &DynamicImage, long: u32) -> std::borrow::Cow<'_, DynamicImage> {
    let (width, height) = (image.width(), image.height());
    let longest = width.max(height);
    if long >= longest {
        return std::borrow::Cow::Borrowed(image);
    }
    let side = |pixels: u32| {
        let scaled = (f64::from(pixels) * f64::from(long) / f64::from(longest)).round();
        (scaled as u32).max(1)
    };
    let (new_width, new_height) = (side(width), side(height));
    // A quick average down to twice the size first: the sharp filter is slow on a large
    // photo, and at that size the result is the same to the eye.
    let rough;
    let from = if longest / long >= 4 {
        rough = image.thumbnail_exact(new_width * 2, new_height * 2);
        &rough
    } else {
        image
    };
    std::borrow::Cow::Owned(from.resize_exact(new_width, new_height, FilterType::Lanczos3))
}

/// `image`, grey or RGB, as a JPEG of at most `budget` bytes. The size is the largest
/// tried at which the quality is at least [`GOOD_QUALITY`], or else the smallest that fits
/// at all. Sizes are tried from what `budget` suggests: down to [`MIN_LONG_SIDE`] while the
/// quality is too low, or up to the photo's own size (at most [`MAX_LONG_SIDE`]) while the
/// page fits at the highest quality with bytes to spare.
pub fn page_jpeg(
    image: &DynamicImage,
    budget: usize,
    cancel: &AtomicBool,
) -> Result<PageJpeg, PageError> {
    let longest = image.width().max(image.height());
    let pixels = f64::from(image.width()) * f64::from(image.height());
    let suggested =
        (budget as f64 * 8.0 / START_BITS_PER_PIXEL / pixels).sqrt() * f64::from(longest);
    let floor = MIN_LONG_SIDE.min(longest);
    let ceiling = longest.min(MAX_LONG_SIDE).max(floor);
    let mut long = (suggested as u32).clamp(floor, ceiling);
    let mut best = None;
    // Whether sizes are being tried upwards: only from a first try at the highest quality.
    let mut growing = false;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(PageError::Cancelled);
        }
        let page = scaled(image, long);
        match jpeg_fit::fit(&page, budget) {
            Ok(fitted) => {
                let found = PageJpeg {
                    jpeg: fitted.jpeg,
                    width: page.width(),
                    height: page.height(),
                    quality: fitted.quality,
                };
                let spare = found.quality == jpeg_fit::MAX_QUALITY && long < ceiling;
                if spare && (growing || best.is_none()) {
                    growing = true;
                    best = Some(found);
                    long = ((f64::from(long) / SHRINK) as u32).clamp(long + 1, ceiling);
                    continue;
                }
                if growing {
                    // A larger page is kept unless its quality fell too far.
                    let larger = Some(found).filter(|found| found.quality >= GOOD_QUALITY);
                    return larger.or(best).ok_or(PageError::TooSmall);
                }
                if found.quality >= GOOD_QUALITY || long <= floor {
                    return Ok(found);
                }
                best = Some(found);
            }
            Err(FitError::TooSmall { .. }) => {}
            Err(FitError::Encode) => return Err(PageError::Encode),
        }
        if growing || long <= floor {
            return best.ok_or(PageError::TooSmall);
        }
        long = ((f64::from(long) * SHRINK) as u32).max(floor);
    }
}

/// A page's size in points, in the photo's shape: its long side an A4 page's, or longer
/// where a thin photo's short side would otherwise be under a point. `None` for a photo so
/// thin that no page a PDF allows has its shape.
fn page_size(width: u32, height: u32) -> Option<(f64, f64)> {
    let (long, short) = (f64::from(width.max(height)), f64::from(width.min(height)));
    let scale = (PAGE_LONG_SIDE / long).max(1.0 / short);
    // Rounding may leave a side a hair outside what a PDF allows; a real excess is refused.
    let side = |pixels: u32| (f64::from(pixels) * scale).clamp(1.0, image_pdf::MAX_SIDE);
    (long * scale <= image_pdf::MAX_SIDE + 0.001).then(|| (side(width), side(height)))
}

/// Why `limit` cannot be a size limit, if it cannot.
pub fn check_limit(limit: u64) -> Result<(), String> {
    if (MIN_LIMIT..=MAX_LIMIT).contains(&limit) {
        Ok(())
    } else {
        Err("The size limit has to be from 50 KB to 200 MB.".into())
    }
}

fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// What the job says when the photos do not fit.
pub fn too_small(photos: usize) -> String {
    let what = if photos == 1 {
        "this photo".to_string()
    } else {
        format!("these {photos} photos")
    };
    format!("The size limit is too small for {what}. Choose a larger limit or fewer photos.")
}

/// Makes one PDF of `sources`, a page each in that order, of at most `limit` bytes.
/// `reserved` is told about the temporary output before anything is written to it, so a
/// crash leaves it recorded for cleanup. `heif` finds the helper that reads HEIC and AVIF.
pub fn run(
    sources: &[PathBuf],
    limit: u64,
    cancel: &AtomicBool,
    reserved: &mut dyn FnMut(&ReservedOutput) -> Result<(), String>,
    report: &mut dyn FnMut(JobUpdate),
    heif: &dyn Fn() -> Result<HeifEngine, String>,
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
    let Some(first) = sources.first() else {
        return stop("Choose at least one photo.".into());
    };
    if sources.len() > MAX_JOIN_FILES {
        return stop(format!(
            "Up to {MAX_JOIN_FILES} photos can go into one PDF."
        ));
    }
    if let Err(message) = check_limit(limit) {
        return stop(message);
    }
    let Some(mut left) = image_budget(limit, sources.len()) else {
        return stop(too_small(sources.len()));
    };
    let Some(dir) = first.parent() else {
        return stop("The first photo has no folder.".into());
    };
    if let Err(message) = free_space::check(dir, Some(limit)) {
        return stop(message);
    }

    report(JobUpdate::Merging);
    // Each page's JPEG, and the page's size in points, in the photo's own shape.
    let mut pages: Vec<(PageJpeg, (f64, f64))> = Vec::with_capacity(sources.len());
    for (index, source) in sources.iter().enumerate() {
        if cancelled() {
            return JobEnd::Cancelled { cleaned: true };
        }
        let named = |message: String| format!("{}: {message}", name_of(source));
        let bytes = match image_convert::read_source(source) {
            Ok(bytes) => bytes,
            Err(message) => return stop(named(message)),
        };
        let read = if image_convert::heif_kind(&bytes).is_some() {
            // The helper reads the file itself.
            drop(bytes);
            heif()
                .and_then(|engine| heif_decode::decode_file(&engine.helper(), source, cancel))
                .map(|(decoded, _)| decoded)
        } else {
            image_convert::decode(&bytes).map_err(|error| error.to_string())
        };
        let image = match read {
            Ok(decoded) => opaque(decoded.image),
            Err(message) => return stop(named(message)),
        };
        let Some(size) = page_size(image.width(), image.height()) else {
            return stop(named(
                "This photo is too long and thin to be a page.".into(),
            ));
        };
        let budget = left / (sources.len() - index) as u64;
        let page = match page_jpeg(
            &image,
            usize::try_from(budget).unwrap_or(usize::MAX),
            cancel,
        ) {
            Ok(page) => page,
            Err(PageError::Cancelled) => return JobEnd::Cancelled { cleaned: true },
            Err(PageError::TooSmall) => return stop(too_small(sources.len())),
            Err(PageError::Encode) => {
                return stop(named("This photo could not be made into a page.".into()));
            }
        };
        left -= page.jpeg.len() as u64;
        pages.push((page, size));
        report(JobUpdate::Progress(Progress {
            out_seconds: None,
            fraction: Some((index + 1) as f64 / sources.len() as f64),
            done: false,
        }));
    }

    let layout: Vec<Page<'_>> = pages
        .iter()
        .map(|(page, (width, height))| {
            let (width, height) = (*width, *height);
            Page {
                width,
                height,
                images: vec![Placed {
                    jpeg: &page.jpeg,
                    x: 0.0,
                    y: 0.0,
                    width,
                    height,
                }],
            }
        })
        .collect();
    let mut pdf = Vec::new();
    match image_pdf::write(&layout, &mut pdf) {
        Ok(size) if size <= limit => {}
        Ok(_) => return stop(too_small(sources.len())),
        Err(error) => return stop(error.to_string()),
    }
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }

    let not_created = |error: PublishError| {
        format!("The PDF could not be created next to the first photo. {error}")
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
    if let Err(error) = image_convert::write_all(reservation.temp_path(), &pdf) {
        let message = image_convert::not_written(error.kind());
        return convert_job::discard(reservation, cancel, message);
    }

    report(JobUpdate::Validating);
    // What is on the drive is what was made, and it is within the limit.
    let message = match fs::read(reservation.temp_path()) {
        Ok(written) if written == pdf => None,
        Ok(_) => Some("The PDF was not written whole, so it was not kept."),
        Err(_) => Some("The PDF could not be read back."),
    };
    if let Some(message) = message {
        return convert_job::discard(reservation, cancel, message.into());
    }
    if cancelled() {
        return convert_job::discard(reservation, cancel, String::new());
    }
    convert_job::publish_joined(reservation, first, "pdf")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jpeg_fit::tests::photo;
    use image::{GrayImage, Rgba, RgbaImage};

    fn never() -> AtomicBool {
        AtomicBool::new(false)
    }

    #[test]
    fn a_page_fits_its_budget_and_is_scaled_down_only_as_far_as_it_needs() {
        let image = DynamicImage::ImageRgb8(photo(1600, 1200));
        let mut last = (0, 0);
        for budget in [8_000, 30_000, 120_000, 100_000_000] {
            let page = page_jpeg(&image, budget, &never()).unwrap();
            assert!(page.jpeg.len() <= budget, "{budget}");
            let read = image::load_from_memory(&page.jpeg).unwrap();
            assert_eq!((read.width(), read.height()), (page.width, page.height));
            // The photo's shape is kept, to a pixel.
            assert!((page.width * 3).abs_diff(page.height * 4) <= 4, "{page:?}");
            assert!(page.width >= last.0 && page.quality >= last.1.min(GOOD_QUALITY));
            last = (page.width, page.quality);
        }
        // With room to spare the photo is kept at its own size and the highest quality.
        assert_eq!(last, (1600, jpeg_fit::MAX_QUALITY));
        let small = page_jpeg(&image, 8_000, &never()).unwrap();
        assert!(small.width < 1600 && small.width.max(small.height) >= MIN_LONG_SIDE);
        let long = small.width.max(small.height);
        assert!(
            small.quality >= GOOD_QUALITY || long == MIN_LONG_SIDE,
            "{long}"
        );
        let room = page_jpeg(&image, 60_000, &never()).unwrap();
        assert!(room.quality >= GOOD_QUALITY && room.width > small.width);
    }

    #[test]
    fn a_page_that_cannot_fit_is_reported_and_a_small_photo_is_never_scaled_up() {
        let image = DynamicImage::ImageRgb8(photo(1600, 1200));
        assert_eq!(page_jpeg(&image, 300, &never()), Err(PageError::TooSmall));
        assert_eq!(
            page_jpeg(&image, 100_000, &AtomicBool::new(true)),
            Err(PageError::Cancelled)
        );
        let tiny = DynamicImage::ImageRgb8(photo(40, 30));
        let page = page_jpeg(&tiny, 100_000_000, &never()).unwrap();
        assert_eq!((page.width, page.height), (40, 30));
        // A photo that fits as it is keeps its size, though a smaller one was tried first.
        let flat = DynamicImage::ImageLuma8(GrayImage::from_pixel(1600, 1200, image::Luma([90])));
        let page = page_jpeg(&flat, 47_952, &never()).unwrap();
        assert_eq!(
            (page.width, page.height, page.quality),
            (1600, 1200, jpeg_fit::MAX_QUALITY)
        );
        // A huge photo is brought down to the largest page size even with room to spare.
        let huge = DynamicImage::ImageLuma8(GrayImage::new(6600, 100));
        let page = page_jpeg(&huge, 100_000_000, &never()).unwrap();
        assert_eq!((page.width, page.height), (MAX_LONG_SIDE, 50));
    }

    #[test]
    fn photos_are_made_grey_or_rgb_and_transparent_ones_are_put_on_white() {
        let clear = RgbaImage::from_pixel(8, 8, Rgba([200, 0, 0, 0]));
        let DynamicImage::ImageRgb8(rgb) = opaque(DynamicImage::ImageRgba8(clear)) else {
            panic!("not RGB")
        };
        assert_eq!(rgb.get_pixel(3, 3).0, [255, 255, 255]);
        let solid = RgbaImage::from_pixel(8, 8, Rgba([200, 0, 0, 255]));
        let DynamicImage::ImageRgb8(rgb) = opaque(DynamicImage::ImageRgba8(solid)) else {
            panic!("not RGB")
        };
        assert_eq!(rgb.get_pixel(3, 3).0, [200, 0, 0]);
        let deep =
            image::ImageBuffer::<image::Luma<u16>, _>::from_pixel(4, 4, image::Luma([0x8080]));
        let DynamicImage::ImageLuma8(grey) = opaque(DynamicImage::ImageLuma16(deep)) else {
            panic!("not grey")
        };
        assert_eq!(grey.get_pixel(0, 0).0, [0x80]);
        let grey = DynamicImage::ImageLuma8(GrayImage::new(4, 4));
        assert!(matches!(opaque(grey), DynamicImage::ImageLuma8(_)));
    }

    #[test]
    fn pages_are_an_a4_long_side_and_the_file_text_is_taken_off_the_limit() {
        assert_eq!(page_size(4000, 3000), Some((842.0, 631.5)));
        assert_eq!(page_size(3000, 4000), Some((631.5, 842.0)));
        // A thin photo keeps its shape on a longer page, as far as a PDF allows one.
        assert_eq!(page_size(10_000, 2), Some((5000.0, 1.0)));
        assert_eq!(page_size(1, 14_400), Some((1.0, 14_400.0)));
        // Whatever the division rounds to, both sides are ones a PDF allows.
        for short in 1..=200u32 {
            for long in [short * 842, short * 843, short * 14_400, 50_000, 65_535] {
                for (width, height) in [(short, long), (long, short)] {
                    if let Some((w, h)) = page_size(width, height) {
                        let allowed = 1.0..=image_pdf::MAX_SIDE;
                        assert!(
                            allowed.contains(&w) && allowed.contains(&h),
                            "{width} {height}"
                        );
                        let (wide, tall) = (f64::from(width) * h, f64::from(height) * w);
                        assert!((wide - tall).abs() <= wide * 1e-9, "{width} {height}");
                    } else {
                        assert!(long > short * 14_400, "{width} {height}");
                    }
                }
            }
        }
        assert_eq!(page_size(49, 50_000).map(|(w, _)| w), Some(1.0));
        assert_eq!(page_size(1, 14_401), None);
        assert_eq!(page_size(1, 60_000), None);
        assert_eq!(page_size(60_000, 4), None);
        assert_eq!(check_limit(MIN_LIMIT), Ok(()));
        assert_eq!(check_limit(MAX_LIMIT), Ok(()));
        assert!(check_limit(MIN_LIMIT - 1).is_err() && check_limit(MAX_LIMIT + 1).is_err());
        let overhead = image_pdf::overhead(3, 3);
        assert_eq!(image_budget(1_000_000, 3), Some(1_000_000 - overhead));
        assert_eq!(image_budget(overhead, 3), None);
        assert_eq!(image_budget(10, 3), None);
        assert_eq!(
            too_small(26),
            "The size limit is too small for these 26 photos. Choose a larger limit or fewer photos."
        );
        assert!(too_small(1).contains("for this photo."));
    }

    #[cfg(windows)]
    mod jobs {
        use super::*;
        use crate::pdf_info::test_pdf::{self, TempDir};
        use image::ImageFormat;

        fn no_heif() -> Result<HeifEngine, String> {
            Err("no helper".into())
        }

        fn make(sources: &[PathBuf], limit: u64, cancel: &AtomicBool) -> (JobEnd, Vec<JobUpdate>) {
            let mut updates = Vec::new();
            let end = run(
                sources,
                limit,
                cancel,
                &mut |_| Ok(()),
                &mut |update| updates.push(update),
                &no_heif,
            );
            (end, updates)
        }

        fn photos(dir: &Path) -> Vec<PathBuf> {
            let files = [
                ("one ü.jpg", ImageFormat::Jpeg, 1200, 900),
                ("two.png", ImageFormat::Png, 600, 800),
                ("three.jpg", ImageFormat::Jpeg, 900, 900),
            ];
            files
                .map(|(name, format, width, height)| {
                    let path = dir.join(name);
                    DynamicImage::ImageRgb8(photo(width, height))
                        .save_with_format(&path, format)
                        .unwrap();
                    path
                })
                .into()
        }

        fn names(dir: &Path) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }

        #[test]
        fn photos_become_one_pdf_within_the_limit_and_are_left_as_they_were() {
            let temp = TempDir::new("photo-pdf");
            let sources = photos(&temp.0);
            let before: Vec<_> = sources.iter().map(|path| fs::read(path).unwrap()).collect();
            let order = [
                sources[1].clone(),
                sources[0].clone(),
                sources[2].clone(),
                sources[1].clone(),
            ];

            for limit in [60_000, 400_000] {
                let (end, updates) = make(&order, limit, &never());
                let JobEnd::Finished { output, .. } = end else {
                    panic!("{end:?}")
                };
                let pdf = fs::read(&output).unwrap();
                assert!(pdf.len() as u64 <= limit, "{} {limit}", pdf.len());
                // Most of a small limit is used, not left over.
                assert!(
                    limit > 100_000 || pdf.len() as u64 > limit / 2,
                    "{}",
                    pdf.len()
                );
                assert_eq!(updates.first(), Some(&JobUpdate::Merging));
                assert_eq!(updates.last(), Some(&JobUpdate::Validating));
                assert_eq!(updates.len(), 6);
                let text = String::from_utf8_lossy(&pdf);
                assert!(text.contains("/Count 4 /Kids"));
                // Pages in the order given: upright, wide, square, upright.
                let boxes: Vec<&str> = text
                    .match_indices("/MediaBox [")
                    .map(|(at, _)| &text[at..at + 28])
                    .collect();
                assert!(
                    boxes[0].starts_with("/MediaBox [0 0 631.5 842]"),
                    "{boxes:?}"
                );
                assert!(
                    boxes[1].starts_with("/MediaBox [0 0 842 631.5]"),
                    "{boxes:?}"
                );
                assert!(boxes[2].starts_with("/MediaBox [0 0 842 842]"), "{boxes:?}");
                assert!(
                    boxes[3].starts_with("/MediaBox [0 0 631.5 842]"),
                    "{boxes:?}"
                );
                if let Some(engine) = test_pdf::engine() {
                    let info = crate::pdf_info::page_count(&engine, &output).unwrap();
                    assert_eq!((info.pages, info.repaired), (4, false));
                }
                fs::remove_file(&output).unwrap();
            }
            let after: Vec<_> = sources.iter().map(|path| fs::read(path).unwrap()).collect();
            assert_eq!(after, before);
            assert_eq!(names(&temp.0), ["one ü.jpg", "three.jpg", "two.png"]);
        }

        /// Run by hand on a folder of real photos, which stay out of the repository: set
        /// `CONVERTIT_PHOTO_SAMPLE` to the folder, and optionally `CONVERTIT_PHOTO_LIMIT` to
        /// the limit in bytes. Prints each page's size and quality; the PDF goes to the
        /// temporary folder, not next to the photos.
        #[test]
        #[ignore = "needs a folder of real photos"]
        fn sample_folder_report() {
            let Some(folder) = std::env::var_os("CONVERTIT_PHOTO_SAMPLE") else {
                return;
            };
            let limit: u64 = std::env::var("CONVERTIT_PHOTO_LIMIT")
                .map_or(1_000_000, |text| text.parse().unwrap());
            let mut sources: Vec<PathBuf> = fs::read_dir(folder)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.is_file())
                .collect();
            sources.sort();
            let mut left = image_budget(limit, sources.len()).unwrap();
            let mut total = 0;
            for (index, source) in sources.iter().enumerate() {
                let decoded = image_convert::decode(&fs::read(source).unwrap()).unwrap();
                let image = opaque(decoded.image);
                let budget = left / (sources.len() - index) as u64;
                let page = page_jpeg(&image, budget as usize, &never()).unwrap();
                left -= page.jpeg.len() as u64;
                total += page.jpeg.len();
                println!(
                    "page {:>2}: {}x{} from {}x{}, quality {:>2}, {} of {budget} bytes",
                    index + 1,
                    page.width,
                    page.height,
                    image.width(),
                    image.height(),
                    page.quality,
                    page.jpeg.len()
                );
            }
            println!(
                "{} pages, {total} image bytes, limit {limit}",
                sources.len()
            );
        }

        #[test]
        fn the_pdf_is_named_after_the_first_photo_and_never_replaces_a_file() {
            let temp = TempDir::new("photo-pdf-name");
            let sources = photos(&temp.0);
            for expected in ["one ü joined.pdf", "one ü joined (1).pdf"] {
                let (end, _) = make(&sources[..1], 200_000, &never());
                let JobEnd::Finished { output, .. } = end else {
                    panic!("{end:?}")
                };
                assert_eq!(output, temp.0.join(expected));
            }
        }

        #[test]
        fn what_cannot_be_made_leaves_nothing_behind() {
            let temp = TempDir::new("photo-pdf-refused");
            let sources = photos(&temp.0);
            let text = temp.0.join("notes.jpg");
            fs::write(&text, b"not a photo").unwrap();
            let kept = names(&temp.0);
            let failed = |sources: &[PathBuf], limit: u64| {
                let (end, _) = make(sources, limit, &never());
                let JobEnd::Failed {
                    message,
                    cleaned: true,
                } = end
                else {
                    panic!("{end:?}")
                };
                assert_eq!(names(&temp.0), kept);
                message
            };
            assert_eq!(failed(&[], 1_000_000), "Choose at least one photo.");
            assert_eq!(
                failed(&sources, MIN_LIMIT - 1),
                "The size limit has to be from 50 KB to 200 MB."
            );
            assert!(failed(&sources, MAX_LIMIT + 1).starts_with("The size limit has to be"));
            let many = vec![sources[0].clone(); MAX_JOIN_FILES + 1];
            assert_eq!(
                failed(&many, 1_000_000),
                "Up to 100 photos can go into one PDF."
            );
            // The file's own text for a hundred pages is more than this limit.
            let many = vec![sources[0].clone(); MAX_JOIN_FILES];
            assert_eq!(failed(&many, MIN_LIMIT), too_small(MAX_JOIN_FILES));
            // Each page's part is too small for a page.
            let several = vec![sources[0].clone(); 60];
            assert_eq!(failed(&several, 90_000), too_small(60));

            let message = failed(&[sources[0].clone(), text.clone()], 1_000_000);
            assert!(message.starts_with("notes.jpg: "), "{message}");
            // A thin photo that a page can still hold is made into one.
            let strip = temp.0.join("strip.png");
            DynamicImage::ImageLuma8(GrayImage::new(49, 50_000))
                .save(&strip)
                .unwrap();
            let (end, _) = make(std::slice::from_ref(&strip), 1_000_000, &never());
            let JobEnd::Finished { output, .. } = end else {
                panic!("{end:?}")
            };
            assert!(
                String::from_utf8_lossy(&fs::read(&output).unwrap())
                    .contains("/MediaBox [0 0 1 1020.41]")
            );
            fs::remove_file(&output).unwrap();
            fs::remove_file(&strip).unwrap();

            let thin = temp.0.join("thin.png");
            DynamicImage::ImageLuma8(GrayImage::new(1, 20_000))
                .save(&thin)
                .unwrap();
            let with_thin = names(&temp.0);
            let (end, _) = make(std::slice::from_ref(&thin), 1_000_000, &never());
            assert_eq!(
                end,
                JobEnd::Failed {
                    message: "thin.png: This photo is too long and thin to be a page.".into(),
                    cleaned: true
                }
            );
            assert_eq!(names(&temp.0), with_thin);
            fs::remove_file(&thin).unwrap();
            let message = failed(&[sources[0].clone(), temp.0.join("gone.jpg")], 1_000_000);
            assert!(message.starts_with("gone.jpg: "), "{message}");

            let (end, updates) = make(&sources, 1_000_000, &AtomicBool::new(true));
            assert_eq!(end, JobEnd::Cancelled { cleaned: true });
            assert_eq!(updates, [JobUpdate::Merging]);
            assert_eq!(names(&temp.0), kept);
        }
    }
}
