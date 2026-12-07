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

/// The least room left over after the estimate, for the job history and other programs
/// writing at the same time.
const MIN_SPARE: u64 = 1024 * 1024;
/// The most room asked for beyond the estimate.
const MAX_SPARE: u64 = 32 * 1024 * 1024;

/// Room left over after an estimate of `needed` bytes: a tenth of it, at least 1 MiB and at
/// most 32 MiB, so a small output on a nearly full drive is not refused for room it does
/// not need.
fn spare(needed: u64) -> u64 {
    (needed / 10).clamp(MIN_SPARE, MAX_SPARE)
}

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

/// Whether `free` bytes leave room for `needed` plus some to spare; the message says how
/// much is needed and how much is free when they do not.
pub fn check_room(needed: u64, free: u64) -> Result<(), String> {
    let total = needed.checked_add(spare(needed));
    if total.is_some_and(|total| total <= free) {
        return Ok(());
    }
    Err(format!(
        "There is not enough free space on the drive. This needs about {}, and {} is free. Free up some space and try again.",
        size(total.unwrap_or(u64::MAX)),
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

/// Room for the header and tags of a file a track is copied into.
const COPY_HEADER_ROOM: u64 = 64 * 1024;

/// The most an audio preset writes for `seconds` of audio: the highest bit rate its
/// encoder settings reach. `None` when what it needs is unknown, and the check is then
/// skipped.
///
/// A copy of AAC audio with `channels` at `sample_rate` is bounded twice. AAC itself allows
/// a frame of 1,024 samples at most 6,144 bits a channel, so a channel never takes more
/// than 6 bits a sample, however large the video beside it. And a copied track is never
/// larger than the file of `source_len` bytes it comes from, which keeps an ordinary track
/// from being held to AAC's ceiling.
///
/// Tags the source carries are copied too and are not counted, beyond the room
/// [`check_room`] leaves spare. A file with unusually large tags can pass and still run
/// out of space; the job then stops, removes what it wrote and says the drive is full.
pub fn audio_estimate(
    preset: Preset,
    seconds: Option<f64>,
    channels: Option<u32>,
    sample_rate: Option<u32>,
    source_len: Option<u64>,
) -> Option<u64> {
    let bits_per_second = match preset {
        // A track copied as it is, into a file with a small header, is never larger than
        // the file it comes from.
        Preset::Mp3Copy
        | Preset::FlacCopy
        | Preset::WavCopy
        | Preset::AlacCopy
        | Preset::Original => {
            return source_len.map(|len| len.saturating_add(COPY_HEADER_ROOM));
        }
        // LAME's VBR quality 2 stays within MP3's 320 kbit/s ceiling.
        Preset::Mp3 => 320_000.0,
        // Quality 6 averages about 115 kbit/s; its peaks stay well below 192.
        Preset::Mp3Small => 192_000.0,
        // A fixed 128 kbit/s, with room for the container.
        Preset::M4aSmall => 160_000.0,
        Preset::M4aCopy => 6.0 * f64::from(channels?) * f64::from(sample_rate?),
        // 16 bits a sample, with room for the header and any tags.
        Preset::Wav => 16.5 * f64::from(channels?) * f64::from(sample_rate?),
        // FLAC stores at most 24 bits a sample here (a lossy source is decoded to 24 bits),
        // and a frame that does not compress is stored as it is, with a small header.
        Preset::Flac => 25.0 * f64::from(channels?) * f64::from(sample_rate?),
    };
    let seconds = seconds.filter(|seconds| seconds.is_finite() && *seconds >= 0.0)?;
    let bound = (seconds * bits_per_second / 8.0).ceil() as u64;
    Some(match (preset, source_len) {
        (Preset::M4aCopy, Some(len)) => bound.min(len),
        _ => bound,
    })
}

/// The size of files joined without re-encoding, given each file's size and whether the
/// join keeps everything in it: about the files together. `None` when a size is unknown,
/// or when a file holds something the join leaves out, such as a cover picture or
/// subtitles, whose size is not known apart from the rest; the check is then skipped.
pub fn join_estimate(files: impl IntoIterator<Item = (Option<u64>, bool)>) -> Option<u64> {
    files.into_iter().try_fold(
        0u64,
        |total, (len, whole)| {
            if whole { total.checked_add(len?) } else { None }
        },
    )
}

/// A size as Windows Explorer shows it: "512 KB", "12.5 MB", "1.2 GB".
pub fn size(bytes: u64) -> String {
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
        let mb = 1024 * 1024;
        // A tenth to spare, at least 1 MiB and at most 32 MiB.
        assert_eq!(spare(0), mb);
        assert_eq!(spare(100 * mb), 10 * mb);
        assert_eq!(spare(10 * 1024 * mb), 32 * mb);
        assert_eq!(check_room(0, mb), Ok(()));
        assert_eq!(check_room(100, 100 + mb), Ok(()));
        // A small output fits on a nearly full drive.
        assert_eq!(check_room(mb, 16 * mb), Ok(()));
        assert_eq!(
            check_room(1, mb),
            Err(
                "There is not enough free space on the drive. This needs about 1.0 MB, and 1.0 MB is free. Free up some space and try again."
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
            audio_estimate(Preset::Mp3, Some(3600.0), None, None, None),
            Some(144_000_000)
        );
        assert_eq!(
            audio_estimate(Preset::Mp3Small, Some(10.0), None, None, None),
            Some(240_000)
        );
        assert_eq!(
            audio_estimate(Preset::M4aSmall, Some(10.0), None, None, None),
            Some(200_000)
        );
        assert_eq!(audio_estimate(Preset::Mp3, None, None, None, None), None);
        assert_eq!(
            audio_estimate(Preset::Mp3, Some(f64::NAN), None, None, None),
            None
        );
        // Copying ten seconds of stereo AAC at 48 kHz: at most 576 kbit/s, however large the
        // video beside it.
        assert_eq!(
            audio_estimate(Preset::M4aCopy, Some(10.0), Some(2), Some(48_000), None),
            Some(720_000)
        );
        assert_eq!(
            audio_estimate(Preset::M4aCopy, Some(10.0), None, Some(48_000), None),
            None
        );
        assert_eq!(
            audio_estimate(Preset::M4aCopy, Some(10.0), Some(2), None, None),
            None
        );
        // Ten minutes of 128 kbit/s stereo AAC: the source's size, not AAC's ceiling of
        // 43 MB, so it fits on a drive with 16 MiB free.
        let copy = audio_estimate(
            Preset::M4aCopy,
            Some(600.0),
            Some(2),
            Some(48_000),
            Some(9_787_489),
        );
        assert_eq!(copy, Some(9_787_489));
        assert_eq!(check_room(copy.unwrap(), 16 * 1024 * 1024), Ok(()));
        // A copy never exceeds AAC's ceiling, however large the video beside it.
        assert_eq!(
            audio_estimate(
                Preset::M4aCopy,
                Some(10.0),
                Some(2),
                Some(48_000),
                Some(4 << 30)
            ),
            Some(720_000)
        );
        // Encoded audio does not depend on the source's size.
        assert_eq!(
            audio_estimate(Preset::Mp3, Some(10.0), None, None, Some(1)),
            Some(400_000)
        );
        // Ten seconds of stereo at 48 kHz: 1.92 MB as 16-bit WAV, with room for the header,
        // and at most 24 bits a sample as FLAC, however small the source.
        assert_eq!(
            audio_estimate(Preset::Wav, Some(10.0), Some(2), Some(48_000), Some(1)),
            Some(1_980_000)
        );
        assert_eq!(
            audio_estimate(Preset::Flac, Some(10.0), Some(2), Some(48_000), Some(1)),
            Some(3_000_000)
        );
        assert_eq!(
            audio_estimate(Preset::Wav, Some(10.0), None, Some(48_000), None),
            None
        );
        assert_eq!(
            audio_estimate(Preset::Flac, Some(10.0), Some(2), None, None),
            None
        );
        // A track copied as it is: the source's size and room for a header, whatever its
        // length; unknown when the source's size is.
        for copy in [
            Preset::Mp3Copy,
            Preset::FlacCopy,
            Preset::WavCopy,
            Preset::AlacCopy,
        ] {
            assert_eq!(
                audio_estimate(copy, None, None, None, Some(1_000_000)),
                Some(1_065_536)
            );
            assert_eq!(
                audio_estimate(copy, Some(10.0), Some(2), Some(48_000), None),
                None
            );
        }
    }

    #[test]
    fn joined_files_are_estimated_only_when_kept_whole() {
        assert_eq!(join_estimate([(Some(3), true), (Some(4), true)]), Some(7));
        // A cover picture the join leaves out would be counted, so nothing is estimated.
        assert_eq!(join_estimate([(Some(3), true), (Some(4), false)]), None);
        assert_eq!(join_estimate([(Some(3), true), (None, true)]), None);
        assert_eq!(
            join_estimate([(Some(u64::MAX), true), (Some(1), true)]),
            None
        );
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
