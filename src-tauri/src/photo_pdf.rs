//! Turns photos into one PDF that is no larger than a size limit (#259).
//!
//! Each photo becomes a page. The limit, less what the file itself takes, is shared between
//! the pages by how much fine detail each holds ([`detail`]): a page of print and stamps
//! gets up to three times what a blank one does, and bytes a page does not use go to the
//! pages after it. A page is scaled down until a JPEG of it fits its part at a quality
//! worth reading ([`GOOD_QUALITY`]), or it reaches [`MIN_LONG_SIDE`].
//!
//! Where the detail is in a few places (#260), the page is drawn in layers: the whole
//! photo, strongly compressed, with a sharper crop of each detailed area placed exactly
//! over it. A crop that would be no sharper than the page under it is left out.
//!
//! A photo is read twice: once to find its detail, once to be made into its page, so only
//! one is held at a time. If sharing by weight leaves some page too little, every page is
//! made again as the photo alone in equal parts, which reads each a third time; if a page
//! does not fit then either, nothing is written and the job says the limit is too small.
//!
//! The user can turn a page and mark areas of it to keep sharp (#261, [`PageMarks`]). A
//! marked page is its marked areas, drawn first and sharper, over the photo; it is given
//! a larger part of the limit, also when pages are made again, and if its areas still do
//! not fit the job says which photo they are on.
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
use crate::detail::{self, Area, Detail};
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
/// What a page with no detail weighs when the limit is shared out; a page's weight is this
/// and the share of it that is detail.
const BLANK_WEIGHT: f64 = 0.5;
/// The least a page is given, as a part of an equal share: a page thought blank is still
/// a page.
const LEAST_PART: f64 = 0.4;
/// A page is drawn in layers only while its detailed areas cover at most this much of it.
/// Beyond that the whole page is the detail.
const MOST_COVERED: f64 = 0.5;
/// The part of a layered page's bytes its sharper crops are given, for each part of the
/// page they cover, and the most they are given.
const CROP_GAIN: f64 = 3.0;
const MOST_FOR_CROPS: f64 = 0.6;
/// A crop is kept when it has at least this many pixels along a side for each one the page
/// under it has there.
const SHARPER: f64 = 2.0;
/// What a crop is given before its size is counted, in bytes: a JPEG's own tables and
/// headers take about this much however small the picture, so a small mark costs more
/// than its size.
const CROP_START: u64 = 700;
/// A crop is also kept only at this much of the photo's own size or more, along a side:
/// below it, small print is no easier to read than on the page under it.
const CROP_SCALE: f64 = 0.4;
/// The most crops a page is given, the smallest areas first.
const MOST_CROPS: usize = 6;
/// The bytes a crop costs the file beyond its JPEG, as [`image_pdf::overhead`] counts an
/// image.
const CROP_OVERHEAD: u64 = 512;
/// How much of the job's progress is looking for detail; the rest is making the pages.
const LOOKING: f64 = 0.25;

/// A page as a JPEG, and its size in pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageJpeg {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub quality: u8,
}

/// A page in layers: the whole photo, and sharper crops of parts of it, each with the
/// rectangle of the photo it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layered {
    pub background: PageJpeg,
    pub crops: Vec<(Area, PageJpeg)>,
}

impl Layered {
    /// What the page takes of the limit: its JPEGs, and the file's text for each crop.
    pub fn bytes(&self) -> u64 {
        let crops = self.crops.iter();
        let crops: u64 = crops
            .map(|(_, crop)| crop.jpeg.len() as u64 + CROP_OVERHEAD)
            .sum();
        self.background.jpeg.len() as u64 + crops
    }
}

/// Why a page was not made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageError {
    /// The page does not fit its part of the limit at any size tried.
    TooSmall,
    Cancelled,
    /// The page cannot be written as a JPEG.
    Encode,
    /// The areas marked on the page do not fit its part of the limit beside the page.
    Marks,
}

/// The most areas that can be marked on one page.
pub const MOST_MARKS: usize = 12;
/// What a page's marked areas are given of its bytes, at most.
const MOST_FOR_MARKS: f64 = 0.7;
/// A marked area is drawn at this much of the photo's own size or more, along a side.
const MARK_SCALE: f64 = 0.5;
/// What a page with marked areas weighs beyond its detail when the limit is shared out.
const MARKED_WEIGHT: f64 = 1.0;
/// The longest text marks can be written in: a turn, a colon, and [`MOST_MARKS`] areas of
/// four numbers of up to five digits, with their commas and semicolons.
const MARKS_TEXT: usize = 2 + MOST_MARKS * 24;
/// The longest side a JPEG can have, in pixels.
const JPEG_SIDE: u32 = 65_535;
/// The smallest side an image can be drawn at on a page, in points, as the PDF writer
/// allows.
const SMALLEST_DRAWN: f64 = 0.01;
/// What a page's side counts as when an area is marked on it: an area's place and size are
/// in ten-thousandths of the page.
const MARK_UNITS: u32 = 10_000;

/// An area the user marked to keep sharp, in ten-thousandths of the page as it is shown,
/// after its turns, from its top left corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

/// What the user set for one photo: quarter turns clockwise, and areas to keep sharp.
///
/// Written as text, so a job keeps it with its files: the turns, then, if any area is
/// marked, a colon and each area's `x,y,width,height`, with semicolons between areas:
/// `1:500,250,3000,800;6000,9000,1500,500`. Blank is no turn and no area.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PageMarks {
    pub turns: u8,
    pub areas: Vec<Mark>,
}

impl PageMarks {
    /// What `text` says, or `None` if it is not written as [`PageMarks`] are: a turn over
    /// 3, more than [`MOST_MARKS`] areas, or an area that is empty or leaves the page.
    pub fn parse(text: &str) -> Option<Self> {
        if text.is_empty() {
            return Some(Self::default());
        }
        // Longer than any marks can be written: refused before it is read through.
        if text.len() > MARKS_TEXT {
            return None;
        }
        let (turns, areas) = text
            .split_once(':')
            .map_or((text, None), |(t, a)| (t, Some(a)));
        let turns = match turns {
            "0" => 0,
            "1" => 1,
            "2" => 2,
            "3" => 3,
            _ => return None,
        };
        let Some(areas) = areas else {
            return Some(Self {
                turns,
                areas: Vec::new(),
            });
        };
        let areas: Vec<Mark> = areas
            .split(';')
            .map(|area| {
                let mut parts = area.split(',').map(|part| {
                    // Digits only: no sign, no blank, nothing a number parser lets by.
                    let plain = !part.is_empty() && part.len() <= 5;
                    let plain = plain && part.bytes().all(|byte| byte.is_ascii_digit());
                    plain.then(|| part.parse::<u32>().ok()).flatten()
                });
                let mut next = || parts.next().flatten();
                let (x, y, width, height) = (next()?, next()?, next()?, next()?);
                let inside =
                    width > 0 && height > 0 && x + width <= MARK_UNITS && y + height <= MARK_UNITS;
                (inside && parts.next().is_none()).then_some(Mark {
                    x: x as u16,
                    y: y as u16,
                    width: width as u16,
                    height: height as u16,
                })
            })
            .collect::<Option<_>>()?;
        (areas.len() <= MOST_MARKS).then_some(Self { turns, areas })
    }

    /// The marked areas in the pixels of a photo `width` by `height` as it is shown, each
    /// at least a pixel and inside the photo.
    pub fn areas_in(&self, width: u32, height: u32) -> Vec<Area> {
        let along = |part: u16, side: u32, up: bool| {
            let scaled = u64::from(part) * u64::from(side);
            let pixels = if up {
                scaled.div_ceil(u64::from(MARK_UNITS))
            } else {
                scaled / u64::from(MARK_UNITS)
            };
            pixels.min(u64::from(side)) as u32
        };
        self.areas
            .iter()
            .filter_map(|mark| {
                let (x, y) = (along(mark.x, width, false), along(mark.y, height, false));
                let right = along(mark.x + mark.width, width, true);
                let bottom = along(mark.y + mark.height, height, true);
                (right > x && bottom > y).then_some(Area {
                    x,
                    y,
                    width: right - x,
                    height: bottom - y,
                })
            })
            .collect()
    }
}

/// The marks of each of `photos` photos as a job keeps them, from what the page sent:
/// nothing when no photo is turned or marked, else one text a photo. Refused if they are
/// not one a photo or any is not written as [`PageMarks`] are.
pub fn check_marks(marks: Option<Vec<String>>, photos: usize) -> Result<Vec<String>, String> {
    let marks = marks.unwrap_or_default();
    let unread = || "The marked areas could not be read. Mark them again.".to_string();
    if marks.iter().all(String::is_empty) {
        return Ok(Vec::new());
    }
    if marks.len() != photos {
        return Err(unread());
    }
    let plain = PageMarks::default();
    let mut any = false;
    for text in &marks {
        any |= PageMarks::parse(text).ok_or_else(unread)? != plain;
    }
    Ok(if any { marks } else { Vec::new() })
}

