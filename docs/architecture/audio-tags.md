# Music tags

- Status: shipped. The Tags tool reads and edits music files' tags and cover, and saves edited copies.
- Tracking: #133

## Choices

| Choice | Value | Why |
|---|---|---|
| Library | `lofty` 0.26.0, `default-features = false` (`src-tauri/Cargo.toml`) | MIT or Apache-2.0, as #133 asks (notices in `notices/packages.json`). It reads and writes the tags of all five formats through one interface, and reads only the tag blocks and the headers it needs, never decoding the audio. |
| Not FFmpeg | — | Setting tags through FFmpeg writes a whole new file through its muxer. The Tags tool does not run FFmpeg; its tests use FFprobe to read edited tags back. |
| Formats | MP3 (ID3v2.3 and 2.4, with ID3v1, APE and Lyrics3 beside them), M4A, FLAC, Ogg Vorbis, Opus | The formats #133 names. A file must be the type its name says, judged from its content: a renamed file is refused. One exception: an `.ogg` file may hold Opus as well as Vorbis. |
| Copies, not edits in place | `<name> tagged.<extension>` beside the source, with the extension in lower case | The project's rule: an output never changes its source or replaces a file. Editing in place would need its own decision. The copy is written under a temporary name, read back, then given the first free name, such as `SONG tagged (1).mp3` for `SONG.MP3`. |
| Fields | Title, artist, album, album artist, track, year, genre, cover | #133's list. A field left alone keeps every value the file has. An emptied field is removed. |
| Track and year | `src-tauri/src/audio_tags/write.rs` | Setting a track keeps the file's track total; clearing it also clears the total. Changing the year replaces the whole date with the year alone; setting the year the date already has keeps the date. |
| Every tag edited where it stands | `src-tauri/src/audio_tags/write.rs` | Lyrics, ReplayGain, chapters and other items Convertit does not show stay as they were. An older tag beside the main one (ID3v1, APE) gets the same edit, or a cleared field would still show from it. |
| MP3 | ID3v2 is the main tag | Many players read only ID3v2 once a file has one. So saving makes an ID3v2 tag when there is none, and fills in the fields it lacks from the older tags, as Convertit shows them. An ID3v2.3 tag stays 2.3. ID3v1 holds only Latin-1 text, a track up to 255 and a genre from its own list: a value it cannot hold clears that field there, and readers take it from ID3v2. An ID3v1 comment longer than 28 characters leaves no room for a track, so the track is cleared there and the comment kept. |
| Limits | Text up to 1,000 characters, no control characters; track and year 1 to 9999; a cover a JPEG or PNG of up to 10 MiB and 100 megapixels | Rust checks each limit. The page checks the text, track and year limits as they are typed, before anything is saved. |
| Large tags | lofty reads with a 32 MiB allocation limit, and an MP3's ID3v2 tag must say it is at most 32 MiB | A tag that would need more, such as a huge embedded image, is refused with its own message instead of read into memory. This is not a cap on all of a file's tags together. |
| Cover | Read and checked once when chosen, by decoding it whole, then kept for the batch | A batch sets the same checked bytes in every file. Setting a cover replaces what readers show as the cover: every front cover, or the first image when none is marked as one, as in M4A. Other images are kept. Removing the cover removes every image, because a reader would show any image left. |
| Previews | A PNG at most 192 pixels on its longer side, made in Rust from the kept bytes, sent as a `data:` URL | The page never gets a path. The content security policy allows `data:` for images only. Previews are made one at a time. One that a newer request replaced while it waited is dropped before it is made; one already being made finishes, and the page ignores its answer. |
| Crash safety | The copy's temporary file is recorded in the job history before it stops deleting itself | One that a crash leaves behind is removed at the next launch that can remove it. |

## What is checked

- Each format's audio data is byte-identical after an edit (`audio_tags/write/tests.rs`, `every_format_keeps_its_audio_and_reads_the_edit_back`).
- FFprobe, an independent reader, reads the edited tags back for MP3, M4A and FLAC, and the new cover for the same three. These tests run when `CONVERTIT_FFPROBE` is set, as it is on CI. Convertit's FFmpeg has no Ogg demuxer, so Ogg Vorbis and Opus are read back only by lofty.
- Arabic text round-trips, including in an ID3v2.3 tag.
- Damaged tags, FLAC files with ID3v2, Ogg files that are not whole pages of one stream, a cover over 100 megapixels, and an edit that would empty an ID3v1 tag a Lyrics3 tag needs are refused with a message.
- The page is tested for one file and for several, with an axe-core check after each test.

## Known limits

- lofty reads in its default mode. A damaged part that it skips is missing from the copy, though the source keeps it. Its strict mode would refuse ordinary files, such as an ID3v1 tag with no year.
- lofty writes a 28-character ID3v1 comment; Convertit puts the full 30-character comment back after saving.
