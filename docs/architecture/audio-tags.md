# Music tags

- Status: shipped. The Tags tool reads and edits music files' tags and cover, and saves edited copies.
- Tracking: #133

## Choices

| Choice | Value | Why |
|---|---|---|
| Library | `lofty` 0.26.0, `default-features = false` (`src-tauri/Cargo.toml`) | MIT or Apache-2.0, as #133 asks (notices in `notices/packages.json`). It reads and writes the tags of all five formats through one interface, and reads only the tag blocks and the headers it needs, never decoding the audio. |
| Not FFmpeg | — | Setting tags through FFmpeg writes a whole new file through its muxer. The Tags tool does not run FFmpeg; its tests use FFprobe to read edited tags back. |
| Formats | MP3 (ID3v2.3 and 2.4, with ID3v1, APE and Lyrics3 beside them), M4A, FLAC, Ogg Vorbis, Opus | The formats #133 names. A file must be the type its name says, judged from its content: a renamed file is refused, because its edited copy keeps the name. |
| Copies, not edits in place | `<name> tagged.<extension>` beside the source | The project's rule: an output never changes its source or replaces a file. Editing in place would need its own decision. The copy is written under a temporary name, read back, then given the first free name. |
| Fields | Title, artist, album, album artist, track, year, genre, cover | #133's list. A field left alone keeps every value the file has. An emptied field is removed. |
| Every tag edited where it stands | `src-tauri/src/audio_tags/write.rs` | Lyrics, ReplayGain, chapters and other items Convertit does not show stay as they were. An older tag beside the main one (ID3v1, APE) gets the same edit, or a cleared field would still show from it. |
| Limits | Text up to 1,000 characters, no control characters; track and year 1 to 9999; cover a JPEG or PNG of up to 10 MiB; tags up to 32 MiB to be read | Rust checks each limit. The page checks the text, track and year limits as they are typed, before anything is saved. A larger tag, such as a huge embedded image, is refused with its own message instead of read into memory. |
| Cover | Read and decoded once when chosen, then set in every file | A batch sets one checked image. Setting a cover replaces what readers show as the cover: every front cover, or the first image when none is marked as one, as in M4A. Other images are kept. Removing the cover removes every image, because a reader would show any image left. |
| Previews | A PNG at most 192 pixels on its longer side, made in Rust, sent as a `data:` URL | The page never gets a path. The content security policy allows `data:` for images only. Previews are made one at a time, and one a newer request replaced is dropped. |
| Crash safety | The copy's temporary file is recorded in the job history before it stops deleting itself | One that a crash leaves behind is removed at the next launch. |

## What is checked

- Each format's audio data is byte-identical after an edit (`audio_tags/write/tests.rs`, `every_format_keeps_its_audio_and_reads_the_edit_back`).
- FFprobe reads the edited tags and the new cover back. These tests run when `CONVERTIT_FFPROBE` is set, as it is on CI.
- Arabic text round-trips, including in an ID3v2.3 tag. ID3v1 and Lyrics3v2 hold only Latin-1, so a value they cannot hold clears that field there, and readers take it from ID3v2.
- Damaged tags, FLAC files with ID3v2, Ogg files that are not whole pages of one stream, and an edit that would empty an ID3v1 tag a Lyrics3 tag needs are refused with a message.
- The page is tested for one file and for several, with an axe-core check after each test.

## Known limits

- lofty reads in its default mode. A damaged part that it skips is missing from the copy, though the source keeps it. Its strict mode would refuse ordinary files, such as an ID3v1 tag with no year.
- lofty writes a 28-character ID3v1 comment; Convertit puts the full 30-character comment back after saving.
