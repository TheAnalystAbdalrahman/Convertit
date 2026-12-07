//! Writing a music file's tags (#133). [`edit`] changes the tags of a copy the caller has
//! made, never the source.
//!
//! Every tag the file has gets the same edit, each where it stands, so what Convertit does
//! not show, such as lyrics, ReplayGain or chapters, stays as it was, and the audio is not
//! touched. An older tag beside the main one, such as ID3v1 or APE in an MP3, is edited too:
//! otherwise a field cleared in the main tag would still show from it. ID3v1 and Lyrics3v2
//! hold only Latin-1 text, and ID3v1 a track up to 255 and a genre from its own list, so a
//! value they cannot hold, such as Arabic, clears that field there instead, and readers take
//! the value from ID3v2. A Lyrics3 (v1) tag holds only lyrics and is left as it is.
//! Lyrics3 tags need the ID3v1 tag after them, so an edit that would empty it is refused.
//! ID3v1 holds a 30-character comment when it has no track number; lofty writes 28, so the
//! full comment is put back after saving.
//!
//! In an MP3, ID3v2 also takes what the older tags say where it is silent, as Convertit shows
//! it, because many players read only ID3v2 once a file has one. An MP3 with only older tags
//! gets an ID3v2 tag that starts with what they say.
//!
//! The file is read as the reader reads it, in lofty's default mode. A damaged tag that
//! lofty cannot read is refused. A damaged part lofty skips is missing from the copy,
//! though the source keeps it. lofty's strict mode would refuse ordinary files instead,
//! such as an ID3v1 tag with no year. An Ogg file must be whole pages of one stream from
//! start to end: lofty copies the audio pages after the tags only as far as it can read
//! them, and numbers them as one stream.
//!
//! The cover is a JPEG or PNG file of up to [`COVER_LIMIT`], read once by [`load_cover`] and
//! decoded whole by the image converter's decoder, so a batch sets the same checked image in
//! every file. Setting it replaces the image the reader shows as the cover: every front cover,
//! or the first image when none is marked as the front, as in M4A, whose images have no type.
//! Other images, such as a back cover beside a front one, are kept. Removing the cover
//! removes every image, because a reader shows any image left as the cover. In an MP3's APE
//! tag, whose images lofty's generic view leaves out, the same is done to its cover art items.
//! Images in Vorbis comments keep the width, height and colour depth they declare.
//! The copy is read back once written, so a file Convertit could not read again is refused.

use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

use lofty::ape::{ApeItem, ApeTag};
use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::AudioFile;
use lofty::flac::FlacFile;
use lofty::id3::v1::GENRES;
use lofty::id3::v2::{Id3v2Tag, Id3v2Version};
use lofty::mp4::Mp4File;
use lofty::mpeg::MpegFile;
use lofty::ogg::tag::VorbisComments;
use lofty::ogg::{OggPictureStorage, OpusFile, VorbisFile};
use lofty::picture::{MimeType, Picture, PictureInformation, PictureType};
use lofty::tag::items::Timestamp;
use lofty::tag::{Accessor, ItemKey, ItemValue, MergeTag, SplitTag, Tag, TagExt};
use serde::Deserialize;

use super::{AudioFormat, TagError, caused_by_allocation, check_format, read_from};
use crate::image_convert::{self, Format, ImageError};

/// The longest text a field may be set to, in characters.
pub const TEXT_LIMIT: usize = 1000;
/// The largest cover image, in bytes.
pub const COVER_LIMIT: u64 = 10 * 1024 * 1024;
/// The highest track number.
pub const TRACK_LIMIT: u32 = 9999;
/// The text fields, in the order of [`TagEdit::texts`].
const TEXT_KEYS: [ItemKey; 5] = [
    ItemKey::TrackTitle,
    ItemKey::TrackArtist,
    ItemKey::AlbumTitle,
    ItemKey::AlbumArtist,
    ItemKey::Genre,
];

/// One field's change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(tag = "change", content = "value", rename_all = "camelCase")]
pub enum Change<T> {
    /// Leave what the file says.
    #[default]
    Keep,
    /// Remove the field.
    Clear,
    /// Set the field. Text that is blank once trimmed clears it.
    Set(T),
}

