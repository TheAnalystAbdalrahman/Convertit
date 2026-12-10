//! The Convert page's subtitle choices (#132): an external subtitle file to burn in, chosen
//! in the native dialog and named to the page only by a number, and the Windows code pages
//! such a file can be read in. `start_subtitles` in `main.rs` starts the job, which saves a
//! track as text or burns subtitles in.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde::Serialize;
use tauri_plugin_dialog::DialogExt;

use crate::inputs;
use crate::job_store::{BurnChoice, JobPreset};
use crate::subtitle_text::{self, DecodeError, Encoding};

const MAIN_WINDOW: &str = "main";

/// The subtitle file chosen last, and the number the page names it by.
#[derive(Default)]
pub struct SubtitleState {
    file: Mutex<Option<(u64, PathBuf)>>,
    files: AtomicU64,
    picking: AtomicBool,
}

impl SubtitleState {
    fn choose(&self, path: PathBuf) -> Result<u64, String> {
        let id = self.files.fetch_add(1, Ordering::Relaxed) + 1;
        *self.file.lock().map_err(|_| LOST.to_string())? = Some((id, path));
        Ok(id)
    }

    /// The files a subtitle job takes besides the video: the chosen subtitle file when
    /// `preset` burns one in, which `file` must name; none for a track saved or burned in.
    pub fn files_for(&self, preset: &JobPreset, file: Option<u64>) -> Result<Vec<PathBuf>, String> {
        let chosen = self.file.lock().map_err(|_| LOST.to_string())?.clone();
        files_for(preset, file, chosen)
    }
}

const LOST: &str = "The subtitle file could not be read. Choose it again.";

/// [`SubtitleState::files_for`], given the chosen file.
fn files_for(
    preset: &JobPreset,
    file: Option<u64>,
    chosen: Option<(u64, PathBuf)>,
) -> Result<Vec<PathBuf>, String> {
    match (preset, file) {
        (JobPreset::Burn(burn), Some(id)) if matches!(burn.burn, BurnChoice::File(_)) => {
            match chosen {
                Some((chosen, path)) if chosen == id => Ok(vec![path]),
                _ => Err("Choose the subtitle file again.".into()),
            }
        }
        (JobPreset::Burn(burn), None) if matches!(burn.burn, BurnChoice::File(_)) => {
            Err("Choose a subtitle file to burn in.".into())
        }
        (JobPreset::Burn(_), None) | (JobPreset::ExtractSubtitles(_), None) => Ok(Vec::new()),
        (JobPreset::Burn(_) | JobPreset::ExtractSubtitles(_), Some(_)) => {
            Err("A subtitle file is only used when burning in a file.".into())
        }
        _ => Err("Choose subtitles to save or burn in.".into()),
    }
}

/// A chosen subtitle file, as the page shows it.
#[derive(Debug, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SubtitlePick {
    Cancelled,
    Chosen {
        id: u64,
        name: String,
        /// The file is neither UTF-8 nor UTF-16, so its code page must be chosen.
        needs_code_page: bool,
    },
}

/// Whether the text of `bytes` needs a code page to be read, or why it cannot be used.
fn needs_code_page(bytes: &[u8]) -> Result<bool, String> {
    match subtitle_text::decode(bytes, subtitle_text::ansi_code_page()) {
        Ok((_, Encoding::CodePage(_))) => Ok(true),
        Ok(_) => Ok(false),
        // Text in another code page than Windows' own can still be read in the right one.
        Err(DecodeError::Undecodable(Encoding::CodePage(_))) => Ok(true),
        Err(error) => Err(error.to_string()),
    }
}

/// Reads the chosen file far enough to know it can be used.
fn check_file(path: &Path) -> Result<bool, String> {
    let unreadable =
        |error: std::io::Error| format!("The subtitle file could not be read. {error}");
    let length = fs::metadata(path).map_err(unreadable)?.len();
    if length > subtitle_text::MAX_SUBTITLE_BYTES as u64 {
        return Err(DecodeError::TooLarge.to_string());
    }
    needs_code_page(&fs::read(path).map_err(unreadable)?)
}

/// Opens the file dialog for a SubRip or ASS file to burn into a video, and checks it.
#[tauri::command]
pub async fn choose_subtitle_file(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, SubtitleState>,
) -> Result<SubtitlePick, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Subtitles are only available in the main window.".into());
    }
    if state
        .picking
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return Err("The file dialog is already open.".into());
    }
    struct Release<'a>(&'a AtomicBool);
    impl Drop for Release<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    let _picking = Release(&state.picking);
    let parent = window.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let path = parent
            .dialog()
            .file()
            .set_parent(&parent)
            .set_title("Choose a subtitle file")
            .add_filter("Subtitles (SRT, ASS, SSA)", &inputs::SUBTITLE_EXTENSIONS)
            .blocking_pick_file()?
            .into_path()
            .map_err(|_| "Choose a subtitle file on a local drive.".to_string());
        Some(path.and_then(|path| {
            let accepted =
                inputs::classify_subtitles(std::slice::from_ref(&path)).map_err(str::to_string)?;
            let Some(path) = accepted.paths.into_iter().next() else {
                return Err(
                    "Choose an SRT, ASS or SSA file on a local drive, not a link.".to_string(),
                );
            };
            let needs_code_page = check_file(&path)?;
            Ok((path, needs_code_page))
        }))
    })
    .await
    .map_err(|_| "The file dialog could not be opened.".to_string())?;
    let (path, needs_code_page) = match picked {
        None => return Ok(SubtitlePick::Cancelled),
        Some(result) => result?,
    };
    let name = inputs::display_names(std::slice::from_ref(&path)).remove(0);
    let id = state.choose(path)?;
    Ok(SubtitlePick::Chosen {
        id,
        name,
        needs_code_page,
    })
}

