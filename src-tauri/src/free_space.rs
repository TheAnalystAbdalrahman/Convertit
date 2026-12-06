//! Checking that the drive has room before an output is written (#33).
//!
//! A job estimates how large its output can get and checks the free space on the
//! destination's drive before it reserves anything, so a drive that is clearly too full
//! is reported at once instead of after minutes of work. The estimate errs on the large
//! side. When the length or the free space is unknown the check is skipped: a write that
//! still runs out of space fails, removes its partial output and says the drive is full.

use std::io;
use std::path::Path;

use crate::media_convert::Preset;

/// Room left over after the estimate, for the container, the job history and other
/// programs writing at the same time.
pub const SPARE_BYTES: u64 = 32 * 1024 * 1024;

/// The free space on the drive holding `dir` that this user may use, in bytes.
#[cfg(windows)]
pub fn available(dir: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0u64;
    // SAFETY: `wide` is NUL-terminated and outlives the call; the other two outputs may be
    // null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(free)
    }
}

/// Elsewhere the free space is not known, so the check is skipped.
#[cfg(not(windows))]
pub fn available(_dir: &Path) -> io::Result<u64> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Whether `free` bytes leave room for `needed` plus [`SPARE_BYTES`]; the message says
/// how much is needed and how much is free when they do not.
pub fn check_room(needed: u64, free: u64) -> Result<(), String> {
    if needed
        .checked_add(SPARE_BYTES)
        .is_some_and(|total| total <= free)
    {
        return Ok(());
    }
    Err(format!(
        "There is not enough free space on the drive. This needs about {}, and {} is free. Free up some space and try again.",
        size(needed.saturating_add(SPARE_BYTES)),
        size(free)
    ))
}

/// Checks that the drive holding `dir` has room for `needed` bytes. An unknown estimate
/// or free space passes.
pub fn check(dir: &Path, needed: Option<u64>) -> Result<(), String> {
    match (needed, available(dir)) {
        (Some(needed), Ok(free)) => check_room(needed, free),
        _ => Ok(()),
    }
}

/// The most an audio preset writes for `seconds` of audio from a source of `source_len`
/// bytes: the highest bit rate its encoder settings reach, or the whole source for a
/// copy. `None` when what it needs is unknown.
pub fn audio_estimate(
    preset: Preset,
    seconds: Option<f64>,
    source_len: Option<u64>,
) -> Option<u64> {
    let kbit_per_second = match preset {
        // LAME's VBR quality 2 stays within MP3's 320 kbit/s ceiling.
        Preset::Mp3 => 320.0,
        // Quality 6 averages about 115 kbit/s; its peaks stay well below 192.
        Preset::Mp3Small => 192.0,
        // A fixed 128 kbit/s, with room for the container.
        Preset::M4aSmall => 160.0,
        // A copy of one audio track is never larger than the file it comes from.
        Preset::M4aCopy => return source_len,
    };
    let seconds = seconds.filter(|seconds| seconds.is_finite() && *seconds >= 0.0)?;
    Some((seconds * kbit_per_second * 1000.0 / 8.0).ceil() as u64)
}

/// The most a fast cut of `part_seconds` writes from a source of `source_len` bytes that
/// lasts `source_seconds`: its share of the source, with a tenth more for a bit rate that
/// varies along the file. `None` when what it needs is unknown.
pub fn copy_estimate(
    part_seconds: f64,
    source_seconds: Option<f64>,
    source_len: Option<u64>,
) -> Option<u64> {
    let total = source_seconds.filter(|seconds| seconds.is_finite() && *seconds > 0.0)?;
    let share = (part_seconds / total).clamp(0.0, 1.0);
    let bytes = source_len? as f64 * (share * 1.1).min(1.0);
    Some(bytes.ceil() as u64)
}

/// A size as Windows Explorer shows it: "512 KB", "12.5 MB", "1.2 GB".
fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value < 10.0 && unit > 0 {
        format!("{:.1} {}", value, UNITS[unit])
    } else {
        format!("{:.0} {}", value.max(1.0), UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_is_checked_with_some_to_spare() {
        assert_eq!(check_room(0, SPARE_BYTES), Ok(()));
        assert_eq!(check_room(100, 100 + SPARE_BYTES), Ok(()));
        assert_eq!(
            check_room(1, SPARE_BYTES),
            Err(
                "There is not enough free space on the drive. This needs about 32 MB, and 32 MB is free. Free up some space and try again."
                    .into()
            )
        );
        let gb = 1024 * 1024 * 1024;
        assert_eq!(
            check_room(3 * gb / 2, 300 * 1024 * 1024),
            Err(
                "There is not enough free space on the drive. This needs about 1.5 GB, and 300 MB is free. Free up some space and try again."
                    .into()
            )
        );
        assert!(check_room(u64::MAX, u64::MAX).is_err());
    }

    #[test]
    fn sizes_read_as_explorer_shows_them() {
        assert_eq!(size(0), "1 KB");
        assert_eq!(size(512 * 1024), "512 KB");
        assert_eq!(size(12 * 1024 * 1024 + 300 * 1024), "12 MB");
        assert_eq!(size(5 * 1024 * 1024 + 300 * 1024), "5.3 MB");
        assert_eq!(size(2048 * 1024 * 1024 * 1024), "2.0 TB");
    }

    #[test]
    fn outputs_are_estimated_on_the_large_side() {
        // An hour of MP3 at up to 320 kbit/s.
        assert_eq!(
            audio_estimate(Preset::Mp3, Some(3600.0), None),
            Some(144_000_000)
        );
        assert_eq!(
            audio_estimate(Preset::Mp3Small, Some(10.0), None),
            Some(240_000)
        );
        assert_eq!(
            audio_estimate(Preset::M4aSmall, Some(10.0), None),
            Some(200_000)
        );
        assert_eq!(
            audio_estimate(Preset::M4aCopy, Some(10.0), Some(5_000)),
            Some(5_000)
        );
        assert_eq!(audio_estimate(Preset::Mp3, None, Some(5_000)), None);
        assert_eq!(audio_estimate(Preset::Mp3, Some(f64::NAN), None), None);

        assert_eq!(
            copy_estimate(30.0, Some(60.0), Some(1_000_000)),
            Some(550_000)
        );
        // Never more than the whole source.
        assert_eq!(
            copy_estimate(59.0, Some(60.0), Some(1_000_000)),
            Some(1_000_000)
        );
        assert_eq!(copy_estimate(30.0, None, Some(1_000_000)), None);
        assert_eq!(copy_estimate(30.0, Some(0.0), Some(1_000_000)), None);
        assert_eq!(copy_estimate(30.0, Some(60.0), None), None);
    }

    #[test]
    fn the_free_space_of_a_real_folder_is_read() {
        let temp = std::env::temp_dir();
        let free = available(&temp).unwrap();
        assert!(free > 0);
        assert_eq!(check(&temp, Some(0)), check_room(0, free));
        assert!(check(&temp, Some(u64::MAX / 2)).is_err());
        assert_eq!(check(&temp, None), Ok(()));
        // A folder that is not there cannot be checked, so the job goes on and fails as it
        // would have.
        assert!(available(&temp.join("convertit-no-such-folder-0f3a")).is_err());
        assert_eq!(
            check(
                &temp.join("convertit-no-such-folder-0f3a"),
                Some(u64::MAX / 2)
            ),
            Ok(())
        );
    }
}