/// The changes to make to one file. A field left out is kept, so one edit can set the album
/// of many files and leave each one's title alone. `C` is the cover: a loaded [`CoverImage`]
/// when the edit is made, and what the page names it by when the edit arrives from there,
/// since the page never sends a path.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct TagEdit<C = CoverImage> {
    pub title: Change<String>,
    pub artist: Change<String>,
    pub album: Change<String>,
    pub album_artist: Change<String>,
    /// From 1 to [`TRACK_LIMIT`]. The track total is kept when the number is set, and
    /// cleared with it.
    pub track: Change<u32>,
    /// From 1 to 9999. Setting it replaces a full date with the year alone, unless the
    /// year is the same.
    pub year: Change<u16>,
    pub genre: Change<String>,
    /// The front cover.
    pub cover: Change<C>,
}

impl<C> Default for TagEdit<C> {
    fn default() -> Self {
        Self {
            title: Change::Keep,
            artist: Change::Keep,
            album: Change::Keep,
            album_artist: Change::Keep,
            track: Change::Keep,
            year: Change::Keep,
            genre: Change::Keep,
            cover: Change::Keep,
        }
    }
}

impl<C> TagEdit<C> {
    /// This edit with the cover `load` gives for the one it names, if it sets one.
    pub fn with_cover<D, E>(self, load: impl FnOnce(C) -> Result<D, E>) -> Result<TagEdit<D>, E> {
        Ok(TagEdit {
            title: self.title,
            artist: self.artist,
            album: self.album,
            album_artist: self.album_artist,
            track: self.track,
            year: self.year,
            genre: self.genre,
            cover: match self.cover {
                Change::Keep => Change::Keep,
                Change::Clear => Change::Clear,
                Change::Set(cover) => Change::Set(load(cover)?),
            },
        })
    }
}

/// A cover image read and checked by [`load_cover`], ready to set in any number of files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverImage {
    picture: Picture,
    width: u32,
    height: u32,
}

impl CoverImage {
    /// The image file's own bytes.
    pub fn bytes(&self) -> &[u8] {
        self.picture.data()
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }
}

/// Why an edit could not be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteError {
    /// The copy's tags could not be read.
    Read(TagError),
    /// A value the edit asks for cannot be stored.
    Value(&'static str),
    /// A FLAC file with an ID3v2 tag, which FLAC does not use and lofty cannot write.
    FlacWithId3v2,
    /// An MP3 with lyrics in a Lyrics3 tag, whose ID3v1 tag the edit would empty. lofty
    /// removes an empty ID3v1 tag with the Lyrics3 tag before it.
    LyricsNeedId3v1,
    /// An Ogg file with more than one stream, whose pages lofty would number as one.
    OggStreams,
    /// The copy, once written, has tags too large to read back.
    TooLarge,
    /// The tags could not be written into the copy.
    NotWritten,
}

impl WriteError {
    pub fn message(&self) -> &'static str {
        match self {
            Self::Read(error) => error.message(),
            Self::Value(message) => message,
            Self::FlacWithId3v2 => {
                "This FLAC file also carries an ID3v2 tag, which FLAC files do not use, so \
                 Convertit does not edit its tags."
            }
            Self::LyricsNeedId3v1 => {
                "This MP3 keeps lyrics in a Lyrics3 tag, which needs the ID3v1 tag after it, \
                 and this edit would leave that tag empty, so Convertit does not make it."
            }
            Self::OggStreams => {
                "This file holds more than one Ogg stream, and Convertit edits the tags of \
                 single-stream files only."
            }
            Self::TooLarge => {
                "With this cover, the file's tags would be over 32 MB, which is more than \
                 Convertit reads."
            }
            Self::NotWritten => "The tags could not be written into the copy.",
        }
    }
}

impl<C: Clone> TagEdit<C> {
    /// Checks the values before anything is written.
    pub fn check(&self) -> Result<(), WriteError> {
        for field in self.texts() {
            if let Change::Set(text) = field {
                if text.chars().count() > TEXT_LIMIT {
                    return Err(WriteError::Value("A tag can hold up to 1,000 characters."));
                }
                if text.chars().any(char::is_control) {
                    return Err(WriteError::Value(
                        "A tag cannot hold line breaks or other control characters.",
                    ));
                }
            }
        }
        if matches!(self.track, Change::Set(track) if !(1..=TRACK_LIMIT).contains(&track)) {
            return Err(WriteError::Value(
                "The track number must be from 1 to 9999.",
            ));
        }
        if matches!(self.year, Change::Set(year) if !(1..=9999).contains(&year)) {
            return Err(WriteError::Value("The year must be from 1 to 9999."));
        }
        Ok(())
    }