/// The code pages a subtitle file can be read in, Windows' own first among them.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodePages {
    pub system: u32,
    pub choices: Vec<u32>,
}

fn code_pages(system: u32) -> CodePages {
    let mut choices: Vec<u32> = subtitle_text::CODE_PAGES.collect();
    if !choices.contains(&system) {
        choices.push(system);
        choices.sort_unstable();
    }
    CodePages { system, choices }
}

#[tauri::command]
pub fn subtitle_code_pages() -> CodePages {
    code_pages(subtitle_text::ansi_code_page())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job_store::{BurnFile, BurnPreset};
    use crate::video_convert::Quality;

    fn burn(choice: BurnChoice) -> JobPreset {
        JobPreset::Burn(BurnPreset {
            video: Quality::Balanced,
            max_size: None,
            burn: choice,
        })
    }

    #[test]
    fn a_burn_in_takes_the_chosen_file_only_when_it_burns_a_file() {
        let file = burn(BurnChoice::File(BurnFile { code_page: 1256 }));
        let track = burn(BurnChoice::Track(3));
        let chosen = Some((2, PathBuf::from(r"C:\subs\film.srt")));
        assert_eq!(
            files_for(&file, Some(2), chosen.clone()),
            Ok(vec![PathBuf::from(r"C:\subs\film.srt")])
        );
        // A file chosen since, or none at all, is not the one the page named.
        assert!(files_for(&file, Some(1), chosen.clone()).is_err());
        assert!(files_for(&file, Some(2), None).is_err());
        assert_eq!(
            files_for(&file, None, chosen.clone()),
            Err("Choose a subtitle file to burn in.".into())
        );
        assert_eq!(files_for(&track, None, chosen.clone()), Ok(Vec::new()));
        assert!(files_for(&track, Some(2), chosen.clone()).is_err());
        let save = JobPreset::ExtractSubtitles(crate::job_store::ExtractSubtitlesPreset {
            extract_subtitles: 3,
        });
        assert_eq!(files_for(&save, None, chosen.clone()), Ok(Vec::new()));
        assert!(files_for(&save, Some(2), chosen.clone()).is_err());
        // Only subtitle jobs start here.
        let video = JobPreset::Video(crate::video_convert::VideoPreset {
            video: Quality::Balanced,
            max_size: None,
        });
        assert!(files_for(&video, None, chosen).is_err());
    }

    #[test]
    fn a_file_needs_a_code_page_only_when_it_is_not_unicode() {
        let line = "1\r\n00:00:00,000 --> 00:00:01,000\r\n";
        assert_eq!(
            needs_code_page(format!("{line}مرحبا\r\n").as_bytes()),
            Ok(false)
        );
        let utf16: Vec<u8> = format!("{line}مرحبا\r\n")
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(needs_code_page(&utf16), Ok(false));
        // Windows-1256 Arabic is not UTF-8.
        let mut arabic = line.as_bytes().to_vec();
        arabic.extend([0xE3, 0xD1, 0xCD, 0xC8, 0xC7]);
        assert_eq!(needs_code_page(&arabic), Ok(true));
        // As many NUL bytes on each side cannot be read either way.
        assert!(needs_code_page(b"a\0\0b").is_err());
    }

    #[test]
    fn a_pick_reaches_the_page_in_its_own_words() {
        let chosen = SubtitlePick::Chosen {
            id: 3,
            name: "film.srt".into(),
            needs_code_page: true,
        };
        assert_eq!(
            serde_json::to_string(&chosen).unwrap(),
            r#"{"kind":"chosen","id":3,"name":"film.srt","needsCodePage":true}"#
        );
        assert_eq!(
            serde_json::to_string(&SubtitlePick::Cancelled).unwrap(),
            r#"{"kind":"cancelled"}"#
        );
    }

    #[test]
    fn windows_own_code_page_is_offered_among_the_others() {
        assert_eq!(
            code_pages(1256),
            CodePages {
                system: 1256,
                choices: (1250..=1258).collect()
            }
        );
        let japanese = code_pages(932);
        assert_eq!(japanese.choices.first(), Some(&932));
        assert_eq!(japanese.choices.len(), 10);
    }
}
