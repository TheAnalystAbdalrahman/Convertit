//! Shows and removes the personal data photos carry, without touching the picture (#129).
//!
//! Unlike conversion, which decodes and re-encodes the pixels, this tool keeps the file's
//! type and its image data byte for byte, and only drops or rewrites metadata.

// The tool reaches the app in the last change of #129.
#![cfg_attr(not(test), allow(dead_code))]

pub mod tiff;