    fn texts(&self) -> [&Change<String>; 5] {
        [
            &self.title,
            &self.artist,
            &self.album,
            &self.album_artist,
            &self.genre,
        ]
    }

    /// This edit for a tag that holds only Latin-1 text, as Lyrics3v2 does: a value it cannot
    /// hold clears the field there.
    fn for_latin1(&self) -> Self {
        let latin1 = |change: &Change<String>| match change {
            Change::Set(text) if text.chars().any(|c| u32::from(c) > 0xFF) => Change::Clear,
            other => other.clone(),
        };
        Self {
            title: latin1(&self.title),
            artist: latin1(&self.artist),
            album: latin1(&self.album),
            album_artist: latin1(&self.album_artist),
            genre: latin1(&self.genre),
            ..self.clone()
        }
    }

    /// This edit for an ID3v1 tag, which holds Latin-1 text, a track number up to 255 and a
    /// genre from its own list: anything else clears the field there.
    fn for_id3v1(&self) -> Self {
        let edit = self.for_latin1();
        // As ID3v1 lists it, which is how lofty finds it there.
        let listed = |genre: &str| {
            GENRES
                .iter()
                .find(|known| known.eq_ignore_ascii_case(genre.trim()))
        };
        Self {
            track: match edit.track {
                Change::Set(track) if track > u32::from(u8::MAX) => Change::Clear,
                track => track,
            },
            genre: match edit.genre {
                Change::Set(genre) if genre.trim().is_empty() => Change::Clear,
                Change::Set(genre) => {
                    listed(&genre).map_or(Change::Clear, |known| Change::Set((*known).to_owned()))
                }
                genre => genre,
            },
            ..edit
        }
    }
}