/// `image` turned clockwise by `turns` quarter turns.
fn turned(image: DynamicImage, turns: u8) -> DynamicImage {
    match turns % 4 {
        1 => image.rotate90(),
        2 => image.rotate180(),
        3 => image.rotate270(),
        _ => image,
    }
}

/// The photo `source` as its page shows it: read upright, grey or RGB, a transparent one on
/// white, and turned clockwise by `turns` quarter turns. `heif` finds the helper that reads
/// HEIC and AVIF.
fn read_turned(
    source: &Path,
    turns: u8,
    cancel: &AtomicBool,
    heif: &dyn Fn() -> Result<HeifEngine, String>,
) -> Result<DynamicImage, String> {
    let bytes = image_convert::read_source(source)?;
    let read = if image_convert::heif_kind(&bytes).is_some() {
        // The helper reads the file itself.
        drop(bytes);
        heif()
            .and_then(|engine| heif_decode::decode_file(&engine.helper(), source, cancel))
            .map(|(decoded, _)| decoded)
    } else {
        image_convert::decode(&bytes).map_err(|error| error.to_string())
    };
    read.map(|decoded| turned(opaque(decoded.image), turns))
}

/// Lets one page preview be made at a time, and only the latest asked for: a photo is read
/// at its full size to be shown small, so previews asked for in a hurry must not pile up.
#[derive(Debug, Default)]
pub struct PreviewGate {
    asked: std::sync::atomic::AtomicU64,
    making: std::sync::Mutex<()>,
}

impl PreviewGate {
    /// Notes that preview `asked` was asked for. The page numbers its requests, each higher
    /// than the last, so which is the latest does not depend on the order they get here in.
    pub fn ask(&self, asked: u64) {
        self.asked.fetch_max(asked, Ordering::AcqRel);
    }

    /// Runs `make` for the preview asked for as `asked`, once no other is being made,
    /// unless a newer one was asked for by then: then it is dropped without being made.
    pub fn latest<T>(
        &self,
        asked: u64,
        make: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        // A preview that panicked leaves nothing behind to protect.
        let _making = self.making.lock().unwrap_or_else(|held| held.into_inner());
        if self.asked.load(Ordering::Acquire) != asked {
            return Err("A newer preview was asked for.".into());
        }
        make()
    }
}

/// The long side of a page's preview, in pixels: enough to see what an area holds.
pub const PREVIEW_SIDE: u32 = 1000;

/// A small picture of a page, for marking areas on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// The photo `source` as its page will show it after `turns` quarter turns clockwise, no
/// longer than [`PREVIEW_SIDE`] on its long side and never scaled up. The photo is only
/// read; a HEIC or AVIF photo's helper uses a temporary folder of its own, as when the PDF
/// is made.
pub fn preview(
    source: &Path,
    turns: u8,
    cancel: &AtomicBool,
    heif: &dyn Fn() -> Result<HeifEngine, String>,
) -> Result<Preview, String> {
    if turns > 3 {
        return Err("A page can be turned by quarter turns only.".into());
    }
    let image = read_turned(source, turns, cancel, heif)?;
    let small = scaled(&image, PREVIEW_SIDE);
    let fitted = jpeg_fit::fit(&small, usize::MAX)
        .map_err(|_| "This photo could not be shown.".to_string())?;
    Ok(Preview {
        jpeg: fitted.jpeg,
        width: small.width(),
        height: small.height(),
    })
}

/// `image`, grey or RGB, as a page of at most `budget` bytes with each of `marked`, areas
/// of it, drawn sharper over it. The marked areas come first: each has its part by size of
/// at most [`MOST_FOR_MARKS`] of the bytes, and is made at [`MARK_SCALE`] of the photo's
/// own size or more, at a quality worth reading; the photo is then made in what is left.
/// If an area or the photo does not fit so, that is [`PageError::Marks`]. An area that
/// would be no sharper than the photo under it is left out.
pub fn marked_page(
    image: &DynamicImage,
    marked: &[Area],
    budget: u64,
    cancel: &AtomicBool,
) -> Result<Layered, PageError> {
    let bytes = |budget: u64| usize::try_from(budget).unwrap_or(usize::MAX);
    let fixed = CROP_OVERHEAD + CROP_START;
    let count = marked.len() as u64;
    let pool = (budget as f64 * MOST_FOR_MARKS) as u64;
    let Some(shared) = pool.checked_sub(fixed.saturating_mul(count)) else {
        return Err(PageError::Marks);
    };
    let size = |area: &Area| u64::from(area.width) * u64::from(area.height);
    let pixels: u64 = marked.iter().map(size).sum();
    let mut spent = 0u64;
    let mut crops = Vec::with_capacity(marked.len());
    for &area in marked {
        let part = fixed + (shared as f64 * size(&area) as f64 / pixels.max(1) as f64) as u64;
        let longest = area.width.max(area.height);
        let floor = ((f64::from(longest) * MARK_SCALE).ceil() as u32).clamp(1, longest);
        // No larger than a JPEG can be; an area whose smallest size is larger cannot be kept.
        let ceiling = longest.min(JPEG_SIDE);
        if floor > ceiling {
            return Err(PageError::Marks);
        }
        let crop = image.crop_imm(area.x, area.y, area.width, area.height);
        let kept = match sized_jpeg(&crop, bytes(part - CROP_OVERHEAD), floor, ceiling, cancel) {
            Ok(kept) if kept.quality >= GOOD_QUALITY => kept,
            Err(PageError::Cancelled) => return Err(PageError::Cancelled),
            Err(PageError::Encode) => return Err(PageError::Encode),
            _ => return Err(PageError::Marks),
        };
        spent += kept.jpeg.len() as u64 + CROP_OVERHEAD;
        crops.push((area, kept));
    }
    let background = match page_jpeg(image, bytes(budget.saturating_sub(spent)), cancel) {
        Ok(background) => background,
        Err(PageError::TooSmall) => return Err(PageError::Marks),
        Err(error) => return Err(error),
    };
    // With room for the photo nearly as it is, a crop can be the softer of the two.
    let scale = f64::from(background.width.max(background.height))
        / f64::from(image.width().max(image.height()));
    crops.retain(|(area, crop)| {
        let own = f64::from(area.width.max(area.height));
        f64::from(crop.width.max(crop.height)) / own > scale
    });
    Ok(Layered { background, crops })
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
    let floor = MIN_LONG_SIDE.min(longest);
    let ceiling = longest.min(MAX_LONG_SIDE).max(floor);
    sized_jpeg(image, budget, floor, ceiling, cancel)
}

