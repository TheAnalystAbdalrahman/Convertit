//! Turns what the HEIC and AVIF helper returns into an image Convertit can encode (#130).
//!
//! `convertit-heif.exe` (engines/heif/convertit_heif.c) decodes a file's primary image into an
//! output file, pixels first and then the image's ICC profile, and describes them in one line
//! of JSON. Nothing it returns is trusted: the JSON must be small and exact, the image within
//! [`MAX_PIXELS`], and the output exactly as long as the JSON says. See
//! docs/architecture/heif-avif-decoding.md, section 4.
//!
//! - Samples above 8 bits are scaled to 16 bits, and premultiplied colour is divided out.
//! - An ICC profile passes through. Without one, the nclx colour description is turned into an
//!   equivalent profile, unless it is sRGB or BT.709, which need none.
//! - HDR is refused: a PQ or HLG transfer, in nclx or in the profile's `cicp` tag.
//! - What was left out (other images, a gain map, animation) becomes a note. Depth maps are
//!   left out without one, as the decision record says.
//!
//! [`decode_file`] runs the helper through `engine_process`, with a time limit and the job's
//! cancel flag, into a new folder under the system's temporary folder that is removed again
//! afterwards.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use image::{DynamicImage, ImageBuffer};
use serde::Deserialize;

use crate::engine_process::{Limits, RunError, Watch, run_engine_watched};
use crate::image_convert::{Decoded, ImageError, MAX_PIXELS, ProfileSpace, profile_space};

/// The longest JSON line accepted from the helper.
pub const MAX_REPORT: usize = 4096;
/// The largest ICC profile accepted, as the helper allows.
const MAX_ICC: u64 = 4 * 1024 * 1024;

/// nclx transfer characteristics that mean HDR (ITU-T H.273): PQ and HLG.
const PQ: u8 = 16;
const HLG: u8 = 18;

/// The helper's description of what it wrote.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub width: u32,
    pub height: u32,
    pub bits: u8,
    pub alpha: bool,
    pub premultiplied: bool,
    pub icc_bytes: u64,
    pub nclx: Option<Nclx>,
    pub images: u32,
    pub gain_map: bool,
    pub depth: bool,
    pub sequence: bool,
    pub from_sequence: bool,
}

/// An nclx colour description (ITU-T H.273 code points).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nclx {
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Refusal {
    error: String,
    #[allow(dead_code)]
    detail: String,
}

impl Report {
    fn channels(&self) -> u64 {
        if self.alpha { 4 } else { 3 }
    }

    fn sample_bytes(&self) -> u64 {
        if self.bits > 8 { 2 } else { 1 }
    }

    /// The length of the pixels, once the size is known to be within [`MAX_PIXELS`].
    fn pixel_bytes(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height) * self.channels() * self.sample_bytes()
    }
}

/// Reads the helper's standard output: one JSON line describing the image, or its refusal.
pub fn parse_report(stdout: &[u8]) -> Result<Report, ImageError> {
    let line = stdout
        .strip_suffix(b"\n")
        .filter(|line| line.len() < MAX_REPORT && !line.contains(&b'\n'))
        .ok_or(ImageError::Unreadable)?;
    if let Ok(refusal) = serde_json::from_slice::<Refusal>(line) {
        return Err(match refusal.error.as_str() {
            "too_large" => ImageError::TooManyPixels,
            "too_big_file" => ImageError::FileTooLarge,
            "unsupported" => ImageError::UnsupportedFeature,
            _ => ImageError::Unreadable,
        });
    }
    let report: Report = serde_json::from_slice(line).map_err(|_| ImageError::Unreadable)?;
    let pixels = u64::from(report.width) * u64::from(report.height);
    if pixels == 0 || !(8..=16).contains(&report.bits) || report.icc_bytes > MAX_ICC {
        return Err(ImageError::Unreadable);
    }
    if pixels > MAX_PIXELS {
        return Err(ImageError::TooLarge {
            width: report.width,
            height: report.height,
        });
    }
    Ok(report)
}

/// The length the helper's output file must have for `report`.
pub fn expected_length(report: &Report) -> u64 {
    report.pixel_bytes() + report.icc_bytes
}