/// Makes `edit` in the tags of the music file at `copy`, which must hold `format`. The file
/// is changed in place, so `copy` is the caller's copy, never the source. On an error the
/// copy may be half written, and the caller discards it.
pub fn edit(copy: &Path, format: AudioFormat, edit: &TagEdit) -> Result<(), WriteError> {
    edit.check()?;
    let cover = match &edit.cover {
        Change::Keep => Change::Keep,
        Change::Clear => Change::Clear,
        Change::Set(image) => Change::Set(image.picture.clone()),
    };
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(copy)
        .map_err(|_| WriteError::NotWritten)?;
    let (found, options) = check_format(&mut file, format).map_err(WriteError::Read)?;
    match found {
        AudioFormat::Mp3 => {
            let mut mp3 = MpegFile::read_from(&mut file, options).map_err(read)?;
            // Many players read only ID3v2 once a file has one, so it takes what the older
            // tags say where it is silent, as the reader fills it in.
            let id3v2 = filled_in(
                mp3.remove_id3v2().unwrap_or_default(),
                &[
                    mp3.ape().cloned().map(Tag::from),
                    mp3.lyrics3v2().cloned().map(Tag::from),
                    mp3.id3v1().cloned().map(Tag::from),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>(),
            );
            // An ID3v2.3 tag stays 2.3, for older players.
            let v23 = id3v2.original_version() == Id3v2Version::V3;
            mp3.set_id3v2(edited(id3v2, edit, &cover));
            // A comment ID3v1 holds in 30 characters, which leaves no room for a track.
            let long_comment = mp3
                .id3v1()
                .and_then(|tag| tag.comment.clone())
                .filter(|comment| comment.chars().count() > ID3V1_SHORT_COMMENT);
            if let Some(tag) = mp3.remove_id3v1() {
                let mut v1_edit = edit.for_id3v1();
                if long_comment.is_some() && matches!(v1_edit.track, Change::Set(_)) {
                    v1_edit.track = Change::Clear;
                }
                let tag = edited(tag, &v1_edit, &Change::Keep);
                if tag.is_empty() && (mp3.lyrics3().is_some() || mp3.lyrics3v2().is_some()) {
                    return Err(WriteError::LyricsNeedId3v1);
                }
                mp3.set_id3v1(tag);
            }
            if let Some(mut tag) = mp3.remove_ape() {
                ape_covered(&mut tag, &cover);
                mp3.set_ape(edited(tag, edit, &Change::Keep));
            }
            if let Some(tag) = mp3.remove_lyrics3v2() {
                mp3.set_lyrics3v2(edited(tag, &edit.for_latin1(), &Change::Keep));
            }
            // A Lyrics3 (v1) tag holds only lyrics, and stays as it is.
            rewind(&mut file)?;
            written(mp3.save_to(&mut file, saving(options).use_id3v23(v23)))?;
            if let Some(comment) = long_comment {
                restore_comment(&mut file, &comment)?;
            }
        }
        AudioFormat::M4a => {
            let mut m4a = Mp4File::read_from(&mut file, options).map_err(read)?;
            let ilst = m4a.remove_ilst().unwrap_or_default();
            m4a.set_ilst(edited(ilst, edit, &cover));
            rewind(&mut file)?;
            written(m4a.save_to(&mut file, saving(options)))?;
        }
        AudioFormat::Flac => {
            let mut flac = FlacFile::read_from(&mut file, options).map_err(read)?;
            if flac.id3v2().is_some() {
                return Err(WriteError::FlacWithId3v2);
            }
            let mut comments = flac.remove_vorbis_comments().unwrap_or_default();
            // Images in the comments come first, as the reader lists them and lofty writes
            // them, all as picture blocks.
            let mut images = comments.remove_pictures();
            images.extend(flac.remove_pictures());
            flac.set_vorbis_comments(edited(comments, edit, &Change::Keep));
            for (picture, info) in declared(images, &cover)? {
                flac.insert_picture(picture, Some(info))
                    .map_err(|_| WriteError::NotWritten)?;
            }
            rewind(&mut file)?;
            written(flac.save_to(&mut file, saving(options)))?;
        }
        AudioFormat::OggVorbis => {
            check_pages(&mut file)?;
            let mut ogg = VorbisFile::read_from(&mut file, options).map_err(read)?;
            let comments = std::mem::take(ogg.vorbis_comments_mut());
            *ogg.vorbis_comments_mut() = edited_comments(comments, edit, &cover)?;
            rewind(&mut file)?;
            written(ogg.save_to(&mut file, saving(options)))?;
        }
        AudioFormat::Opus => {
            check_pages(&mut file)?;
            let mut opus = OpusFile::read_from(&mut file, options).map_err(read)?;
            let comments = std::mem::take(opus.vorbis_comments_mut());
            *opus.vorbis_comments_mut() = edited_comments(comments, edit, &cover)?;
            rewind(&mut file)?;
            written(opus.save_to(&mut file, saving(options)))?;
        }
    }
    file.flush()
        .and_then(|()| file.sync_all())
        .map_err(|_| WriteError::NotWritten)?;
    // Read back as the reader will, from the content.
    match read_from(&mut file, format) {
        Ok(_) => Ok(()),
        Err(TagError::TooLarge) => Err(WriteError::TooLarge),
        Err(_) => Err(WriteError::NotWritten),
    }
}

/// Reads and checks the JPEG or PNG image at `path`, to set as the front cover. Its width and
/// height are as it is shown, after its orientation.
pub fn load_cover(path: &Path) -> Result<CoverImage, WriteError> {
    let unreadable = || WriteError::Value("The cover image could not be read.");
    let file = File::open(path).map_err(|_| unreadable())?;
    let metadata = file.metadata().map_err(|_| unreadable())?;
    if !metadata.is_file() {
        return Err(unreadable());
    }
    let too_large = WriteError::Value("The cover image is over 10 MB.");
    if metadata.len() > COVER_LIMIT {
        return Err(too_large);
    }
    // The file may grow after its size was read.
    let mut data = Vec::new();
    file.take(COVER_LIMIT + 1)
        .read_to_end(&mut data)
        .map_err(|_| unreadable())?;
    if data.len() as u64 > COVER_LIMIT {
        return Err(too_large);
    }
    let mime = match image_convert::sniff(&data) {
        Ok(Format::Jpeg) => MimeType::Jpeg,
        Ok(Format::Png) => MimeType::Png,
        _ => return Err(WriteError::Value("The cover must be a JPEG or PNG image.")),
    };
    // Decoded whole by the converter's decoder, which refuses an image whose pixels do not
    // all decode, such as a JPEG cut short, which the JPEG decoder would fill in.
    let decoded = match image_convert::decode(&data) {
        Ok(decoded) => decoded,
        Err(ImageError::TooLarge { .. }) => {
            return Err(WriteError::Value(
                "The cover image has too many pixels: it must be at most 100 megapixels.",
            ));
        }
        Err(_) => return Err(unreadable()),
    };
    Ok(CoverImage {
        width: decoded.image.width(),
        height: decoded.image.height(),
        picture: Picture::unchecked(data)
            .pic_type(PictureType::CoverFront)
            .mime_type(mime)
            .build(),
    })
}

/// Vorbis comments with `edit` and `cover` made. Their images are kept out of lofty's
/// generic view, which would work out again the width, height and colour depth each
/// declares, and drop those of an image that is not JPEG or PNG.
fn edited_comments(
    mut comments: VorbisComments,
    edit: &TagEdit,
    cover: &Change<Picture>,
) -> Result<VorbisComments, WriteError> {
    let images = comments.remove_pictures();
    let mut comments = edited(comments, edit, &Change::Keep);
    for (picture, info) in declared(images, cover)? {
        comments
            .insert_picture(picture, Some(info))
            .map_err(|_| WriteError::NotWritten)?;
    }
    Ok(comments)
}

/// Vorbis comment `images`, with what each declares of itself, once `cover` is made.
fn declared(
    images: Vec<(Picture, PictureInformation)>,
    cover: &Change<Picture>,
) -> Result<Vec<(Picture, PictureInformation)>, WriteError> {
    let cover = match cover {
        Change::Keep => Change::Keep,
        Change::Clear => Change::Clear,
        Change::Set(picture) => Change::Set((picture.clone(), information(picture)?)),
    };
    Ok(covered(images, &cover, |(picture, _)| picture))
}

/// The width, height and colour depth of the new cover, as Vorbis comments and FLAC declare
/// them.
fn information(picture: &Picture) -> Result<PictureInformation, WriteError> {
    let mut info = PictureInformation::from_picture(picture).map_err(|_| WriteError::NotWritten)?;
    // lofty counts four channels for a PNG of grey with alpha, which has two: its colour type,
    // after the signature and the IHDR chunk's length, name, width and height, is 4.
    let data = picture.data();
    if data.starts_with(b"\x89PNG") && data.get(25) == Some(&4) {
        info.color_depth = u32::from(data[24]) * 2;
    }
    // lofty reads the header of baseline and progressive JPEGs only, and declares nothing
    // for others, such as extended sequential ones; the image decoder reads them all.
    if info.width == 0 || info.height == 0 {
        use image::ImageDecoder;
        let decoder = image::ImageReader::new(std::io::Cursor::new(data))
            .with_guessed_format()
            .ok()
            .and_then(|reader| reader.into_decoder().ok())
            .ok_or(WriteError::NotWritten)?;
        let (width, height) = decoder.dimensions();
        info = PictureInformation {
            width,
            height,
            color_depth: u32::from(decoder.color_type().bits_per_pixel()),
            num_colors: 0,
        };
    }
    Ok(info)
}

/// The cover art items of `tag`, an MP3's APE tag, once `cover` is made, as for other tags:
/// lofty's generic view leaves them out. A tag without cover art does not get one, so an
/// MP3 has its cover in ID3v2 alone.
fn ape_covered(tag: &mut ApeTag, cover: &Change<Picture>) {
    let art: Vec<String> = (&*tag)
        .into_iter()
        .filter(|item| item.key().to_ascii_lowercase().starts_with("cover art ("))
        .map(|item| item.key().to_owned())
        .collect();
    match cover {
        Change::Keep => {}
        Change::Clear => art.iter().for_each(|key| tag.remove(key)),
        Change::Set(picture) => {
            let front = PictureType::CoverFront
                .as_ape_key()
                .unwrap_or("Cover Art (Front)");
            let Some(shown) = art
                .iter()
                .find(|key| key.eq_ignore_ascii_case(front))
                .or_else(|| art.first())
            else {
                return;
            };
            tag.remove(shown);
            if let Ok(item) =
                ApeItem::new(front.to_owned(), ItemValue::Binary(picture.as_ape_bytes()))
            {
                tag.insert(item);
            }
        }
    }
}

/// `pictures` once `cover` is made, in the order readers list them. Setting the cover puts it
/// first, in place of what the reader shows as the cover: every front cover, or the first
/// image when none is marked as the front. Clearing it removes them all.
fn covered<P>(mut pictures: Vec<P>, cover: &Change<P>, picture: impl Fn(&P) -> &Picture) -> Vec<P>
where
    P: Clone,
{
    match cover {
        Change::Keep => pictures,
        Change::Clear => Vec::new(),
        Change::Set(new) => {
            let front = |old: &P| picture(old).pic_type() == PictureType::CoverFront;
            if pictures.iter().any(front) {
                pictures.retain(|old| !front(old));
            } else if !pictures.is_empty() {
                pictures.remove(0);
            }
            pictures.insert(0, new.clone());
            pictures
        }
    }
}

fn read<E: std::error::Error + 'static>(error: E) -> WriteError {
    WriteError::Read(if caused_by_allocation(&error) {
        TagError::TooLarge
    } else {
        TagError::Unreadable
    })
}

