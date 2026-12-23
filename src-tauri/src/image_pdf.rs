//! Writes a PDF whose pages show JPEG images (#258).
//!
//! Each page has a size in points and any number of JPEGs placed on it, drawn in the order
//! given, so a later image covers an earlier one. A JPEG goes into the file as it is, as a
//! `DCTDecode` image: nothing is decoded or encoded again. Its size in pixels and its colour
//! space are read from its frame header.
//!
//! The file is PDF 1.4 with a plain cross-reference table and nothing but pages and images,
//! and the same input always gives the same bytes.

use std::fmt::Write as _;
use std::io::{self, Write};

/// The largest page side a PDF reader has to accept, in points (200 inches).
pub const MAX_SIDE: f64 = 14_400.0;

/// The largest file written, in bytes: a cross-reference entry holds a ten-digit offset.
pub const MAX_FILE: u64 = 9_999_999_999;

/// A JPEG on a page. `x` and `y` are its lower left corner, in points from the page's lower
/// left corner; `width` and `height` are the size it is drawn at.
#[derive(Debug, Clone, Copy)]
pub struct Placed<'a> {
    pub jpeg: &'a [u8],
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// A page, sized in points, and the images on it from back to front.
#[derive(Debug, Clone)]
pub struct Page<'a> {
    pub width: f64,
    pub height: f64,
    pub images: Vec<Placed<'a>>,
}

/// Why no PDF was written. Pages and images are counted from 0.
#[derive(Debug)]
pub enum WriteError {
    NoPages,
    /// The page's sides are not both from 1 to [`MAX_SIDE`] points.
    PageSize {
        page: usize,
    },
    /// The image's position is not a number, or it has no width or height.
    Placement {
        page: usize,
        image: usize,
    },
    /// The image is not a JPEG a PDF can hold: 8 bits a sample, grey or three components,
    /// Huffman coded.
    Image {
        page: usize,
        image: usize,
    },
    /// The file would pass [`MAX_FILE`].
    TooLarge,
    Io(io::Error),
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoPages => f.write_str("There are no pages to write."),
            Self::PageSize { page } => {
                write!(f, "Page {} is too small or too large for a PDF.", page + 1)
            }
            Self::Placement { page, image } => write!(
                f,
                "Image {} on page {} has no place on the page.",
                image + 1,
                page + 1
            ),
            Self::Image { page, image } => write!(
                f,
                "Image {} on page {} is not a JPEG a PDF can hold.",
                image + 1,
                page + 1
            ),
            Self::TooLarge => f.write_str("The PDF would be too large to write."),
            Self::Io(error) => write!(f, "The PDF could not be written. {error}"),
        }
    }
}

impl From<io::Error> for WriteError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// What a JPEG's frame header says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Frame {
    width: u16,
    height: u16,
    grey: bool,
}