/// Builds the image from the helper's output file, `raw`, as `report` describes it.
pub fn build(report: &Report, raw: &[u8]) -> Result<Decoded, ImageError> {
    if raw.len() as u64 != expected_length(report) {
        return Err(ImageError::Unreadable);
    }
    let (pixels, icc) = raw.split_at(report.pixel_bytes() as usize);
    let icc = (!icc.is_empty()).then(|| icc.to_vec());
    if let Some(profile) = &icc {
        if profile_space(profile) != Some(ProfileSpace::Rgb) {
            return Err(ImageError::Unreadable);
        }
        if cicp_transfer(profile).is_some_and(is_hdr) {
            return Err(ImageError::Hdr);
        }
    }
    if report.nclx.is_some_and(|nclx| is_hdr(nclx.transfer)) {
        return Err(ImageError::Hdr);
    }
    let icc = match icc {
        Some(icc) => Some(icc),
        None => match report.nclx {
            Some(nclx) => icc_from_nclx(nclx)?,
            None => None,
        },
    };
    Ok(Decoded {
        image: image_from(report, pixels)?,
        icc,
    })
}

/// What the converted image leaves out of the file, for the job's note.
pub fn note(report: &Report) -> Option<String> {
    let mut parts = Vec::new();
    // True whether the helper decoded the file's still image or, with none, the first frame.
    if report.from_sequence || report.sequence {
        parts.push("This file is animated: only one frame of it was converted.".to_string());
    }
    if report.images > 1 {
        parts.push(format!(
            "This file holds {} images: only its main image was converted.",
            report.images
        ));
    }
    if report.gain_map {
        parts.push(
            "Its HDR gain map was left out, so the result is the standard-range image.".into(),
        );
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// How long the helper may take. Decoding 100 megapixels takes seconds; this only stops a
/// helper that hangs.
const LIMITS: Limits = Limits {
    timeout: Duration::from_secs(5 * 60),
    max_stdout: MAX_REPORT,
    max_stderr: 64 * 1024,
};

/// Decodes `source` with the helper at `helper`: the image and the note for what it left
/// out, or the message to fail the job with. Setting `cancel` stops the helper.
pub fn decode_file(
    helper: &Path,
    source: &Path,
    cancel: &AtomicBool,
) -> Result<(Decoded, Option<String>), String> {
    let scratch = Scratch::new()
        .map_err(|_| "A temporary folder for reading the image could not be created.")?;
    let output = scratch.0.join("image.raw");
    let args: Vec<OsString> = vec![
        "--max-pixels".into(),
        MAX_PIXELS.to_string().into(),
        source.into(),
        output.clone().into(),
    ];
    let run =
        run_engine_watched(helper, &args, &LIMITS, &mut Cancel(cancel)).map_err(
            |error| match error {
                RunError::TimedOut => {
                    "Reading the image took too long and was stopped.".to_string()
                }
                RunError::Cancelled => "The conversion was cancelled.".to_string(),
                RunError::Spawn(io::ErrorKind::NotFound) => {
                    "The HEIC and AVIF reader is missing. Reinstall Convertit.".to_string()
                }
                _ => "The HEIC and AVIF reader could not run.".to_string(),
            },
        )?;
    // A refusal arrives with a nonzero exit; a report with one is not trusted.
    let report = parse_report(&run.stdout).map_err(|error| error.to_string())?;
    if !run.status.success() {
        return Err(ImageError::Unreadable.to_string());
    }
    let raw = read_exact_length(&output, expected_length(&report))
        .ok_or_else(|| ImageError::Unreadable.to_string())?;
    let decoded = build(&report, &raw).map_err(|error| error.to_string())?;
    Ok((decoded, note(&report)))
}

/// The file at `path` when it is exactly `length` bytes long, checked before it is read.
fn read_exact_length(path: &Path, length: u64) -> Option<Vec<u8>> {
    let file = fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() != length {
        return None;
    }
    let mut raw = Vec::with_capacity(usize::try_from(length).ok()?);
    file.take(length + 1).read_to_end(&mut raw).ok()?;
    (raw.len() as u64 == length).then_some(raw)
}

/// Stops the helper when the job is cancelled.
struct Cancel<'a>(&'a AtomicBool);

impl Watch for Cancel<'_> {
    fn cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// A new folder for the helper's output, created for one run and removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("convertit-heif-{}-{n}", std::process::id()));
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn is_hdr(transfer: u8) -> bool {
    transfer == PQ || transfer == HLG
}

fn image_from(report: &Report, pixels: &[u8]) -> Result<DynamicImage, ImageError> {
    let (width, height) = (report.width, report.height);
    let bad = || ImageError::Unreadable;
    if report.bits == 8 {
        let mut samples = pixels.to_vec();
        if report.alpha && report.premultiplied {
            unpremultiply(&mut samples, u8::MAX.into());
        }
        return Ok(if report.alpha {
            DynamicImage::ImageRgba8(ImageBuffer::from_raw(width, height, samples).ok_or_else(bad)?)
        } else {
            DynamicImage::ImageRgb8(ImageBuffer::from_raw(width, height, samples).ok_or_else(bad)?)
        });
    }
    // Each sample holds `bits` bits in a little-endian word; scaled to the full 16 bits.
    let top = (1u32 << report.bits) - 1;
    let mut samples = Vec::with_capacity(pixels.len() / 2);
    for word in pixels.as_chunks::<2>().0 {
        let value = u32::from(u16::from_le_bytes(*word));
        if value > top {
            return Err(ImageError::Unreadable);
        }
        samples.push(((value * 65_535 + top / 2) / top) as u16);
    }
    if report.alpha && report.premultiplied {
        unpremultiply(&mut samples, u16::MAX.into());
    }
    Ok(if report.alpha {
        DynamicImage::ImageRgba16(ImageBuffer::from_raw(width, height, samples).ok_or_else(bad)?)
    } else {
        DynamicImage::ImageRgb16(ImageBuffer::from_raw(width, height, samples).ok_or_else(bad)?)
    })
}

/// Divides premultiplied RGBA samples by their alpha; `max` is the largest sample value.
fn unpremultiply<T: Copy + Into<u32> + TryFrom<u32>>(samples: &mut [T], max: u32) {
    for pixel in samples.as_chunks_mut::<4>().0 {
        let alpha: u32 = pixel[3].into();
        for sample in &mut pixel[..3] {
            let value: u32 = (*sample).into();
            // Fully transparent pixels have no colour left to recover.
            let plain = (value * max + alpha / 2)
                .checked_div(alpha)
                .map_or(0, |plain| plain.min(max));
            if let Ok(plain) = T::try_from(plain) {
                *sample = plain;
            }
        }
    }
}

/// The transfer characteristics in a profile's `cicp` tag, if it has one.
fn cicp_transfer(profile: &[u8]) -> Option<u8> {
    let word = |at: usize| -> Option<usize> {
        let bytes = profile.get(at..at + 4)?;
        Some(u32::from_be_bytes(bytes.try_into().ok()?) as usize)
    };
    let count = word(128)?;
    (0..count.min(1024)).find_map(|index| {
        let entry = 132 + index * 12;
        if profile.get(entry..entry + 4)? != b"cicp" {
            return None;
        }
        let (offset, size) = (word(entry + 4)?, word(entry + 8)?);
        let tag = profile.get(offset..offset.checked_add(size)?)?;
        (tag.len() >= 12 && &tag[..4] == b"cicp").then(|| tag[9])
    })
}

/// Chromaticities (x, y) of red, green, blue and white for nclx colour primaries.
fn primaries(code: u8) -> Option<[(f64, f64); 4]> {
    const D65: (f64, f64) = (0.3127, 0.3290);
    Some(match code {
        // BT.709 and sRGB; 2 is "unspecified", read as sRGB.
        1 | 2 => [(0.640, 0.330), (0.300, 0.600), (0.150, 0.060), D65],
        // BT.601 625-line.
        5 => [(0.640, 0.330), (0.290, 0.600), (0.150, 0.060), D65],
        // BT.601 525-line and SMPTE 240M.
        6 | 7 => [(0.630, 0.340), (0.310, 0.595), (0.155, 0.070), D65],
        // BT.2020 and BT.2100.
        9 => [(0.708, 0.292), (0.170, 0.797), (0.131, 0.046), D65],
        // Display P3 (SMPTE EG 432-1).
        12 => [(0.680, 0.320), (0.265, 0.690), (0.150, 0.060), D65],
        _ => return None,
    })
}

/// The parameters of an ICC parametric curve of type 3 for an SDR nclx transfer:
/// gamma, a, b, c, d, with Y = (aX + b)^gamma above d and Y = cX below it.
fn transfer(code: u8) -> Option<[f64; 5]> {
    Some(match code {
        // sRGB; 2 is "unspecified", read as sRGB.
        13 | 2 => [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045],
        // BT.709, BT.601 and BT.2020: the camera curve, inverted.
        1 | 6 | 14 => [1.0 / 0.45, 1.0 / 1.099, 0.099 / 1.099, 1.0 / 4.5, 0.081],
        // BT.2020 12-bit: the same curve with H.273's more precise constants.
        15 => [
            1.0 / 0.45,
            1.0 / 1.0993,
            0.0993 / 1.0993,
            1.0 / 4.5,
            4.5 * 0.018_053_968_253_968_254,
        ],
        4 => [2.2, 1.0, 0.0, 0.0, 0.0],
        5 => [2.8, 1.0, 0.0, 0.0, 0.0],
        8 => [1.0, 1.0, 0.0, 0.0, 0.0],
        _ => return None,
    })
}

/// An ICC profile equivalent to `nclx`, or `None` when the colours are sRGB or BT.709, which
/// need none. Colours Convertit cannot describe are refused rather than shifted.
pub fn icc_from_nclx(nclx: Nclx) -> Result<Option<Vec<u8>>, ImageError> {
    if is_hdr(nclx.transfer) {
        return Err(ImageError::Hdr);
    }
    let chromaticities = primaries(nclx.primaries).ok_or(ImageError::UnsupportedFeature)?;
    let curve = transfer(nclx.transfer).ok_or(ImageError::UnsupportedFeature)?;
    if matches!(nclx.primaries, 1 | 2) && matches!(nclx.transfer, 1 | 2 | 6 | 13 | 14) {
        return Ok(None);
    }
    Ok(Some(matrix_profile(chromaticities, curve)))
}

const D50: [f64; 3] = [0.9642, 1.0, 0.8249];

fn xyz_of((x, y): (f64, f64)) -> [f64; 3] {
    [x / y, 1.0, (1.0 - x - y) / y]
}

type Matrix = [[f64; 3]; 3];

fn multiply(a: &Matrix, b: &Matrix) -> Matrix {
    let mut out = [[0.0; 3]; 3];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn apply(m: &Matrix, v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| (0..3).map(|k| m[i][k] * v[k]).sum())
}

fn inverse(m: &Matrix) -> Matrix {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    [
        [
            (e * i - f * h) / det,
            (c * h - b * i) / det,
            (b * f - c * e) / det,
        ],
        [
            (f * g - d * i) / det,
            (a * i - c * g) / det,
            (c * d - a * f) / det,
        ],
        [
            (d * h - e * g) / det,
            (b * g - a * h) / det,
            (a * e - b * d) / det,
        ],
    ]
}

/// The RGB-to-XYZ matrix adapted to D50 with Bradford, and the adaptation itself.
fn rgb_to_xyz_d50(chromaticities: [(f64, f64); 4]) -> (Matrix, Matrix) {
    let [red, green, blue, white] = chromaticities.map(xyz_of);
    let columns = [red, green, blue];
    let m: Matrix = [0, 1, 2].map(|i| [0, 1, 2].map(|j| columns[j][i]));
    let scale = apply(&inverse(&m), white);
    let m: Matrix = [0, 1, 2].map(|i| [0, 1, 2].map(|j| m[i][j] * scale[j]));
    let bradford: Matrix = [
        [0.8951, 0.2664, -0.1614],
        [-0.7502, 1.7135, 0.0367],
        [0.0389, -0.0685, 1.0296],
    ];
    let (cone_white, cone_d50) = (apply(&bradford, white), apply(&bradford, D50));
    let mut diagonal = [[0.0; 3]; 3];
    for i in 0..3 {
        diagonal[i][i] = cone_d50[i] / cone_white[i];
    }
    let adapt = multiply(&inverse(&bradford), &multiply(&diagonal, &bradford));
    (multiply(&adapt, &m), adapt)
}

fn s15f16(value: f64) -> [u8; 4] {
    ((value * 65_536.0).round() as i32).to_be_bytes()
}

fn mluc(text: &str) -> Vec<u8> {
    let encoded: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let mut out = b"mluc\0\0\0\0".to_vec();
    for value in [1u32, 12] {
        out.extend(value.to_be_bytes());
    }
    out.extend(b"enUS");
    out.extend((encoded.len() as u32).to_be_bytes());
    out.extend(28u32.to_be_bytes());
    out.extend(encoded);
    out
}

/// An ICC 4.3 display profile with a D50-adapted colorant matrix and one parametric curve.
fn matrix_profile(chromaticities: [(f64, f64); 4], curve: [f64; 5]) -> Vec<u8> {
    let (matrix, adapt) = rgb_to_xyz_d50(chromaticities);
    let xyz = |v: [f64; 3]| {
        let mut out = b"XYZ \0\0\0\0".to_vec();
        out.extend(v.iter().flat_map(|c| s15f16(*c)));
        out
    };
    let mut trc = b"para\0\0\0\0\0\x03\0\0".to_vec();
    trc.extend(curve.iter().flat_map(|v| s15f16(*v)));
    let mut chad = b"sf32\0\0\0\0".to_vec();
    chad.extend(adapt.iter().flatten().flat_map(|v| s15f16(*v)));
    let column = |j: usize| xyz([matrix[0][j], matrix[1][j], matrix[2][j]]);
    let tags: [(&[u8; 4], Vec<u8>); 10] = [
        (
            b"desc",
            mluc("Convertit, from the image's colour description"),
        ),
        (b"cprt", mluc("No copyright, use freely")),
        (b"wtpt", xyz(D50)),
        (b"chad", chad),
        (b"rXYZ", column(0)),
        (b"gXYZ", column(1)),
        (b"bXYZ", column(2)),
        (b"rTRC", trc.clone()),
        (b"gTRC", trc.clone()),
        (b"bTRC", trc),
    ];
    let mut table = (tags.len() as u32).to_be_bytes().to_vec();
    let mut data = Vec::new();
    let start = 128 + 4 + 12 * tags.len();
    for (signature, mut body) in tags {
        body.resize(body.len().next_multiple_of(4), 0);
        table.extend(signature);
        table.extend(((start + data.len()) as u32).to_be_bytes());
        table.extend((body.len() as u32).to_be_bytes());
        data.extend(body);
    }
    let mut header = Vec::with_capacity(128);
    header.extend(((start + data.len()) as u32).to_be_bytes());
    header.extend([0; 4]);
    header.extend(0x0430_0000u32.to_be_bytes());
    header.extend(b"mntrRGB XYZ ");
    header.extend([0; 12]);
    header.extend(b"acsp");
    header.resize(68, 0);
    header.extend(D50.iter().flat_map(|c| s15f16(*c)));
    header.resize(128, 0);
    [header, table, data].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(width: u32, height: u32, bits: u8, alpha: bool) -> Report {
        Report {
            width,
            height,
            bits,
            alpha,
            premultiplied: false,
            icc_bytes: 0,
            nclx: None,
            images: 1,
            gain_map: false,
            depth: false,
            sequence: false,
            from_sequence: false,
        }
    }

    const P3: Nclx = Nclx {
        primaries: 12,
        transfer: 13,
        matrix: 6,
    };

    #[test]
    fn reads_the_report_the_helper_prints() {
        let line = br#"{"width":112,"height":176,"bits":8,"alpha":false,"premultiplied":false,"icc_bytes":632,"nclx":{"primaries":12,"transfer":13,"matrix":6},"images":1,"gain_map":false,"depth":false,"sequence":false,"from_sequence":false}
"#;
        let parsed = parse_report(line).unwrap();
        assert_eq!(
            (parsed.width, parsed.height, parsed.icc_bytes),
            (112, 176, 632)
        );
        assert_eq!(parsed.nclx, Some(P3));
        assert_eq!(expected_length(&parsed), 112 * 176 * 3 + 632);
    }

    #[test]
    fn maps_refusals_and_refuses_anything_else() {
        let refused = |error: &str| {
            parse_report(format!("{{\"error\":\"{error}\",\"detail\":\"x\"}}\n").as_bytes())
                .unwrap_err()
        };
        assert_eq!(refused("too_large"), ImageError::TooManyPixels);
        assert_eq!(refused("too_big_file"), ImageError::FileTooLarge);
        assert_eq!(refused("unsupported"), ImageError::UnsupportedFeature);
        assert_eq!(refused("unreadable"), ImageError::Unreadable);
        assert_eq!(refused("io"), ImageError::Unreadable);
        let good = r#"{"width":2,"height":2,"bits":8,"alpha":false,"premultiplied":false,"icc_bytes":0,"nclx":null,"images":1,"gain_map":false,"depth":false,"sequence":false,"from_sequence":false}"#;
        assert!(parse_report(format!("{good}\n").as_bytes()).is_ok());
        for bad in [
            good.to_string(),                                  // no line end
            format!("{good}\n{good}\n"),                       // two lines
            good.replace("\"bits\":8", "\"bits\":7") + "\n",   // depth out of range
            good.replace("\"width\":2", "\"width\":0") + "\n", // no pixels
            good.replace("}", ",\"extra\":1}") + "\n",         // unknown field
            good.replace("\"icc_bytes\":0", "\"icc_bytes\":4194305") + "\n",
            format!("{}\n", " ".repeat(MAX_REPORT)),
        ] {
            assert_eq!(
                parse_report(bad.as_bytes()),
                Err(ImageError::Unreadable),
                "{bad:.60}"
            );
        }
        let huge = good
            .replace("\"width\":2", "\"width\":20000")
            .replace("\"height\":2", "\"height\":10000");
        assert_eq!(
            parse_report(format!("{huge}\n").as_bytes()),
            Err(ImageError::TooLarge {
                width: 20000,
                height: 10000
            })
        );
    }

    #[test]
    fn builds_8_bit_rgb_and_checks_the_length() {
        let report = report(2, 1, 8, false);
        let decoded = build(&report, &[255, 0, 0, 0, 0, 255]).unwrap();
        assert_eq!(decoded.image.to_rgb8().as_raw(), &[255, 0, 0, 0, 0, 255]);
        assert!(decoded.icc.is_none());
        assert_eq!(build(&report, &[0; 5]).unwrap_err(), ImageError::Unreadable);
        assert_eq!(build(&report, &[0; 7]).unwrap_err(), ImageError::Unreadable);
    }

    #[test]
    fn scales_10_bit_samples_and_refuses_values_past_the_depth() {
        let report = report(1, 1, 10, true);
        let words: Vec<u8> = [1023u16, 512, 0, 1023]
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect();
        let image = build(&report, &words).unwrap().image;
        assert_eq!(image.to_rgba16().as_raw(), &[65_535, 32_800, 0, 65_535]);
        let mut past = words.clone();
        past[0..2].copy_from_slice(&1024u16.to_le_bytes());
        assert_eq!(build(&report, &past).unwrap_err(), ImageError::Unreadable);
    }

    #[test]
    fn divides_out_premultiplied_alpha() {
        let mut report = report(2, 1, 8, true);
        report.premultiplied = true;
        let image = build(&report, &[64, 32, 0, 128, 9, 9, 9, 0]).unwrap().image;
        assert_eq!(image.to_rgba8().as_raw(), &[128, 64, 0, 128, 0, 0, 0, 0]);
    }

    #[test]
    fn keeps_an_rgb_profile_and_refuses_a_cmyk_one() {
        let mut report = report(1, 1, 8, false);
        let icc = icc_from_nclx(P3).unwrap().unwrap();
        report.icc_bytes = icc.len() as u64;
        report.nclx = Some(P3);
        let raw = [&[1, 2, 3][..], &icc].concat();
        assert_eq!(build(&report, &raw).unwrap().icc, Some(icc.clone()));
        let mut cmyk = icc.clone();
        cmyk[16..20].copy_from_slice(b"CMYK");
        let raw = [&[1, 2, 3][..], &cmyk].concat();
        assert_eq!(build(&report, &raw).unwrap_err(), ImageError::Unreadable);
    }

    #[test]
    fn refuses_hdr_from_nclx_or_a_cicp_tag() {
        let mut report = report(1, 1, 8, false);
        report.nclx = Some(Nclx {
            primaries: 9,
            transfer: 16,
            matrix: 9,
        });
        assert_eq!(build(&report, &[0; 3]).unwrap_err(), ImageError::Hdr);
        report.nclx = Some(Nclx {
            primaries: 9,
            transfer: 18,
            matrix: 9,
        });
        assert_eq!(build(&report, &[0; 3]).unwrap_err(), ImageError::Hdr);
        // A profile with a cicp tag naming PQ, added after its other tags.
        let mut icc = icc_from_nclx(P3).unwrap().unwrap();
        let count = u32::from_be_bytes(icc[128..132].try_into().unwrap());
        let cicp_at = icc.len() as u32 + 12;
        let mut entry = b"cicp".to_vec();
        entry.extend(cicp_at.to_be_bytes());
        entry.extend(12u32.to_be_bytes());
        icc.splice(132 + 12 * count as usize..132 + 12 * count as usize, entry);
        icc[128..132].copy_from_slice(&(count + 1).to_be_bytes());
        for index in 0..count as usize {
            let at = 132 + index * 12 + 4;
            let offset = u32::from_be_bytes(icc[at..at + 4].try_into().unwrap()) + 12;
            icc[at..at + 4].copy_from_slice(&offset.to_be_bytes());
        }
        icc.extend(b"cicp\0\0\0\0\x09\x10\0\x01");
        let size = icc.len() as u32;
        icc[0..4].copy_from_slice(&size.to_be_bytes());
        assert_eq!(cicp_transfer(&icc), Some(PQ));
        report.nclx = None;
        report.icc_bytes = icc.len() as u64;
        let raw = [&[0, 0, 0][..], &icc].concat();
        assert_eq!(build(&report, &raw).unwrap_err(), ImageError::Hdr);
    }

    #[test]
    fn makes_a_profile_only_for_colours_other_than_srgb() {
        assert_eq!(
            icc_from_nclx(Nclx {
                primaries: 1,
                transfer: 13,
                matrix: 6
            }),
            Ok(None)
        );
        assert_eq!(
            icc_from_nclx(Nclx {
                primaries: 2,
                transfer: 2,
                matrix: 2
            }),
            Ok(None)
        );
        assert_eq!(
            icc_from_nclx(Nclx {
                primaries: 1,
                transfer: 1,
                matrix: 1
            }),
            Ok(None)
        );
        assert!(
            icc_from_nclx(Nclx {
                primaries: 9,
                transfer: 14,
                matrix: 9
            })
            .unwrap()
            .is_some()
        );
        // BT.2020's 12-bit curve differs a little from BT.709's, so it gets a profile.
        assert!(
            icc_from_nclx(Nclx {
                primaries: 1,
                transfer: 15,
                matrix: 1
            })
            .unwrap()
            .is_some()
        );
        assert_eq!(
            icc_from_nclx(Nclx {
                primaries: 22,
                transfer: 13,
                matrix: 6
            }),
            Err(ImageError::UnsupportedFeature)
        );
        assert_eq!(
            icc_from_nclx(Nclx {
                primaries: 12,
                transfer: 17,
                matrix: 6
            }),
            Err(ImageError::UnsupportedFeature)
        );
        // With no profile, a P3 description becomes one.
        let mut report = report(1, 1, 8, false);
        report.nclx = Some(P3);
        let icc = build(&report, &[0; 3]).unwrap().icc.unwrap();
        assert_eq!(profile_space(&icc), Some(ProfileSpace::Rgb));
    }

    /// The tag `signature`'s data in an ICC profile.
    fn tag<'a>(profile: &'a [u8], signature: &[u8; 4]) -> &'a [u8] {
        let count = u32::from_be_bytes(profile[128..132].try_into().unwrap()) as usize;
        (0..count)
            .find_map(|index| {
                let entry = &profile[132 + index * 12..144 + index * 12];
                (&entry[..4] == signature).then(|| {
                    let offset = u32::from_be_bytes(entry[4..8].try_into().unwrap()) as usize;
                    let size = u32::from_be_bytes(entry[8..12].try_into().unwrap()) as usize;
                    &profile[offset..offset + size]
                })
            })
            .unwrap()
    }

    #[test]
    fn the_p3_profile_matches_the_fixture_profile() {
        // fixtures/heif/display-p3.icc was computed by make_heif_fixtures.py from the same
        // published values; LittleCMS reads it (fixtures/HEIF.md).
        let fixture = include_bytes!("../../fixtures/heif/display-p3.icc");
        let made = icc_from_nclx(P3).unwrap().unwrap();
        assert_eq!(
            u32::from_be_bytes(made[0..4].try_into().unwrap()) as usize,
            made.len()
        );
        assert_eq!(&made[4..68], &fixture[4..68]);
        assert_eq!(&made[68..80], &fixture[68..80]);
        for signature in [
            b"wtpt", b"chad", b"rXYZ", b"gXYZ", b"bXYZ", b"rTRC", b"gTRC", b"bTRC",
        ] {
            assert_eq!(
                tag(&made, signature),
                tag(fixture, signature),
                "{signature:?}"
            );
        }
    }

    #[test]
    fn notes_what_was_left_out() {
        let mut report = report(1, 1, 8, false);
        assert_eq!(note(&report), None);
        report.images = 3;
        report.gain_map = true;
        assert_eq!(
            note(&report).unwrap(),
            "This file holds 3 images: only its main image was converted. Its HDR gain map was \
             left out, so the result is the standard-range image."
        );
        // Depth maps are left out without a note.
        let mut depth = super::tests::report(1, 1, 8, false);
        depth.depth = true;
        assert_eq!(note(&depth), None);
        // A still image beside a sequence, or the first frame of a sequence alone.
        for from_sequence in [false, true] {
            let mut animated = super::tests::report(1, 1, 8, false);
            animated.sequence = true;
            animated.from_sequence = from_sequence;
            assert_eq!(
                note(&animated).unwrap(),
                "This file is animated: only one frame of it was converted."
            );
        }
    }

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../fixtures/heif")
            .join(name)
    }

    #[test]
    fn a_cancelled_or_missing_helper_fails_with_its_reason() {
        let helper = Path::new(r"C:\nowhere\convertit-heif.exe");
        let source = fixture("mirrored.heic");
        let failed = |cancel: bool| {
            decode_file(helper, &source, &AtomicBool::new(cancel))
                .map(|_| ())
                .unwrap_err()
        };
        assert_eq!(failed(true), "The conversion was cancelled.");
        assert_eq!(
            failed(false),
            "The HEIC and AVIF reader is missing. Reinstall Convertit."
        );
    }

    fn rgb(image: &DynamicImage, x: u32, y: u32) -> [u8; 3] {
        image.to_rgb8().get_pixel(x, y).0
    }

    fn near(actual: [u8; 3], expected: [u8; 3]) -> bool {
        actual
            .iter()
            .zip(expected)
            .all(|(a, e)| a.abs_diff(e) <= 12)
    }

    // The fixtures' colours (fixtures/HEIF.md, scripts/check_heif_helper.py).
    const RED: [u8; 3] = [255, 0, 0];
    const GREEN: [u8; 3] = [30, 200, 60];
    const BLUE: [u8; 3] = [40, 60, 220];
    const WHITE: [u8; 3] = [255, 255, 255];

    /// Runs the real helper on every fixture (fixtures/HEIF.md) when
    /// `CONVERTIT_HEIF_ENGINE_DIR` names it.
    #[test]
    fn the_real_helper_reads_every_fixture_when_configured() {
        let Some(engine) = crate::heif_engine::development_engine() else {
            eprintln!("skipped: CONVERTIT_HEIF_ENGINE_DIR is not set");
            return;
        };
        let helper = engine.helper();
        let go = AtomicBool::new(false);
        let read = |name: &str| decode_file(&helper, &fixture(name), &go);
        let size = |image: &DynamicImage| (image.width(), image.height());

        let (grid, note) = read("grid-rotated.heic").unwrap();
        assert_eq!(size(&grid.image), (112, 176));
        assert_eq!(grid.icc, Some(fs::read(fixture("display-p3.icc")).unwrap()));
        assert_eq!(note, None);
        for ((x, y), colour) in [
            ((20, 30), BLUE),
            ((90, 30), RED),
            ((20, 150), WHITE),
            ((90, 150), GREEN),
        ] {
            assert!(near(rgb(&grid.image, x, y), colour), "grid at {x}, {y}");
        }

        let (mirrored, _) = read("mirrored.heic").unwrap();
        assert_eq!(size(&mirrored.image), (48, 64));
        assert_eq!(mirrored.icc, None);
        for ((x, y), colour) in [
            ((10, 10), WHITE),
            ((38, 10), GREEN),
            ((10, 54), BLUE),
            ((38, 54), RED),
        ] {
            assert!(
                near(rgb(&mirrored.image, x, y), colour),
                "mirrored at {x}, {y}"
            );
        }

        let (alpha, _) = read("alpha-10bit.avif").unwrap();
        let DynamicImage::ImageRgba16(alpha) = alpha.image else {
            panic!("10-bit alpha is read as 16-bit RGBA");
        };
        // Alpha is coded lossily too: within 12 of 255, on the 16-bit scale.
        for ((x, y), expected) in [((10, 10), 255), ((54, 10), 128), ((54, 38), 0)] {
            let got = alpha.get_pixel(x, y).0[3];
            assert!(
                got.abs_diff(expected * 257) <= 12 * 257,
                "alpha {got} at {x}, {y}"
            );
        }

        let (p3, _) = read("p3-nclx.avif").unwrap();
        let profile = p3.icc.expect("nclx Display P3 becomes a profile");
        assert_eq!(profile_space(&profile), Some(ProfileSpace::Rgb));

        let (several, note) = read("several.avif").unwrap();
        assert!(near(rgb(&several.image, 10, 10), RED));
        assert_eq!(
            note.as_deref(),
            Some("This file holds 2 images: only its main image was converted.")
        );
        let (_, note) = read("gain-map.heic").unwrap();
        assert!(note.unwrap().contains("gain map"));
        let (animated, note) = read("animated.avif").unwrap();
        assert!(near(rgb(&animated.image, 32, 24), RED));
        assert!(note.unwrap().starts_with("This file is animated"));

        let refused = |name: &str| read(name).map(|_| ()).unwrap_err();
        assert_eq!(refused("hdr-pq.avif"), ImageError::Hdr.to_string());
        assert_eq!(refused("damaged.avif"), ImageError::Unreadable.to_string());
        assert_eq!(
            refused("oversized.heic"),
            ImageError::TooManyPixels.to_string()
        );
    }
}