fn written<E>(result: Result<(), E>) -> Result<(), WriteError> {
    result.map_err(|_| WriteError::NotWritten)
}

fn rewind(file: &mut File) -> Result<(), WriteError> {
    file.rewind().map_err(|_| WriteError::NotWritten)
}

/// Options to save with: lofty finds the file's parts again when saving, as the reader did.
fn saving(options: ParseOptions) -> WriteOptions {
    WriteOptions::new().parse_options(options)
}

/// The comment ID3v1.1 holds, beside a track number.
const ID3V1_SHORT_COMMENT: usize = 28;

/// Puts `comment` back in full into the ID3v1 tag at the end of `file`, which lofty wrote with
/// its first 28 characters and no track number.
fn restore_comment(file: &mut File, comment: &str) -> Result<(), WriteError> {
    // "TAG", title, artist, album and year come before the comment's 30 bytes; the genre after.
    const COMMENT: std::ops::Range<usize> = 97..127;
    let mut tag = [0u8; 128];
    file.seek(SeekFrom::End(-128))
        .and_then(|_| file.read_exact(&mut tag))
        .map_err(|_| WriteError::NotWritten)?;
    // ID3v1 text is Latin-1, one byte a character, as lofty read it.
    let bytes: Vec<u8> = comment
        .chars()
        .map(|c| u8::try_from(u32::from(c)).map_err(|_| WriteError::NotWritten))
        .collect::<Result<_, _>>()?;
    let written = &tag[COMMENT];
    if &tag[..3] != b"TAG"
        || bytes.len() > COMMENT.len()
        || written[..ID3V1_SHORT_COMMENT] != bytes[..ID3V1_SHORT_COMMENT]
        || written[ID3V1_SHORT_COMMENT..] != [0, 0]
    {
        return Err(WriteError::NotWritten);
    }
    let mut full = [0u8; 30];
    full[..bytes.len()].copy_from_slice(&bytes);
    file.seek(SeekFrom::End(COMMENT.start as i64 - 128))
        .and_then(|_| file.write_all(&full))
        .map_err(|_| WriteError::NotWritten)
}