/// Reads the frame header of a baseline, extended or progressive Huffman JPEG. `None` for
/// anything else: not a JPEG, 12-bit, lossless, arithmetic coded, or with two, four or more
/// components (a four-component JPEG may be CMYK either way up, which this does not sort out).
///
/// The file has to be whole in outline: one frame header of the right length, then a scan,
/// and the end marker as its last two bytes. The scan's own data is not decoded, so this
/// catches a cut-off file, not damaged picture data. Hand in JPEGs that are known to decode.
fn frame(jpeg: &[u8]) -> Option<Frame> {
    if jpeg.get(..2)? != [0xff, 0xd8] || !jpeg.ends_with(&[0xff, 0xd9]) {
        return None;
    }
    let mut at = 2;
    let mut found = None;
    loop {
        if *jpeg.get(at)? != 0xff {
            return None;
        }
        let marker = *jpeg.get(at + 1)?;
        match marker {
            // A fill byte before the marker.
            0xff => at += 1,
            // Markers with no segment.
            0x01 | 0xd0..=0xd7 => at += 2,
            // A second start, the end, or a stuffed byte, before any scan.
            0xd8 | 0xd9 | 0x00 => return None,
            _ => {
                let length =
                    usize::from(u16::from_be_bytes([*jpeg.get(at + 2)?, *jpeg.get(at + 3)?]));
                // The end marker comes after every segment.
                let end = (at + 2).checked_add(length)?;
                let segment = jpeg.get(at + 4..end).filter(|_| end <= jpeg.len() - 2)?;
                match marker {
                    0xc0..=0xc2 => {
                        let [8, h1, h0, w1, w0, components, rest @ ..] = segment else {
                            return None;
                        };
                        let (width, height) = (
                            u16::from_be_bytes([*w1, *w0]),
                            u16::from_be_bytes([*h1, *h0]),
                        );
                        let grey = match components {
                            1 => true,
                            3 => false,
                            _ => return None,
                        };
                        // Each component: an identifier no other has, sampling factors from
                        // 1 to 4 across and down, and one of four quantization tables.
                        let (parts, _) = rest.as_chunks::<3>();
                        let whole = rest.len() == 3 * usize::from(*components)
                            && parts.iter().enumerate().all(|(index, part)| {
                                let (across, down) = (part[1] >> 4, part[1] & 15);
                                (1..=4).contains(&across)
                                    && (1..=4).contains(&down)
                                    && part[2] <= 3
                                    && parts[..index].iter().all(|other| other[0] != part[0])
                            });
                        if found.is_some() || !whole || width == 0 || height == 0 {
                            return None;
                        }
                        found = Some(Frame {
                            width,
                            height,
                            grey,
                        });
                    }
                    // Any other frame header: lossless, differential or arithmetic coded.
                    0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => return None,
                    // The first scan: the frame header has to come before it.
                    0xda => return found,
                    _ => {}
                }
                at = end;
            }
        }
    }
}