/// [`page_jpeg`] with the long side kept from `floor` to `ceiling` pixels, which are no
/// longer than the image's own and in that order.
fn sized_jpeg(
    image: &DynamicImage,
    budget: usize,
    floor: u32,
    ceiling: u32,
    cancel: &AtomicBool,
) -> Result<PageJpeg, PageError> {
    let longest = image.width().max(image.height());
    let pixels = f64::from(image.width()) * f64::from(image.height());
    let suggested =
        (budget as f64 * 8.0 / START_BITS_PER_PIXEL / pixels).sqrt() * f64::from(longest);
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

/// How much of `image` the areas of `detail` cover, from 0 to 1.
fn covered(image: &DynamicImage, areas: &[Area]) -> f64 {
    let areas = areas.iter();
    let pixels: f64 = areas
        .map(|area| f64::from(area.width) * f64::from(area.height))
        .sum();
    pixels / (f64::from(image.width()) * f64::from(image.height())).max(1.0)
}

/// The part of a layered page's `budget` its crops of `areas` are given: each crop's fixed
/// cost, and [`CROP_GAIN`] times the part of the page the areas cover; at most
/// [`MOST_FOR_CROPS`].
fn crops_part(image: &DynamicImage, areas: &[Area], budget: u64) -> f64 {
    let fixed = (CROP_OVERHEAD + CROP_START) * areas.len() as u64;
    let starts = fixed as f64 / (budget as f64).max(1.0);
    (starts + covered(image, areas) * CROP_GAIN).min(MOST_FOR_CROPS)
}

/// `image`, grey or RGB, as a page of at most `budget` bytes, in layers where `detail`,
/// found in this image, is in a few places: the whole photo first, in what the crops are
/// not given, then each area as large as its part of the rest allows. A crop is left out
/// if it would not be [`SHARPER`] than the page under it at a quality worth reading, and
/// its bytes go to the crops after it. A page with no areas, or mostly areas, is the photo
/// alone, as [`page_jpeg`] makes it.
pub fn layered_page(
    image: &DynamicImage,
    detail: &Detail,
    budget: u64,
    cancel: &AtomicBool,
) -> Result<Layered, PageError> {
    let bytes = |budget: u64| usize::try_from(budget).unwrap_or(usize::MAX);
    let alone = |cancel: &AtomicBool| {
        page_jpeg(image, bytes(budget), cancel).map(|background| Layered {
            background,
            crops: Vec::new(),
        })
    };
    if detail.areas.is_empty() || covered(image, &detail.areas) > MOST_COVERED {
        return alone(cancel);
    }
    // The smallest areas first: a page number costs little, and what is left when a large
    // area's turn comes says whether it can be kept.
    let size = |area: &Area| u64::from(area.width) * u64::from(area.height);
    let mut areas = detail.areas.clone();
    areas.sort_by_key(size);
    areas.truncate(MOST_CROPS);
    // What every crop takes whatever its size.
    let fixed = CROP_OVERHEAD + CROP_START;
    // Counted from the areas that can become crops, not from those left out.
    let for_crops = crops_part(image, &areas, budget);
    let background = match page_jpeg(
        image,
        bytes((budget as f64 * (1.0 - for_crops)) as u64),
        cancel,
    ) {
        Ok(background) => background,
        // Too little for the photo once the crops have their part: it has it all.
        Err(PageError::TooSmall) => return alone(cancel),
        Err(error) => return Err(error),
    };
    // Crops are no use over a page too rough to read: the photo has all the bytes.
    if background.quality < GOOD_QUALITY {
        return alone(cancel);
    }
    // How many of the page's pixels stand for one of the photo's, along a side.
    let scale = f64::from(background.width.max(background.height))
        / f64::from(image.width().max(image.height()));
    // The crops have their part and no more: what the page did not use goes to later pages.
    let mut left = budget
        .saturating_sub(background.jpeg.len() as u64)
        .min((budget as f64 * for_crops) as u64);
    // Too little for every crop's fixed cost: the largest areas go without.
    while left < fixed * areas.len() as u64 && areas.pop().is_some() {}
    let mut pixels_left: u64 = areas.iter().map(size).sum();
    let mut crops = Vec::new();
    for (index, area) in areas.iter().copied().enumerate() {
        // Its fixed cost, and its part by size of what is left once every crop still to
        // come has its own.
        let pixels = size(&area);
        let later = fixed * (areas.len() - index - 1) as u64;
        let shared = left.saturating_sub(later + fixed);
        let part = fixed + (shared as f64 * pixels as f64 / pixels_left.max(1) as f64) as u64;
        let part = part.min(left);
        pixels_left -= pixels;
        let longest = area.width.max(area.height);
        let floor = (f64::from(longest) * (scale * SHARPER).max(CROP_SCALE)).ceil();
        // The page already shows the photo nearly as it is: a crop adds nothing.
        if floor > f64::from(longest) || part <= CROP_OVERHEAD {
            continue;
        }
        let crop = image.crop_imm(area.x, area.y, area.width, area.height);
        let fit = |part: u64, ceiling: u32| {
            let fitted = sized_jpeg(
                &crop,
                bytes(part - CROP_OVERHEAD),
                floor as u32,
                ceiling,
                cancel,
            );
            match fitted {
                Ok(kept) if kept.quality >= GOOD_QUALITY => Ok(Some(kept)),
                Err(PageError::Cancelled) => Err(PageError::Cancelled),
                _ => Ok(None),
            }
        };
        // Dense print can need more than its size's part: once more with twice as much, as
        // far as the crops still to come leave it, at the smallest size worth keeping.
        let twice = (part * 2).min(left.saturating_sub(later));
        let kept = match fit(part, longest)? {
            Some(kept) => kept,
            None if twice > part => match fit(twice, floor as u32)? {
                Some(kept) => kept,
                None => continue,
            },
            None => continue,
        };
        left -= kept.jpeg.len() as u64 + CROP_OVERHEAD;
        crops.push((area, kept));
    }
    // With no crop kept, the photo has all the bytes after all.
    if crops.is_empty() {
        return alone(cancel);
    }
    Ok(Layered { background, crops })
}

/// What a page weighs when the limit is shared out: more the more of it is detail.
pub fn weight(detail: &Detail) -> f64 {
    // A share that is not a number counts as none.
    let share = if detail.share.is_nan() {
        0.0
    } else {
        detail.share.clamp(0.0, 1.0)
    };
    BLANK_WEIGHT + share
}

/// The bytes a page is given of the `left` that it and the pages after it share:
/// `weights` holds its weight first, then theirs. Never less than [`LEAST_PART`] of an
/// equal share, nor more than is left.
pub fn page_budget(left: u64, weights: &[f64]) -> u64 {
    let Some(&own) = weights.first() else {
        return 0;
    };
    let all: f64 = weights.iter().sum();
    let by_weight = if all > 0.0 {
        left as f64 * own / all
    } else {
        0.0
    };
    let least = left as f64 / weights.len() as f64 * LEAST_PART;
    (by_weight.max(least) as u64).min(left)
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
/// `marks` is empty, or holds each photo's [`PageMarks`] as text: its turns, and the areas
/// to keep sharp on it.
/// `reserved` is told about the temporary output before anything is written to it, so a
/// crash leaves it recorded for cleanup. `heif` finds the helper that reads HEIC and AVIF.
pub fn run(
    sources: &[PathBuf],
    marks: &[String],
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

    // What the user set for each photo: none, or one a photo.
    let unread = || "The marked areas could not be read. Mark them again.".to_string();
    let marks: Vec<PageMarks> = if marks.is_empty() {
        vec![PageMarks::default(); sources.len()]
    } else if marks.len() == sources.len() {
        let read: Option<Vec<PageMarks>> =
            marks.iter().map(|text| PageMarks::parse(text)).collect();
        match read {
            Some(read) => read,
            None => return stop(unread()),
        }
    } else {
        return stop(unread());
    };
    // A page with marked areas has more to carry than its detail says.
    let marked_weight = |index: usize| {
        if marks[index].areas.is_empty() {
            0.0
        } else {
            MARKED_WEIGHT
        }
    };

    report(JobUpdate::Merging);
    let named = |source: &Path, message: String| format!("{}: {message}", name_of(source));
    // A photo read upright, grey or RGB.
    let load = |source: &Path, turns: u8| -> Result<DynamicImage, String> {
        read_turned(source, turns, cancel, heif).map_err(|message| named(source, message))
    };
    let mut progress = |done: f64| {
        report(JobUpdate::Progress(Progress {
            out_seconds: None,
            fraction: Some(done),
            done: false,
        }));
    };
    let count = sources.len() as f64;

    // First, where each photo's detail is, so the limit can be shared out by it. A photo
    // is read again to be made into its page: only one is held at a time.
    let mut details: Vec<((u32, u32), Detail)> = Vec::with_capacity(sources.len());
    for (index, source) in sources.iter().enumerate() {
        if cancelled() {
            return JobEnd::Cancelled { cleaned: true };
        }
        let image = match load(source, marks[index].turns) {
            Ok(image) => image,
            Err(message) => return stop(message),
        };
        details.push(((image.width(), image.height()), detail::find(&image)));
        progress(LOOKING * (index + 1) as f64 / count);
    }
    let mut weights: Vec<f64> = details
        .iter()
        .enumerate()
        .map(|(index, (_, detail))| weight(detail) + marked_weight(index))
        .collect();

    // Each page's layers, and the page's size in points, in the photo's own shape.
    struct Made {
        page: Layered,
        /// The photo's size in pixels.
        own: (u32, u32),
        /// The page's size in points.
        size: (f64, f64),
    }
    let mut pages: Vec<Made> = Vec::with_capacity(sources.len());
    let whole = left;
    // By weight first. If a page then has too little, every page is made again as it was
    // before pages were weighed or layered: the photo alone, in equal parts. So neither
    // fails a job that plain pages in equal parts would finish. Making them again reads
    // each photo a third time. Marked areas are kept then too, with a larger part for
    // their pages: only if they still do not fit does the job say so.
    let plain = Detail {
        areas: Vec::new(),
        share: 0.0,
    };
    let mut even = false;
    'pages: loop {
        pages.clear();
        left = whole;
        if even {
            for (index, weight) in weights.iter_mut().enumerate() {
                *weight = 1.0 + marked_weight(index);
            }
        }
        for (index, source) in sources.iter().enumerate() {
            if cancelled() {
                return JobEnd::Cancelled { cleaned: true };
            }
            let image = match load(source, marks[index].turns) {
                Ok(image) => image,
                Err(message) => return stop(message),
            };
            let own = (image.width(), image.height());
            let Some(size) = page_size(own.0, own.1) else {
                return stop(named(
                    source,
                    "This photo is too long and thin to be a page.".into(),
                ));
            };
            // A photo changed since it was looked at is looked at again, and weighed again.
            let again;
            let detail = if details[index].0 == own {
                &details[index].1
            } else {
                again = detail::find(&image);
                if !even {
                    weights[index] = weight(&again) + marked_weight(index);
                }
                &again
            };
            let detail = if even { &plain } else { detail };
            let budget = page_budget(left, &weights[index..]);
            // Areas the user marked are the page's layers; else those found on it.
            let marked = marks[index].areas_in(own.0, own.1);
            let made = if marked.is_empty() {
                layered_page(&image, detail, budget, cancel)
            } else {
                marked_page(&image, &marked, budget, cancel)
            };
            let page = match made {
                Ok(page) => page,
                Err(PageError::Cancelled) => return JobEnd::Cancelled { cleaned: true },
                Err(PageError::TooSmall | PageError::Marks) if !even => {
                    even = true;
                    continue 'pages;
                }
                Err(PageError::TooSmall) => return stop(too_small(sources.len())),
                Err(PageError::Marks) => {
                    return stop(named(
                        source,
                        "The areas marked on this photo need more than the size limit \
                         allows. Choose a larger limit, or mark less."
                            .into(),
                    ));
                }
                Err(PageError::Encode) => {
                    return stop(named(
                        source,
                        "This photo could not be made into a page.".into(),
                    ));
                }
            };
            left = left.saturating_sub(page.bytes());
            pages.push(Made { page, own, size });
            // Pages made a second time are not counted a second time.
            if !even {
                progress(LOOKING + (1.0 - LOOKING) * (index + 1) as f64 / count);
            }
        }
        if even {
            progress(1.0);
        }
        break;
    }

    let layout: Vec<Page<'_>> = pages
        .iter()
        .map(|Made { page, own, size }| {
            let (width, height) = *size;
            let across = |pixels: u32| f64::from(pixels) * width / f64::from(own.0);
            let down = |pixels: u32| f64::from(pixels) * height / f64::from(own.1);
            let mut images = vec![Placed {
                jpeg: &page.background.jpeg,
                x: 0.0,
                y: 0.0,
                width,
                height,
            }];
            // A crop goes exactly over the part of the photo it shows; a page is measured
            // from its lower left corner.
            let drawn = page.crops.iter().map(|(area, crop)| Placed {
                jpeg: &crop.jpeg,
                x: across(area.x),
                y: height - down(area.y + area.height),
                width: across(area.width),
                height: down(area.height),
            });
            // On a page far longer than it is wide, a thin area can be too small to draw:
            // the page under it shows it.
            let drawn = drawn.filter(|placed| placed.width.min(placed.height) >= SMALLEST_DRAWN);
            images.extend(drawn);
            Page {
                width,
                height,
                images,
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
    use image::{GrayImage, RgbImage, Rgba, RgbaImage};

    fn never() -> AtomicBool {
        AtomicBool::new(false)
    }

    fn load_rgb(path: &Path) -> DynamicImage {
        opaque(
            image_convert::decode(&fs::read(path).unwrap())
                .unwrap()
                .image,
        )
    }

    /// The page as a reader draws it, at the photo's own size: the background stretched
    /// over it and each crop stretched over its area.
    pub(crate) fn shown(image: &DynamicImage, page: &Layered) -> image::RgbImage {
        let decode = |jpeg: &[u8], width: u32, height: u32| {
            image::load_from_memory(jpeg)
                .unwrap()
                .resize_exact(width, height, FilterType::Triangle)
                .to_rgb8()
        };
        let mut shown = decode(&page.background.jpeg, image.width(), image.height());
        for (area, crop) in &page.crops {
            let over = decode(&crop.jpeg, area.width, area.height);
            image::imageops::replace(&mut shown, &over, i64::from(area.x), i64::from(area.y));
        }
        shown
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
            assert!(
                (page.width * 3).abs_diff(page.height * 4) <= 4,
                "{}x{}",
                page.width,
                page.height
            );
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

    /// A photographed page: grainy paper with print over each of `patches`, in strokes
    /// wide enough to be found at the size a photo is searched at.
    fn document(width: u32, height: u32, patches: &[Area]) -> DynamicImage {
        let mut seed = 0x9e37_79b9u32;
        let mut page = GrayImage::from_fn(width, height, |_, _| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            image::Luma([210 + (seed % 16) as u8])
        });
        for patch in patches {
            for y in patch.y..patch.y + patch.height {
                for x in patch.x..patch.x + patch.width {
                    if (y - patch.y) % 38 < 24 && (x - patch.x) % 16 < 7 {
                        page.put_pixel(x, y, image::Luma([35]));
                    }
                }
            }
        }
        DynamicImage::ImageLuma8(page)
    }

    fn area(x: u32, y: u32, width: u32, height: u32) -> Area {
        Area {
            x,
            y,
            width,
            height,
        }
    }

    /// How far `shown` is from `image` over `area`: the mean square of the difference.
    fn error(image: &DynamicImage, shown: &image::RgbImage, area: Area) -> f64 {
        let image = image.to_rgb8();
        let mut total = 0.0;
        for y in area.y..area.y + area.height {
            for x in area.x..area.x + area.width {
                let apart =
                    f64::from(image.get_pixel(x, y).0[0]) - f64::from(shown.get_pixel(x, y).0[0]);
                total += apart * apart;
            }
        }
        total / (f64::from(area.width) * f64::from(area.height))
    }

    #[test]
    fn detail_in_a_few_places_is_drawn_sharper_over_the_page_within_the_same_bytes() {
        let patches = [area(136, 104, 264, 114), area(1136, 904, 264, 114)];
        let image = document(1600, 1200, &patches);
        let detail = detail::find(&image);
        assert_eq!(detail.areas.len(), 2, "{detail:?}");
        let budget = 8_000;
        let page = layered_page(&image, &detail, budget, &never()).unwrap();
        assert!(page.bytes() <= budget, "{}", page.bytes());
        // Dense print is dear: the bytes may not stretch to both areas.
        assert!(!page.crops.is_empty(), "over {} px", page.background.width);
        let scale = f64::from(page.background.width) / 1600.0;
        for (around, crop) in &page.crops {
            // Each crop shows a found area, at a quality worth reading, with more pixels
            // for each of the photo's than the page under it and at least CROP_SCALE.
            assert!(detail.areas.contains(around));
            assert!(crop.quality >= GOOD_QUALITY, "{crop:?}");
            let sharper =
                f64::from(crop.width.max(crop.height)) / f64::from(around.width.max(around.height));
            assert!(
                sharper >= (scale * SHARPER).max(CROP_SCALE),
                "{sharper} {scale}"
            );
            let read = image::load_from_memory(&crop.jpeg).unwrap();
            assert_eq!((read.width(), read.height()), (crop.width, crop.height));
        }
        // Against the photo alone in the same bytes, the print under a crop is clearly closer to the
        // photo's, and the rest of the page is not far worse.
        let alone = Layered {
            background: page_jpeg(&image, budget as usize, &never()).unwrap(),
            crops: Vec::new(),
        };
        let (layered, uniform) = (shown(&image, &page), shown(&image, &alone));
        for (patch, _) in &page.crops {
            let patch = *patch;
            let (sharp, soft) = (
                error(&image, &layered, patch),
                error(&image, &uniform, patch),
            );
            assert!(sharp < soft * 0.8, "{patch:?}: {sharp} against {soft}");
        }
        let paper = area(600, 400, 400, 330);
        let (with, without) = (
            error(&image, &layered, paper),
            error(&image, &uniform, paper),
        );
        assert!(with < without * 1.5, "{with} against {without}");
    }

    #[test]
    fn a_page_with_no_detail_or_mostly_detail_is_the_photo_alone() {
        let blank = document(1600, 1200, &[]);
        let none = detail::find(&blank);
        assert_eq!(none.areas, []);
        let page = layered_page(&blank, &none, 30_000, &never()).unwrap();
        assert_eq!(page.crops, []);
        assert_eq!(
            page.background,
            page_jpeg(&blank, 30_000, &never()).unwrap()
        );
        assert_eq!(page.bytes(), page.background.jpeg.len() as u64);

        let full = document(1600, 1200, &[area(0, 0, 1600, 1200)]);
        let all = detail::find(&full);
        assert!(covered(&full, &all.areas) > MOST_COVERED, "{all:?}");
        let page = layered_page(&full, &all, 30_000, &never()).unwrap();
        assert_eq!(page.crops, []);
        assert_eq!(page.background, page_jpeg(&full, 30_000, &never()).unwrap());
    }

    #[test]
    fn crops_that_cannot_be_sharper_are_left_out_and_a_page_still_fits() {
        let patches = [area(136, 104, 264, 114), area(1136, 904, 264, 114)];
        let image = document(1600, 1200, &patches);
        let detail = detail::find(&image);
        // Room for the whole photo as it is: nothing to add.
        let roomy = layered_page(&image, &detail, 50_000_000, &never()).unwrap();
        assert_eq!(roomy.crops, []);
        assert_eq!(roomy.background.width, 1600);
        // Barely room for the page: it is made, with whatever crops still fit.
        let least = page_jpeg(&image, 4_000, &never()).unwrap().jpeg.len() as u64;
        for budget in [least, least + 600, 6_000, 9_000] {
            let tight = layered_page(&image, &detail, budget, &never()).unwrap();
            assert!(tight.bytes() <= budget, "{budget}: {}", tight.bytes());
            for (_, crop) in &tight.crops {
                assert!(crop.quality >= GOOD_QUALITY);
            }
        }
        assert_eq!(
            layered_page(&image, &detail, 300, &never()),
            Err(PageError::TooSmall)
        );
        assert_eq!(
            layered_page(&image, &detail, 8_000, &AtomicBool::new(true)),
            Err(PageError::Cancelled)
        );
        // More areas than a page is given crops: the smallest are the ones kept.
        let many: Vec<Area> = (0..9)
            .map(|at| area(64 + at % 3 * 520, 100 + at / 3 * 380, 96 + at * 12, 76))
            .collect();
        let image = document(1600, 1200, &many);
        let detail = detail::find(&image);
        assert_eq!(detail.areas.len(), 9, "{detail:?}");
        let page = layered_page(&image, &detail, 16_000, &never()).unwrap();
        // Only the smallest six are tried, and those kept are among them.
        let count = page.crops.len();
        assert!((1..=MOST_CROPS).contains(&count), "{count} crops");
        let mut widths: Vec<u32> = detail.areas.iter().map(|around| around.width).collect();
        widths.sort_unstable();
        for (around, _) in &page.crops {
            assert!(around.width <= widths[MOST_CROPS - 1], "{around:?}");
        }
    }

    #[test]
    fn the_crops_part_is_counted_from_the_areas_kept_and_is_all_they_spend() {
        // Six small areas and six large: only the small can become crops, and only they
        // take bytes from the page.
        let image = document(1600, 1200, &[]);
        let small: Vec<Area> = (0..6).map(|at| area(40 + at * 100, 40, 40, 40)).collect();
        let large: Vec<Area> = (0..6)
            .map(|at| area(40 + at * 250, 400, 200, 200))
            .collect();
        let part = crops_part(&image, &small, 100_000);
        assert!((part * 100_000.0 - 8772.0).abs() < 1.0, "{part}");
        assert_eq!(crops_part(&image, &[], 100_000), 0.0);
        assert_eq!(crops_part(&image, &large, 10_000), MOST_FOR_CROPS);
        assert_eq!(crops_part(&image, &small, 0), MOST_FOR_CROPS);
        let both = Detail {
            areas: small.iter().chain(&large).copied().collect(),
            share: 0.2,
        };
        // Whatever the page leaves over, the crops stay within their part of the budget.
        let patches = [area(136, 104, 264, 114), area(1136, 904, 264, 114)];
        let printed = document(1600, 1200, &patches);
        let detail = detail::find(&printed);
        for (image, detail) in [(&image, &both), (&printed, &detail)] {
            for budget in [8_000u64, 30_000, 200_000] {
                let page = layered_page(image, detail, budget, &never()).unwrap();
                let mut kept: Vec<Area> = page.crops.iter().map(|(around, _)| *around).collect();
                kept.sort_by_key(|around| u64::from(around.width) * u64::from(around.height));
                let spent = page.bytes() - page.background.jpeg.len() as u64;
                // The pool counted from the six smallest areas, which is what was tried.
                let mut tried = detail.areas.clone();
                tried.sort_by_key(|around| u64::from(around.width) * u64::from(around.height));
                tried.truncate(MOST_CROPS);
                let pool = budget as f64 * crops_part(image, &tried, budget);
                assert!(spent as f64 <= pool, "{budget}: {spent} of {pool}");
                assert!(
                    spent as f64 <= budget as f64 * MOST_FOR_CROPS,
                    "{budget}: {spent}"
                );
                assert!(
                    kept.iter()
                        .all(|around| around.width <= 40 || image == &printed)
                );
            }
        }
    }

    #[test]
    fn marks_are_read_from_their_text_and_anything_else_is_refused() {
        let mark = |x, y, width, height| Mark {
            x,
            y,
            width,
            height,
        };
        let marks = |turns, areas: &[Mark]| {
            Some(PageMarks {
                turns,
                areas: areas.to_vec(),
            })
        };
        assert_eq!(PageMarks::parse(""), marks(0, &[]));
        assert_eq!(PageMarks::parse("0"), marks(0, &[]));
        assert_eq!(PageMarks::parse("3"), marks(3, &[]));
        assert_eq!(
            PageMarks::parse("1:500,250,3000,800;0,0,10000,10000"),
            marks(1, &[mark(500, 250, 3000, 800), mark(0, 0, 10_000, 10_000)])
        );
        assert_eq!(
            PageMarks::parse("0:9999,9999,1,1"),
            marks(0, &[mark(9999, 9999, 1, 1)])
        );
        let most = ["1,1,1,1"; MOST_MARKS].join(";");
        assert_eq!(
            PageMarks::parse(&format!("0:{most}")).unwrap().areas.len(),
            MOST_MARKS
        );
        for wrong in [
            "4",
            "-1",
            "01",
            " 1",
            "1 ",
            "x",
            "1:",
            ":1,1,1,1",
            "1:1,1,1",
            "1:1,1,1,1,1",
            "1:1,1,1,1;",
            "1:1,1,0,1",
            "1:1,1,1,0",
            "1:9999,0,2,1",
            "1:0,9999,1,2",
            "1:+1,1,1,1",
            "1:1,1,1,1.0",
            "1:1, 1,1,1",
            "1:100000,1,1,1",
            "1:1,1,1,-1",
            "1:٣,1,1,1",
            "1:1,1,1,1:2",
        ] {
            assert_eq!(PageMarks::parse(wrong), None, "{wrong:?}");
        }
        assert_eq!(PageMarks::parse(&format!("0:{most};1,1,1,1")), None);
        // The longest marks there can be are read; anything longer is not read through.
        let longest = format!("3:{}", ["10000,10000,10000,10000"; MOST_MARKS].join(";"));
        assert!(longest.len() <= MARKS_TEXT && longest.len() + 2 > MARKS_TEXT);
        assert_eq!(
            PageMarks::parse(&longest.replace("10000,10000,", "0,0,"))
                .map(|marks| marks.areas.len()),
            Some(MOST_MARKS)
        );
        let endless = format!("0:{}", "0,0,1,1;".repeat(2_000_000));
        let started = std::time::Instant::now();
        assert_eq!(PageMarks::parse(&endless), None);
        assert!(started.elapsed().as_millis() < 50);

        // What the page sends: nothing kept when no photo is turned or marked.
        let texts = |texts: &[&str]| Some(texts.iter().map(|text| text.to_string()).collect());
        assert_eq!(check_marks(None, 3), Ok(Vec::new()));
        assert_eq!(check_marks(texts(&["", "", ""]), 3), Ok(Vec::new()));
        assert_eq!(check_marks(texts(&["0", "", "0"]), 3), Ok(Vec::new()));
        assert_eq!(check_marks(texts(&["", ""]), 3), Ok(Vec::new()));
        let kept = check_marks(texts(&["", "2", "0:1,1,1,1"]), 3).unwrap();
        assert_eq!(kept, ["", "2", "0:1,1,1,1"]);
        assert!(check_marks(texts(&["1", ""]), 3).is_err());
        assert!(check_marks(texts(&["1", "", "x"]), 3).is_err());
    }

    #[test]
    fn marked_areas_are_in_the_photo_s_pixels_and_never_outside_it() {
        let marks =
            PageMarks::parse("0:500,2500,3000,1000;0,0,10000,10000;9999,9999,1,1;3333,3333,1,1")
                .unwrap();
        assert_eq!(
            marks.areas_in(1600, 1200),
            [
                area(80, 300, 480, 120),
                area(0, 0, 1600, 1200),
                area(1599, 1199, 1, 1),
                area(533, 399, 1, 2)
            ]
        );
        // On a photo of a few pixels every area is still at least one of them.
        for around in marks.areas_in(3, 2) {
            assert!(around.width >= 1 && around.height >= 1);
            assert!(around.x + around.width <= 3 && around.y + around.height <= 2);
        }
        assert_eq!(PageMarks::default().areas_in(1600, 1200), []);
        // A turn swaps the sides before areas are placed.
        let wide = DynamicImage::ImageLuma8(GrayImage::from_fn(4, 2, |x, y| {
            image::Luma([(x + y * 4) as u8])
        }));
        let once = turned(wide.clone(), 1);
        assert_eq!((once.width(), once.height()), (2, 4));
        // The top left pixel goes to the top right.
        assert_eq!(once.to_luma8().get_pixel(1, 0).0, [0]);
        assert_eq!(turned(wide.clone(), 2).to_luma8().get_pixel(3, 1).0, [0]);
        assert_eq!(turned(wide.clone(), 3).to_luma8().get_pixel(0, 3).0, [0]);
        assert_eq!(turned(wide.clone(), 0), wide);
    }

    #[test]
    fn a_marked_area_is_drawn_sharper_than_the_same_page_shows_it_unmarked() {
        // Print the detector is not asked about: the mark alone decides.
        let print = area(136, 104, 264, 114);
        let image = document(1600, 1200, &[print, area(1136, 904, 264, 114)]);
        let marked = [area(120, 90, 300, 150)];
        let budget = 9_000;
        let page = marked_page(&image, &marked, budget, &never()).unwrap();
        assert!(page.bytes() <= budget, "{}", page.bytes());
        assert_eq!(page.crops.len(), 1);
        let (around, crop) = &page.crops[0];
        assert_eq!(*around, marked[0]);
        assert!(
            crop.quality >= GOOD_QUALITY && crop.width >= 150,
            "{crop:?}"
        );
        let plain = Layered {
            background: page_jpeg(&image, budget as usize, &never()).unwrap(),
            crops: Vec::new(),
        };
        let (with, without) = (
            error(&image, &shown(&image, &page), print),
            error(&image, &shown(&image, &plain), print),
        );
        assert!(with < without * 0.8, "{with} against {without}");

        // Marks that cannot fit beside the page are said to be the reason.
        let whole = [area(0, 0, 1600, 1200)];
        assert_eq!(
            marked_page(&image, &whole, 3_000, &never()),
            Err(PageError::Marks)
        );
        assert_eq!(
            marked_page(&image, &marked, 1_000, &never()),
            Err(PageError::Marks)
        );
        assert_eq!(
            marked_page(&image, &marked, 0, &never()),
            Err(PageError::Marks)
        );
        assert_eq!(
            marked_page(&image, &marked, budget, &AtomicBool::new(true)),
            Err(PageError::Cancelled)
        );
        // With room for the photo as it is, a crop would only be softer: it is left out.
        let roomy = marked_page(&image, &marked, 50_000_000, &never()).unwrap();
        assert_eq!((roomy.crops.len(), roomy.background.width), (0, 1600));
        // A mark longer than a JPEG can be is made at a size one can be.
        let long = DynamicImage::ImageLuma8(GrayImage::from_pixel(70_000, 10, image::Luma([255])));
        let page = marked_page(&long, &[area(0, 0, 70_000, 10)], 1_000_000, &never()).unwrap();
        assert!(page.bytes() <= 1_000_000);
        for (_, crop) in &page.crops {
            assert!(
                crop.width <= JPEG_SIDE && crop.width >= 35_000,
                "{}",
                crop.width
            );
        }
        // Marks that overlap, or reach the photo's edge, are each drawn.
        let over = [
            area(100, 80, 300, 150),
            area(250, 150, 300, 150),
            area(1300, 1050, 300, 150),
        ];
        let page = marked_page(&image, &over, 30_000, &never()).unwrap();
        assert!(
            page.bytes() <= 30_000 && page.crops.len() == 3,
            "{}",
            page.crops.len()
        );
    }

    #[test]
    fn a_page_of_detail_is_given_more_of_the_limit_than_a_blank_one() {
        let of = |share: f64| Detail {
            areas: Vec::new(),
            share,
        };
        let (blank, busy) = (weight(&of(0.0)), weight(&of(1.0)));
        assert_eq!((blank, busy), (0.5, 1.5));
        assert_eq!(weight(&of(7.0)), busy);
        assert_eq!(weight(&of(-1.0)), blank);
        assert!(weight(&of(f64::NAN)).is_finite());
        // What is left is shared by weight, and the last page has all of it.
        assert_eq!(page_budget(1000, &[busy, blank]), 750);
        assert_eq!(page_budget(1000, &[blank, busy]), 250);
        assert_eq!(page_budget(1000, &[blank]), 1000);
        assert_eq!(page_budget(1000, &[]), 0);
        // Never less than four tenths of an equal share, nor more than is left.
        assert_eq!(page_budget(1000, &[0.0, 1.0, 1.0, 1.0]), 100);
        assert_eq!(page_budget(1000, &[0.0, 0.0]), 200);
        assert_eq!(page_budget(0, &[blank, busy]), 0);
        assert_eq!(page_budget(u64::MAX, &[busy]), u64::MAX);
        // Given in turn, the parts never come to more than there was.
        let weights = [busy, blank, blank, busy, 0.7];
        let mut left = 1_000_000u64;
        for index in 0..weights.len() {
            let part = page_budget(left, &weights[index..]);
            assert!(part <= left && part > 0);
            left -= part;
        }
        assert_eq!(left, 0);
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
            make_marked(sources, &[], limit, cancel)
        }

        fn make_marked(
            sources: &[PathBuf],
            marks: &[&str],
            limit: u64,
            cancel: &AtomicBool,
        ) -> (JobEnd, Vec<JobUpdate>) {
            let marks: Vec<String> = marks.iter().map(|text| text.to_string()).collect();
            let mut updates = Vec::new();
            let end = run(
                sources,
                &marks,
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
                // Each photo is looked at, then made into its page.
                assert_eq!(updates.len(), 10);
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

        #[test]
        fn a_page_with_detail_is_written_in_layers_within_the_limit() {
            let temp = TempDir::new("photo-pdf-layers");
            let patches = [area(136, 104, 264, 114), area(1136, 904, 264, 114)];
            let (plain, printed) = (temp.0.join("plain.png"), temp.0.join("printed.png"));
            document(1600, 1200, &[]).save(&plain).unwrap();
            document(1600, 1200, &patches).save(&printed).unwrap();
            let limit = 50_000;
            // Four plain pages beside the printed one keep its part of the limit tight, where
            // crops pay.
            let sources = [&plain, &printed, &plain, &plain, &plain].map(Clone::clone);
            let (end, _) = make(&sources, limit, &never());
            let JobEnd::Finished { output, .. } = end else {
                panic!("{end:?}")
            };
            let pdf = fs::read(&output).unwrap();
            assert!(pdf.len() as u64 <= limit, "{}", pdf.len());
            assert!(pdf.len() as u64 > limit / 2, "{}", pdf.len());
            let text = String::from_utf8_lossy(&pdf);
            assert!(text.contains("/Count 5 /Kids"));
            // A plain page is one image; the printed one is the photo and a crop or two,
            // each drawn where its area is on a page 842 by 631.5 points, measured from the
            // bottom.
            let images = text.matches("/Subtype /Image").count();
            assert!(images == 6 || images == 7, "{images}");
            let draws: Vec<&str> = text
                .lines()
                .filter(|line| line.ends_with(" Do Q"))
                .collect();
            assert_eq!(draws.len(), images, "{draws:?}");
            assert!(draws.iter().all(|draw| draw.starts_with("q ")), "{draws:?}");
            let placed = |at: usize| -> Vec<f64> {
                let numbers = draws[at].split(' ').filter_map(|word| word.parse().ok());
                numbers.collect()
            };
            assert_eq!(placed(1), [842.0, 0.0, 0.0, 631.5, 0.0, 0.0]);
            let detail = detail::find(&document(1600, 1200, &patches));
            // Each crop is drawn exactly over one of the areas found.
            let over = |around: &Area| {
                [
                    f64::from(around.width) * 842.0 / 1600.0,
                    0.0,
                    0.0,
                    f64::from(around.height) * 631.5 / 1200.0,
                    f64::from(around.x) * 842.0 / 1600.0,
                    631.5 - f64::from(around.y + around.height) * 631.5 / 1200.0,
                ]
            };
            assert_eq!(detail.areas.len(), 2);
            for at in 2..images - 3 {
                let crop = placed(at);
                let matches = |around: &Area| {
                    let expected = over(around);
                    crop.iter()
                        .zip(expected)
                        .all(|(is, should)| (is - should).abs() < 0.01)
                };
                assert!(
                    detail.areas.iter().any(matches),
                    "{crop:?} {:?}",
                    detail.areas
                );
            }
            if let Some(engine) = test_pdf::engine() {
                let info = crate::pdf_info::page_count(&engine, &output).unwrap();
                assert_eq!((info.pages, info.repaired), (5, false));
            }
        }

        #[test]
        fn a_small_part_by_weight_does_not_fail_a_job_an_equal_part_would_finish() {
            // A blank photo first, then nineteen busy ones: by weight the first gets too
            // little for any JPEG, though an equal part is enough.
            let temp = TempDir::new("photo-pdf-parts");
            let white = temp.0.join("white.png");
            RgbImage::from_pixel(8, 8, image::Rgb([255, 255, 255]))
                .save(&white)
                .unwrap();
            let checks = temp.0.join("checks.png");
            RgbImage::from_fn(32, 32, |x, y| {
                image::Rgb([if (x + y) % 2 == 0 { 0 } else { 255 }; 3])
            })
            .save(&checks)
            .unwrap();
            let mut sources = vec![white];
            sources.extend(std::iter::repeat_n(checks, 19));
            let limit = 50_000;
            let left = image_budget(limit, sources.len()).unwrap();
            let mut weights = vec![1.5; 20];
            weights[0] = 0.5;
            let by_weight = page_budget(left, &weights);
            let smallest = page_jpeg(&load_rgb(&sources[0]), 100_000, &never()).unwrap();
            assert!((by_weight as usize) < smallest.jpeg.len(), "{by_weight}");
            let (end, _) = make(&sources, limit, &never());
            let JobEnd::Finished { output, .. } = end else {
                panic!("{end:?}")
            };
            assert!(fs::metadata(&output).unwrap().len() <= limit);
        }

        #[test]
        fn a_photo_replaced_between_the_two_readings_is_weighed_as_it_now_is() {
            let temp = TempDir::new("photo-pdf-replaced");
            let patches = [area(0, 0, 1600, 1200)];
            let (first, second) = (temp.0.join("1.png"), temp.0.join("2.png"));
            document(1600, 1200, &[]).save(&first).unwrap();
            document(1600, 1200, &patches).save(&second).unwrap();
            // The first photo, blank when looked at, is a larger printed one when made
            // into its page.
            let busy = temp.0.join("busy.png");
            document(1760, 1320, &[area(0, 0, 1760, 1320)])
                .save(&busy)
                .unwrap();
            let sources = [first.clone(), second];
            let mut swapped = false;
            let end = run(
                &sources,
                &[],
                120_000,
                &never(),
                &mut |_| Ok(()),
                &mut |update| {
                    let looked = matches!(&update, JobUpdate::Progress(progress)
                        if progress.fraction == Some(LOOKING));
                    if looked && !swapped {
                        fs::copy(&busy, &first).unwrap();
                        swapped = true;
                    }
                },
                &no_heif,
            );
            let JobEnd::Finished { output, .. } = end else {
                panic!("{end:?}")
            };
            assert!(swapped);
            let pdf = fs::read(&output).unwrap();
            assert!(pdf.len() <= 120_000);
            // Two pages alike in detail take alike parts: by its old weight the first
            // would have had a quarter of the bytes.
            let text = String::from_utf8_lossy(&pdf);
            let lengths: Vec<u64> = text
                .match_indices("/Filter /DCTDecode /Length ")
                .map(|(at, found)| {
                    let digits = &text[at + found.len()..];
                    let end = digits.find(' ').unwrap();
                    digits[..end].parse().unwrap()
                })
                .collect();
            assert_eq!(lengths.len(), 2, "{lengths:?}");
            assert!(lengths[0] * 10 > lengths[1] * 7, "{lengths:?}");
        }

        #[test]
        fn pages_weighed_first_do_not_starve_the_pages_after_them() {
            // Twenty busy photos, then twenty blank ones: by weight the busy ones take so
            // much that a blank one has too little for any JPEG, though equal parts fit.
            let temp = TempDir::new("photo-pdf-starved");
            let white = temp.0.join("white.png");
            RgbImage::from_pixel(8, 8, image::Rgb([255, 255, 255]))
                .save(&white)
                .unwrap();
            let checks = temp.0.join("checks.png");
            RgbImage::from_fn(32, 32, |x, y| {
                image::Rgb([if (x + y) % 2 == 0 { 0 } else { 255 }; 3])
            })
            .save(&checks)
            .unwrap();
            let mut sources: Vec<PathBuf> = std::iter::repeat_n(checks, 20).collect();
            sources.extend(std::iter::repeat_n(white, 20));
            let limit = 76_000;
            // What is left for the blank pages after the busy ones are made by weight is
            // less than a blank page takes.
            let images: Vec<DynamicImage> = [&sources[0], &sources[20]].map(|s| load_rgb(s)).into();
            let weights: Vec<f64> = sources
                .iter()
                .enumerate()
                .map(|(at, _)| weight(&detail::find(&images[at / 20])))
                .collect();
            let mut left = image_budget(limit, sources.len()).unwrap();
            for index in 0..20 {
                let budget = page_budget(left, &weights[index..]);
                left -= page_jpeg(&images[0], budget as usize, &never())
                    .unwrap()
                    .jpeg
                    .len() as u64;
            }
            let part = page_budget(left, &weights[20..]);
            assert_eq!(
                page_jpeg(&images[1], part as usize, &never()),
                Err(PageError::TooSmall),
                "{part}"
            );
            let (end, updates) = make(&sources, limit, &never());
            let JobEnd::Finished { output, .. } = end else {
                panic!("{end:?}")
            };
            assert!(fs::metadata(&output).unwrap().len() <= limit);
            // Progress never goes back while the pages are made again.
            let fractions: Vec<f64> = updates
                .iter()
                .filter_map(|update| match update {
                    JobUpdate::Progress(progress) => progress.fraction,
                    _ => None,
                })
                .collect();
            assert!(
                fractions.windows(2).all(|pair| pair[0] <= pair[1]),
                "{fractions:?}"
            );
            assert_eq!(fractions.last(), Some(&1.0));
            // The pages are the photos alone, as plain equal parts make them.
            let pdf = fs::read(&output).unwrap();
            let text = String::from_utf8_lossy(&pdf);
            assert_eq!(text.matches("/Subtype /Image").count(), 40);
        }

        #[test]
        fn a_turned_page_and_its_marked_area_are_written_where_they_are_shown() {
            let temp = TempDir::new("photo-pdf-marks");
            let print = area(136, 104, 264, 114);
            let (plain, printed) = (temp.0.join("plain.png"), temp.0.join("printed.png"));
            document(1600, 1200, &[]).save(&plain).unwrap();
            document(1600, 1200, &[print]).save(&printed).unwrap();
            let sources = [&plain, &printed, &plain, &plain, &plain].map(Clone::clone);
            // The printed photo is turned once clockwise: it is shown 1200 by 1600, and the
            // mark is the top left tenth by a fifth of it as shown.
            let marks = ["", "1:0,0,1000,2000", "", "", "2"];
            let limit = 50_000;
            let (end, _) = make_marked(&sources, &marks, limit, &never());
            let JobEnd::Finished { output, .. } = end else {
                panic!("{end:?}")
            };
            let pdf = fs::read(&output).unwrap();
            assert!(pdf.len() as u64 <= limit, "{}", pdf.len());
            let text = String::from_utf8_lossy(&pdf);
            let boxes: Vec<&str> = text
                .match_indices("/MediaBox [")
                .map(|(at, _)| &text[at..at + 28])
                .collect();
            assert_eq!(boxes.len(), 5);
            assert!(
                boxes[0].starts_with("/MediaBox [0 0 842 631.5]"),
                "{boxes:?}"
            );
            assert!(
                boxes[1].starts_with("/MediaBox [0 0 631.5 842]"),
                "{boxes:?}"
            );
            // Half a turn keeps the page's shape.
            assert!(
                boxes[4].starts_with("/MediaBox [0 0 842 631.5]"),
                "{boxes:?}"
            );
            // The marked page is the only one in layers: its photo, and the mark drawn
            // over the top left of it, a tenth of 631.5 points wide and a fifth of 842 tall.
            assert_eq!(text.matches("/Subtype /Image").count(), 6);
            let draws: Vec<&str> = text
                .lines()
                .filter(|line| line.ends_with(" Do Q"))
                .collect();
            let placed: Vec<f64> = draws[2]
                .split(' ')
                .filter_map(|word| word.parse().ok())
                .collect();
            let expected = [63.15, 0.0, 0.0, 168.4, 0.0, 842.0 - 168.4];
            for (is, should) in placed.iter().zip(expected) {
                assert!((is - should).abs() < 0.01, "{placed:?}");
            }
            if let Some(engine) = test_pdf::engine() {
                let info = crate::pdf_info::page_count(&engine, &output).unwrap();
                assert_eq!((info.pages, info.repaired), (5, false));
            }
            fs::remove_file(&output).unwrap();

            // A mark over the whole of a grainy photo cannot fit at this limit: the job
            // names the photo and keeps nothing; marks not written as marks are refused.
            let noisy = temp.0.join("noisy.png");
            DynamicImage::ImageRgb8(photo(1600, 1200))
                .save(&noisy)
                .unwrap();
            let hard = [&plain, &noisy, &plain, &plain, &plain].map(Clone::clone);
            let whole = ["", "0:0,0,10000,10000", "", "", ""];
            let (end, _) = make_marked(&hard, &whole, limit, &never());
            let JobEnd::Failed { message, cleaned } = end else {
                panic!("{end:?}")
            };
            assert!(
                cleaned && message.starts_with("noisy.png: The areas marked on this photo"),
                "{message}"
            );
            for wrong in [vec!["1"], vec!["", "x", "", "", ""]] {
                let (end, _) = make_marked(&sources, &wrong, limit, &never());
                assert!(
                    matches!(&end, JobEnd::Failed { message, .. } if message.contains("could not be read")),
                    "{end:?}"
                );
            }
            assert_eq!(names(&temp.0), ["noisy.png", "plain.png", "printed.png"]);
        }

        #[test]
        fn an_area_too_thin_to_draw_on_a_long_page_does_not_fail_the_job() {
            // A photo 500 times as long as it is tall: a page 7,000 points by 14, on which
            // an area one ten-thousandth of the page tall is under a hundredth of a point.
            let temp = TempDir::new("photo-pdf-thin");
            let long = temp.0.join("long.png");
            GrayImage::from_pixel(60_000, 120, image::Luma([255]))
                .save(&long)
                .unwrap();
            let (end, _) = make_marked(&[long], &["0:0,0,1000,1"], 1_000_000, &never());
            let JobEnd::Finished { output, .. } = end else {
                panic!("{end:?}")
            };
            let pdf = fs::read(&output).unwrap();
            assert!(String::from_utf8_lossy(&pdf).contains("/Count 1 /Kids"));
            if let Some(engine) = test_pdf::engine() {
                let info = crate::pdf_info::page_count(&engine, &output).unwrap();
                assert_eq!((info.pages, info.repaired), (1, false));
            }
        }

        /// Asks `gate` for a preview numbered one past the latest, as the page does.
        fn ask_next(gate: &PreviewGate) -> u64 {
            let asked = gate.asked.load(Ordering::SeqCst) + 1;
            gate.ask(asked);
            asked
        }

        #[test]
        fn only_the_latest_preview_asked_for_is_made_and_one_at_a_time() {
            // Requests that get here out of order: the higher number is still the latest.
            let gate = PreviewGate::default();
            gate.ask(6);
            gate.ask(5);
            assert!(gate.latest(5, || Ok(())).is_err());
            assert_eq!(gate.latest(6, || Ok(())), Ok(()));
            let gate = PreviewGate::default();
            let (first, second) = (ask_next(&gate), ask_next(&gate));
            assert_ne!(first, second);
            // The older one is dropped without being made.
            let mut made = 0;
            let mut make = || {
                made += 1;
                Ok(())
            };
            assert!(gate.latest(first, &mut make).is_err());
            assert_eq!(gate.latest(second, &mut make), Ok(()));
            assert_eq!(made, 1);
            // While one preview is being made, three more are asked for. The one being made
            // finishes; of those that waited, only the latest is made, and never two at once.
            use std::sync::atomic::AtomicUsize;
            use std::sync::{Arc, mpsc};
            let gate = Arc::new(PreviewGate::default());
            let (running, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
            let work = |gate: &PreviewGate, running: &AtomicUsize, most: &AtomicUsize| {
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
                running.fetch_sub(1, Ordering::SeqCst);
                let _ = gate;
                Ok(())
            };
            let (started, has_started) = mpsc::channel();
            let (go_on, may_go_on) = mpsc::channel::<()>();
            let asked = ask_next(&gate);
            let held = {
                let (gate, running, most) = (gate.clone(), running.clone(), most.clone());
                std::thread::spawn(move || {
                    gate.latest(asked, || {
                        running.fetch_add(1, Ordering::SeqCst);
                        most.fetch_max(1, Ordering::SeqCst);
                        started.send(()).unwrap();
                        may_go_on.recv().unwrap();
                        running.fetch_sub(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .is_ok()
                })
            };
            has_started.recv().unwrap();
            // All three are asked for before any of them can look at the gate.
            let numbers = [ask_next(&gate), ask_next(&gate), ask_next(&gate)];
            let waiting: Vec<_> = numbers
                .into_iter()
                .map(|asked| {
                    let (gate, running, most) = (gate.clone(), running.clone(), most.clone());
                    std::thread::spawn(move || {
                        gate.latest(asked, || work(&gate, &running, &most)).is_ok()
                    })
                })
                .collect();
            go_on.send(()).unwrap();
            assert!(held.join().unwrap());
            let made: Vec<bool> = waiting
                .into_iter()
                .map(|thread| thread.join().unwrap())
                .collect();
            assert_eq!(made, [false, false, true]);
            assert_eq!(most.load(Ordering::SeqCst), 1);
            // A preview that fails, or panics, does not stop the next.
            let asked = ask_next(&gate);
            assert_eq!(
                gate.latest(asked, || Err::<(), _>("no".to_string())),
                Err("no".into())
            );
            let held = gate.clone();
            let asked = ask_next(&gate);
            let _ = std::thread::spawn(move || {
                held.latest(asked, || -> Result<(), String> { panic!("made") })
            })
            .join();
            let asked = ask_next(&gate);
            assert_eq!(gate.latest(asked, || Ok(7)), Ok(7));
        }

        #[test]
        fn a_preview_shows_the_page_as_turned_and_only_reads_the_photo() {
            let temp = TempDir::new("photo-pdf-preview");
            let large = temp.0.join("large.png");
            // A dark top left corner, to see where a turn puts it.
            let mut page = RgbImage::from_pixel(2400, 1800, image::Rgb([240, 240, 240]));
            for (x, y) in (0..600).flat_map(|x| (0..450).map(move |y| (x, y))) {
                page.put_pixel(x, y, image::Rgb([10, 10, 10]));
            }
            page.save(&large).unwrap();
            let before = fs::read(&large).unwrap();
            let dark = |shown: &Preview, x: u32, y: u32| {
                let read = image::load_from_memory(&shown.jpeg).unwrap().to_rgb8();
                assert_eq!((read.width(), read.height()), (shown.width, shown.height));
                read.get_pixel(x, y).0[0] < 80
            };
            let upright = preview(&large, 0, &never(), &no_heif).unwrap();
            assert_eq!((upright.width, upright.height), (1000, 750));
            assert!(dark(&upright, 20, 20) && !dark(&upright, 980, 20));
            // Once clockwise, the top left corner is at the top right.
            let once = preview(&large, 1, &never(), &no_heif).unwrap();
            assert_eq!((once.width, once.height), (750, 1000));
            assert!(dark(&once, 730, 20) && !dark(&once, 20, 20));
            let thrice = preview(&large, 3, &never(), &no_heif).unwrap();
            assert!(dark(&thrice, 20, 980) && !dark(&thrice, 730, 20));
            assert!(preview(&large, 4, &never(), &no_heif).is_err());
            // A small photo is shown at its own size.
            let small = temp.0.join("small.png");
            RgbImage::new(40, 30).save(&small).unwrap();
            let shown = preview(&small, 1, &never(), &no_heif).unwrap();
            assert_eq!((shown.width, shown.height), (30, 40));
            assert!(preview(&temp.0.join("none.png"), 0, &never(), &no_heif).is_err());
            fs::write(temp.0.join("not.jpg"), b"not a photo").unwrap();
            assert!(preview(&temp.0.join("not.jpg"), 0, &never(), &no_heif).is_err());
            assert_eq!(fs::read(&large).unwrap(), before);
            assert_eq!(names(&temp.0), ["large.png", "not.jpg", "small.png"]);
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
            let read = |source: &PathBuf| {
                opaque(
                    image_convert::decode(&fs::read(source).unwrap())
                        .unwrap()
                        .image,
                )
            };
            let details: Vec<Detail> = sources.iter().map(|s| detail::find(&read(s))).collect();
            let weights: Vec<f64> = details.iter().map(weight).collect();
            let mut left = image_budget(limit, sources.len()).unwrap();
            let mut total = 0;
            let save = std::env::var_os("CONVERTIT_PHOTO_OUT");
            for (index, source) in sources.iter().enumerate() {
                let image = read(source);
                let budget = page_budget(left, &weights[index..]);
                let page = layered_page(&image, &details[index], budget, &never()).unwrap();
                left -= page.bytes();
                total += page.bytes();
                let crops: Vec<String> = page
                    .crops
                    .iter()
                    .map(|(area, crop)| {
                        format!(
                            "{}/{}px q{} {}b",
                            crop.width.max(crop.height),
                            area.width.max(area.height),
                            crop.quality,
                            crop.jpeg.len()
                        )
                    })
                    .collect();
                println!(
                    "page {:>2}: share {:.2}, {}x{} of {}x{}, quality {:>2}, {} of {budget} bytes, {} of {} crops: {}",
                    index + 1,
                    details[index].share,
                    page.background.width,
                    page.background.height,
                    image.width(),
                    image.height(),
                    page.background.quality,
                    page.bytes(),
                    page.crops.len(),
                    details[index].areas.len(),
                    crops.join(", ")
                );
                if let Some(folder) = &save {
                    let shown = tests::shown(&image, &page);
                    let path = Path::new(folder).join(format!("page{:02}.png", index + 1));
                    shown.save(path).unwrap();
                }
            }
            println!(
                "{} pages, {total} bytes of images and their text, limit {limit}",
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