/// Checks that `file` is whole Ogg pages of one stream, each with at least one segment, back
/// to back to its end. lofty copies the pages after the tags only as far as it can read them,
/// saying nothing of the rest, and numbers them all as one stream. Leaves `file` at its start.
fn check_pages(file: &mut File) -> Result<(), WriteError> {
    let damaged = || WriteError::Read(TagError::Unreadable);
    let length = file.metadata().map_err(|_| damaged())?.len();
    rewind(file)?;
    let mut pages = BufReader::new(&mut *file);
    let mut at = 0u64;
    let mut stream = None;
    while at < length {
        // "OggS" and version 0, then the type, position, stream, sequence number, checksum
        // and the number of segments, whose sizes follow.
        let mut header = [0u8; 27];
        pages.read_exact(&mut header).map_err(|_| damaged())?;
        // lofty's page reader refuses a page with no segments, and copies nothing after it.
        if header[..5] != *b"OggS\0" || header[26] == 0 {
            return Err(damaged());
        }
        let serial = u32::from_le_bytes([header[14], header[15], header[16], header[17]]);
        if *stream.get_or_insert(serial) != serial {
            return Err(WriteError::OggStreams);
        }
        let mut segments = vec![0u8; usize::from(header[26])];
        pages.read_exact(&mut segments).map_err(|_| damaged())?;
        let body: u64 = segments.iter().map(|&size| u64::from(size)).sum();
        at += 27 + segments.len() as u64 + body;
        if at > length {
            return Err(damaged());
        }
        let body = i64::try_from(body).map_err(|_| damaged())?;
        pages.seek_relative(body).map_err(|_| damaged())?;
    }
    drop(pages);
    rewind(file)
}