/// A number as a PDF writes it: at most two decimals (1/7200 inch), no exponent.
fn number(value: f64) -> String {
    let text = format!("{value:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" {
        "0".into()
    } else {
        text.into()
    }
}

/// At least as many bytes as `pages` take as a file: every image, and more than the header,
/// the table and each object's own text can come to.
fn size_bound(pages: &[Page<'_>]) -> u64 {
    // As `overhead`, a page and an image at a time.
    pages.iter().fold(1024, |total: u64, page| {
        page.images
            .iter()
            .fold(total.saturating_add(512), |total, placed| {
                total
                    .saturating_add(512)
                    .saturating_add(placed.jpeg.len() as u64)
            })
    })
}

/// At least as many bytes as a file of `pages` pages showing `images` images in all takes
/// beyond the images themselves.
pub fn overhead(pages: usize, images: usize) -> u64 {
    (pages as u64)
        .saturating_add(images as u64)
        .saturating_mul(512)
        .saturating_add(1024)
}

fn check(pages: &[Page<'_>], max_file: u64) -> Result<Vec<Vec<Frame>>, WriteError> {
    if pages.is_empty() {
        return Err(WriteError::NoPages);
    }
    if size_bound(pages) > max_file {
        return Err(WriteError::TooLarge);
    }
    let side = |value: f64| (1.0..=MAX_SIDE).contains(&value);
    pages
        .iter()
        .enumerate()
        .map(|(page, content)| {
            if !side(content.width) || !side(content.height) {
                return Err(WriteError::PageSize { page });
            }
            content
                .images
                .iter()
                .enumerate()
                .map(|(image, placed)| {
                    // What `number` writes for a size has to be above zero too.
                    let size = |value: f64| value.is_finite() && value >= 0.01;
                    let place = |value: f64| value.is_finite() && value.abs() <= 10.0 * MAX_SIDE;
                    if !size(placed.width)
                        || !size(placed.height)
                        || !place(placed.x)
                        || !place(placed.y)
                        || !place(placed.width)
                        || !place(placed.height)
                    {
                        return Err(WriteError::Placement { page, image });
                    }
                    frame(placed.jpeg).ok_or(WriteError::Image { page, image })
                })
                .collect()
        })
        .collect()
}

/// Counts what is written, and notes where each object starts.
struct Objects<W: Write> {
    out: W,
    written: u64,
    starts: Vec<u64>,
}

impl<W: Write> Objects<W> {
    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.written += bytes.len() as u64;
        Ok(())
    }

    /// Writes the next object: `body`, then `stream` if it has one.
    fn object(&mut self, body: &str, stream: Option<&[u8]>) -> io::Result<()> {
        self.starts.push(self.written);
        self.put(format!("{} 0 obj\n{body}\n", self.starts.len()).as_bytes())?;
        if let Some(stream) = stream {
            self.put(b"stream\n")?;
            self.put(stream)?;
            self.put(b"\nendstream\n")?;
        }
        self.put(b"endobj\n")
    }
}

/// Writes `pages` to `out` as a PDF, and returns the file's size in bytes.
///
/// Objects are numbered as they are written: the catalog, the page list, then for each page
/// the page itself, what it draws, and its images.
pub fn write<W: Write>(pages: &[Page<'_>], out: W) -> Result<u64, WriteError> {
    write_within(pages, out, MAX_FILE)
}

fn write_within<W: Write>(pages: &[Page<'_>], out: W, max_file: u64) -> Result<u64, WriteError> {
    let frames = check(pages, max_file)?;
    // The first page is object 3; each page takes two objects and one more an image.
    let mut next = 3;
    let page_ids: Vec<usize> = pages
        .iter()
        .map(|page| {
            let id = next;
            next += 2 + page.images.len();
            id
        })
        .collect();

    let mut file = Objects {
        out,
        written: 0,
        starts: Vec::new(),
    };
    // The second line marks the file as binary for tools that guess.
    file.put(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")?;
    file.object("<< /Type /Catalog /Pages 2 0 R >>", None)?;
    let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
    let list = format!(
        "<< /Type /Pages /Count {} /Kids [{}] >>",
        pages.len(),
        kids.join(" ")
    );
    file.object(&list, None)?;

    for ((page, frames), id) in pages.iter().zip(&frames).zip(&page_ids) {
        let (mut names, mut draws) = (String::new(), String::new());
        for (index, placed) in page.images.iter().enumerate() {
            let _ = write!(names, " /I{index} {} 0 R", id + 2 + index);
            let [w, h, x, y] = [placed.width, placed.height, placed.x, placed.y].map(number);
            let _ = writeln!(draws, "q {w} 0 0 {h} {x} {y} cm /I{index} Do Q");
        }
        let body = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources << /XObject <<{names} >> >> /Contents {} 0 R >>",
            number(page.width),
            number(page.height),
            id + 1
        );
        file.object(&body, None)?;
        file.object(
            &format!("<< /Length {} >>", draws.len()),
            Some(draws.as_bytes()),
        )?;
        for (placed, frame) in page.images.iter().zip(frames) {
            let space = if frame.grey {
                "/DeviceGray"
            } else {
                "/DeviceRGB"
            };
            let body = format!(
                "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace {space} /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>",
                frame.width,
                frame.height,
                placed.jpeg.len()
            );
            file.object(&body, Some(placed.jpeg))?;
        }
    }

    let table = file.written;
    let mut end = format!("xref\n0 {}\n0000000000 65535 f \n", file.starts.len() + 1);
    for start in &file.starts {
        let _ = writeln!(end, "{start:010} 00000 n ");
    }
    let _ = write!(
        end,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n",
        file.starts.len() + 1
    );
    file.put(end.as_bytes())?;
    file.out.flush()?;
    Ok(file.written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jpeg_fit::{self, tests::photo};
    use image::{DynamicImage, GrayImage};

    fn colour(width: u32, height: u32) -> Vec<u8> {
        jpeg_fit::encode(&DynamicImage::ImageRgb8(photo(width, height)), 60).unwrap()
    }

    fn grey(width: u32, height: u32) -> Vec<u8> {
        let image = GrayImage::from_fn(width, height, |x, y| image::Luma([(x * 3 + y) as u8]));
        jpeg_fit::encode(&DynamicImage::ImageLuma8(image), 60).unwrap()
    }

    fn placed(jpeg: &[u8], x: f64, y: f64, width: f64, height: f64) -> Placed<'_> {
        Placed {
            jpeg,
            x,
            y,
            width,
            height,
        }
    }

    fn page<'a>(width: f64, height: f64, images: Vec<Placed<'a>>) -> Page<'a> {
        Page {
            width,
            height,
            images,
        }
    }

    fn written(pages: &[Page<'_>]) -> Vec<u8> {
        let mut out = Vec::new();
        let size = write(pages, &mut out).unwrap();
        assert_eq!(size, out.len() as u64);
        out
    }

    fn find(bytes: &[u8], part: &[u8]) -> Option<usize> {
        bytes.windows(part.len()).position(|window| window == part)
    }

    #[test]
    fn frame_headers_are_read_and_other_files_are_refused() {
        let jpeg = colour(40, 30);
        let frame_of = frame(&jpeg).unwrap();
        assert_eq!(
            (frame_of.width, frame_of.height, frame_of.grey),
            (40, 30, false)
        );
        assert!(frame(&grey(7, 9)).unwrap().grey);

        assert_eq!(frame(b""), None);
        assert_eq!(frame(b"\x89PNG\r\n\x1a\n"), None);
        assert_eq!(frame(&jpeg[..20]), None);
        let at = find(&jpeg, &[0xff, 0xc0]).unwrap();
        let changed = |offset: usize, value: u8| {
            let mut copy = jpeg.clone();
            copy[at + offset] = value;
            copy
        };
        // 12 bits a sample, four components, no height, and lossless and arithmetic frames.
        assert_eq!(frame(&changed(4, 12)), None);
        assert_eq!(frame(&changed(9, 4)), None);
        let mut flat = changed(5, 0);
        flat[at + 6] = 0;
        assert_eq!(frame(&flat), None);
        for marker in [0xc3, 0xc9, 0xcf] {
            assert_eq!(frame(&changed(1, marker)), None, "{marker:x}");
        }
        assert!(frame(&changed(1, 0xc2)).is_some());
        // A segment that runs past the end of the file.
        assert_eq!(frame(&[0xff, 0xd8, 0xff, 0xe0, 0xff, 0xff, 0]), None);
        // Cut off after the frame header, without its end marker, with a frame header that
        // stops before its components, and with a second frame header.
        let length = usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
        let header_end = at + 2 + length;
        assert_eq!(frame(&jpeg[..header_end]), None);
        assert_eq!(frame(&[&jpeg[..header_end], &[0xff, 0xd9]].concat()), None);
        assert_eq!(frame(&jpeg[..jpeg.len() - 2]), None);
        let short = [0xff, 0xd8, 0xff, 0xc0, 0, 8, 8, 0, 1, 0, 1, 3];
        assert_eq!(frame(&short), None);
        assert_eq!(
            frame(&[&short[..], &[0xff, 0xda, 0, 2, 0xff, 0xd9]].concat()),
            None
        );
        // Components with no sampling factor, one over four, a table that cannot be, and
        // two with the same identifier.
        for (offset, value) in [(11, 0x01), (11, 0x10), (11, 0x51), (12, 4)] {
            assert_eq!(frame(&changed(offset, value)), None, "{offset} {value:x}");
        }
        assert_eq!(frame(&changed(13, jpeg[at + 10])), None);
        let twice = [&jpeg[..header_end], &jpeg[at..]].concat();
        assert_eq!(frame(&twice), None);
        // A scan with no frame header before it.
        assert_eq!(frame(&[&jpeg[..at], &jpeg[header_end..]].concat()), None);
        // Fill bytes before a marker are allowed.
        let mut filled = jpeg[..2].to_vec();
        filled.extend([0xff, 0xff]);
        filled.extend(&jpeg[2..]);
        assert_eq!(frame(&filled), Some(frame_of));
    }

    #[test]
    fn numbers_are_written_plainly() {
        for (value, text) in [
            (0.0, "0"),
            (-0.001, "0"),
            (595.0, "595"),
            (595.276, "595.28"),
            (0.5, "0.5"),
            (-12.345, "-12.35"),
            (14_400.0, "14400"),
            (100.0, "100"),
        ] {
            assert_eq!(number(value), text);
        }
    }

    #[test]
    fn every_object_is_where_the_table_says_and_images_are_kept_as_they_are() {
        let (back, stamp, mark) = (colour(80, 60), colour(24, 24), grey(16, 8));
        let pages = [
            page(400.0, 300.0, vec![placed(&back, 0.0, 0.0, 400.0, 300.0)]),
            page(
                300.5,
                420.25,
                vec![
                    placed(&back, 0.0, 0.0, 300.5, 420.25),
                    placed(&stamp, 30.0, 200.5, 60.0, 60.0),
                    placed(&mark, 250.0, 10.0, 32.0, 16.0),
                ],
            ),
            page(100.0, 100.0, vec![]),
        ];
        let pdf = written(&pages);
        assert_eq!(pdf, written(&pages));
        assert!(pdf.starts_with(b"%PDF-1.4\n"));
        assert!(pdf.ends_with(b"\n%%EOF\n"));

        // 2 + (2 + 1) + (2 + 3) + (2 + 0) objects.
        let text = String::from_utf8_lossy(&pdf);
        let table = find(&pdf, b"xref\n0 13\n").unwrap();
        assert!(text.ends_with(&format!("startxref\n{table}\n%%EOF\n")));
        assert!(text.contains("trailer\n<< /Size 13 /Root 1 0 R >>"));
        let entries = &pdf[table + b"xref\n0 13\n".len()..];
        assert_eq!(&entries[..20], b"0000000000 65535 f \n");
        for id in 1..13 {
            let entry = std::str::from_utf8(&entries[id * 20..id * 20 + 20]).unwrap();
            assert_eq!(&entry[10..], " 00000 n \n");
            let start: usize = entry[..10].parse().unwrap();
            assert!(
                pdf[start..].starts_with(format!("{id} 0 obj\n").as_bytes()),
                "{id}"
            );
        }

        assert!(text.contains("/Count 3 /Kids [3 0 R 6 0 R 11 0 R]"));
        assert!(text.contains("/MediaBox [0 0 300.5 420.25] /Resources << /XObject << /I0 8 0 R /I1 9 0 R /I2 10 0 R >> >> /Contents 7 0 R"));
        assert!(text.contains("q 60 0 0 60 30 200.5 cm /I1 Do Q\n"));
        assert!(
            text.contains(
                "/MediaBox [0 0 100 100] /Resources << /XObject << >> >> /Contents 12 0 R"
            )
        );
        assert!(text.contains("12 0 obj\n<< /Length 0 >>\nstream\n\nendstream\nendobj\n"));
        for (jpeg, header) in [
            (&back, "/Width 80 /Height 60 /ColorSpace /DeviceRGB"),
            (&stamp, "/Width 24 /Height 24 /ColorSpace /DeviceRGB"),
            (&mark, "/Width 16 /Height 8 /ColorSpace /DeviceGray"),
        ] {
            let stream = format!(
                "{header} /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
                jpeg.len()
            );
            let at = find(&pdf, stream.as_bytes()).unwrap() + stream.len();
            assert_eq!(&pdf[at..at + jpeg.len()], &jpeg[..]);
            assert!(pdf[at + jpeg.len()..].starts_with(b"\nendstream\nendobj\n"));
        }
    }

    #[test]
    fn what_cannot_be_written_is_refused_before_anything_is_written() {
        let jpeg = colour(8, 8);
        let refused = |pages: &[Page<'_>]| {
            let mut out = Vec::new();
            let error = write(pages, &mut out).unwrap_err();
            assert!(out.is_empty());
            error.to_string()
        };
        assert_eq!(refused(&[]), "There are no pages to write.");
        let good = page(100.0, 100.0, vec![placed(&jpeg, 0.0, 0.0, 100.0, 100.0)]);
        for (width, height) in [
            (0.5, 100.0),
            (100.0, 14_400.5),
            (f64::NAN, 100.0),
            (100.0, f64::INFINITY),
            (-100.0, 100.0),
        ] {
            let pages = [good.clone(), page(width, height, vec![])];
            assert_eq!(
                refused(&pages),
                "Page 2 is too small or too large for a PDF.",
                "{width} {height}"
            );
        }
        for (x, y, width, height) in [
            (0.0, 0.0, 0.0, 10.0),
            (0.0, 0.0, 10.0, 0.004),
            (0.0, 0.0, -10.0, 10.0),
            (f64::NAN, 0.0, 10.0, 10.0),
            (0.0, f64::NEG_INFINITY, 10.0, 10.0),
            (0.0, 0.0, 10.0, f64::INFINITY),
            (1e9, 0.0, 10.0, 10.0),
        ] {
            let images = vec![good.images[0], placed(&jpeg, x, y, width, height)];
            let pages = [page(100.0, 100.0, images)];
            assert_eq!(
                refused(&pages),
                "Image 2 on page 1 has no place on the page.",
                "{x} {y} {width} {height}"
            );
        }
        let pages = [
            good.clone(),
            page(100.0, 100.0, vec![placed(b"GIF89a", 0.0, 0.0, 10.0, 10.0)]),
        ];
        assert_eq!(
            refused(&pages),
            "Image 1 on page 2 is not a JPEG a PDF can hold."
        );
        // An image may hang over the page's edge: a reader clips it.
        let over = [page(
            100.0,
            100.0,
            vec![placed(&jpeg, -20.0, 90.0, 50.0, 50.0)],
        )];
        assert!(String::from_utf8_lossy(&written(&over)).contains("q 50 0 0 50 -20 90 cm"));
    }

    #[test]
    fn a_file_too_large_for_its_table_is_refused_before_anything_is_written() {
        let jpeg = colour(80, 60);
        let image = placed(&jpeg, 0.0, 0.0, 100.0, 100.0);
        let pages = [
            page(100.0, 100.0, vec![image; 40]),
            page(100.0, 100.0, vec![]),
            page(100.0, 100.0, vec![image]),
        ];
        let size = written(&pages).len() as u64;
        let bound = size_bound(&pages);
        assert!(size <= bound && bound < size + 30_000, "{size} {bound}");
        let mut out = Vec::new();
        assert_eq!(write_within(&pages, &mut out, bound).unwrap(), size);
        let mut out = Vec::new();
        let error = write_within(&pages, &mut out, bound - 1).unwrap_err();
        assert!(matches!(error, WriteError::TooLarge), "{error:?}");
        assert_eq!(error.to_string(), "The PDF would be too large to write.");
        assert!(out.is_empty());
        // The largest offset a table entry can hold still has ten digits.
        assert_eq!(format!("{MAX_FILE:010}").len(), 10);
        let images = 41 * jpeg.len() as u64;
        assert_eq!(bound, overhead(3, 41) + images);
        let huge = [page(100.0, 100.0, vec![image; 3])];
        assert!(size_bound(&huge) < MAX_FILE);
    }

    #[test]
    fn a_failed_write_is_reported() {
        struct Full(usize);
        impl Write for Full {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if self.0 < bytes.len() {
                    return Err(io::ErrorKind::StorageFull.into());
                }
                self.0 -= bytes.len();
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let jpeg = colour(8, 8);
        let pages = [page(
            100.0,
            100.0,
            vec![placed(&jpeg, 0.0, 0.0, 100.0, 100.0)],
        )];
        let error = write(&pages, Full(200)).unwrap_err();
        assert!(
            matches!(error, WriteError::Io(error) if error.kind() == io::ErrorKind::StorageFull)
        );
    }

    #[cfg(windows)]
    #[test]
    fn real_engine_reads_the_file_without_warnings() {
        use crate::engine_process::{self, Limits};
        use crate::pdf_info::{self, test_pdf};
        use std::ffi::OsString;
        use std::time::Duration;

        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = test_pdf::TempDir::new("image-pdf");
        let path = temp.0.join("photos.pdf");
        let (back, mark) = (colour(80, 60), grey(16, 8));
        let pages = [
            page(400.0, 300.0, vec![placed(&back, 0.0, 0.0, 400.0, 300.0)]),
            page(
                300.5,
                420.25,
                vec![
                    placed(&back, 0.0, 0.0, 300.5, 420.25),
                    placed(&mark, 250.0, 10.0, 32.0, 16.0),
                ],
            ),
            page(100.0, 100.0, vec![]),
        ];
        std::fs::write(&path, written(&pages)).unwrap();

        let info = pdf_info::page_count(&engine, &path).unwrap();
        assert_eq!((info.pages, info.repaired), (3, false));
        assert_eq!(
            test_pdf::pages_of(&engine, &path),
            [(400.0, 0), (300.5, 0), (100.0, 0)]
        );
        // `--check` reads every stream; it ends with 0 only when it found nothing to say.
        let args: Vec<OsString> = vec![
            "--check".into(),
            pdf_info::engine_path(&path).unwrap().into(),
        ];
        let limits = Limits {
            timeout: Duration::from_secs(30),
            max_stdout: 1024 * 1024,
            max_stderr: 1024 * 1024,
        };
        let output = engine_process::run_engine(&engine.qpdf(), &args, &limits).unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
    }
}
