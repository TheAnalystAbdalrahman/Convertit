//! Shows and removes the personal data photos carry, without touching the picture (#129).
//!
//! Unlike conversion, which decodes and re-encodes the pixels, this tool keeps the file's
//! type and its image data byte for byte, and only drops or rewrites metadata.

// The tool reaches the app in the last change of #129.
#![cfg_attr(not(test), allow(dead_code))]

use serde::Serialize;

pub mod jpeg;
pub mod png;
pub mod tiff;
pub mod webp;

/// What a photo's metadata holds, as the tool shows it before removing anything.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    /// It says, or may say, where the photo was taken.
    pub location: bool,
    /// The camera's make and model.
    pub camera: Option<String>,
    /// When the photo was taken, as EXIF writes it: `YYYY:MM:DD HH:MM:SS`.
    pub taken: Option<String>,
    /// It holds personal data other than an orientation, such as EXIF, XMP, IPTC,
    /// comments or extra images: everything "All personal data" removes.
    pub personal: bool,
}

/// What the tool removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Only what says where the photo was taken; the camera, date and the rest stay.
    Location,
    /// All personal data: everything but the image, how to show it and its orientation.
    All,
}

/// The file is not one the tool can read: not of its type, or damaged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unreadable;

/// Whether `text`, such as an XMP packet, names a latitude or longitude, in any case and
/// any namespace: `exif:GPSLatitude`, `drone-dji:GpsLongitude` and the like.
fn mentions_location(text: &[u8]) -> bool {
    [&b"latitude"[..], b"longitude"].iter().any(|word| {
        text.windows(word.len())
            .any(|window| window.eq_ignore_ascii_case(word))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn location_is_mentioned_in_any_case_and_namespace() {
        for text in [
            &b"<exif:GPSLatitude>41,12.34N</exif:GPSLatitude>"[..],
            b"drone-dji:GpsLongitude=\"2.1\"",
            b"LATITUDE",
        ] {
            assert!(mentions_location(text));
        }
        for text in [
            &b"<exif:GPSVersionID>2.3</exif:GPSVersionID>"[..],
            b"",
            b"latitud",
        ] {
            assert!(!mentions_location(text));
        }
    }
}