/// `id3v2` with each field it does not set taken from the first of `older` that sets it, in
/// the order given, and the pictures of the first that has any if it has none: what the
/// reader shows for the file.
fn filled_in(id3v2: Id3v2Tag, older: &[Tag]) -> Id3v2Tag {
    let (rest, mut generic) = id3v2.split_tag();
    let set = |text: Option<&str>| text.is_some_and(|text| !text.trim().is_empty());
    for key in TEXT_KEYS {
        if set(generic.get_string(key)) {
            continue;
        }
        if let Some(text) = older
            .iter()
            .filter_map(|tag| tag.get_string(key))
            .map(str::trim)
            .find(|text| !text.is_empty())
        {
            generic.insert_text(key, text.to_owned());
        }
    }
    if generic.track().is_none()
        && let Some(track) = older.iter().find_map(Accessor::track)
    {
        generic.set_track(track);
    }
    if generic.track_total().is_none()
        && let Some(total) = older.iter().find_map(Accessor::track_total)
    {
        generic.set_track_total(total);
    }
    if generic.date().is_none_or(|date| date.year == 0)
        && let Some(date) = older
            .iter()
            .filter_map(Accessor::date)
            .find(|date| date.year > 0)
    {
        generic.set_date(date);
    }
    if generic.pictures().is_empty()
        && let Some(tag) = older.iter().find(|tag| !tag.pictures().is_empty())
    {
        for picture in tag.pictures() {
            generic.push_picture(picture.clone());
        }
    }
    rest.merge_tag(generic)
}

/// `tag` with `edit` and `cover` made through lofty's generic view, keeping what that view
/// does not cover. A field the edit keeps is not touched.
fn edited<T>(tag: T, edit: &TagEdit, cover: &Change<Picture>) -> T
where
    T: SplitTag,
    T::Remainder: MergeTag<Merged = T>,
{
    let (rest, mut generic) = tag.split_tag();
    for (key, change) in TEXT_KEYS.into_iter().zip(edit.texts()) {
        match change {
            Change::Keep => {}
            Change::Clear => generic.remove_key(key),
            Change::Set(text) => match text.trim() {
                "" => generic.remove_key(key),
                text => {
                    generic.insert_text(key, text.to_owned());
                }
            },
        }
    }
    match edit.track {
        Change::Keep => {}
        Change::Clear => {
            generic.remove_track();
            generic.remove_track_total();
        }
        Change::Set(track) => generic.set_track(track),
    }
    match edit.year {
        Change::Keep => {}
        Change::Clear => generic.remove_date(),
        Change::Set(year) => {
            if generic.date().map(|date| date.year) != Some(year) {
                generic.set_date(Timestamp {
                    year,
                    ..Timestamp::default()
                });
            }
        }
    }
    if !matches!(cover, Change::Keep) {
        let mut pictures = Vec::new();
        while !generic.pictures().is_empty() {
            pictures.push(generic.remove_picture(0));
        }
        for picture in covered(pictures, cover, |picture| picture) {
            generic.push_picture(picture);
        }
    }
    rest.merge_tag(generic)
}

#[cfg(test)]
mod tests;
