//! Writing a music file's tags (#133). [`edit`] changes the tags of a copy the caller has
//! made, never the source.
//!
//! Each format's main tag is edited where it stands, so what Convertit does not show, such
//! as lyrics, ReplayGain or chapters, stays as it was, and the audio is not touched. Older
//! tags that only fill in for the main one, such as ID3v1 or APE in an MP3, are folded into
//! it and removed. Left in place, a field cleared in the main tag would still show from
//! them, and ID3v1 cannot hold text such as Arabic.

use std::fs::{File, OpenOptions};
use std::io::{Seek, Write};
use std::path::Path;

use lofty::config::WriteOptions;
use lofty::file::AudioFile;
use lofty::flac::FlacFile;
use lofty::id3::v2::Id3v2Version;
use lofty::mp4::Mp4File;
use lofty::mpeg::MpegFile;
use lofty::ogg::{OggPictureStorage, OpusFile, VorbisFile};
use lofty::tag::items::Timestamp;
use lofty::tag::{Accessor, ItemKey, MergeTag, SplitTag, Tag, TagType};
use serde::Deserialize;

use super::{AudioFormat, TagError, caused_by_allocation, check_format};

/// The longest text a field may be set to, in characters.
pub const TEXT_LIMIT: usize = 1000;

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
/// of many files and leave each one's title alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TagEdit {
    pub title: Change<String>,
    pub artist: Change<String>,
    pub album: Change<String>,
    pub album_artist: Change<String>,
    /// From 1. Clearing it clears the track total too.
    pub track: Change<u32>,
    /// From 1 to 9999. Setting it replaces a full date with the year alone, unless the
    /// year is the same.
    pub year: Change<u16>,
    pub genre: Change<String>,
}

/// Why an edit could not be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteError {
    /// The copy's tags could not be read.
    Read(TagError),
    /// A value the edit asks for cannot be stored.
    Value(&'static str),
    /// The tags could not be written into the copy.
    NotWritten,
}

impl WriteError {
    pub fn message(&self) -> &'static str {
        match self {
            Self::Read(error) => error.message(),
            Self::Value(message) => message,
            Self::NotWritten => "The tags could not be written into the copy.",
        }
    }
}

impl TagEdit {
    /// Checks the values before anything is written.
    pub fn check(&self) -> Result<(), WriteError> {
        for field in [
            &self.title,
            &self.artist,
            &self.album,
            &self.album_artist,
            &self.genre,
        ] {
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
        if self.track == Change::Set(0) {
            return Err(WriteError::Value("The track number starts at 1."));
        }
        if matches!(self.year, Change::Set(year) if !(1..=9999).contains(&year)) {
            return Err(WriteError::Value("The year must be from 1 to 9999."));
        }
        Ok(())
    }
}

/// Makes `edit` in the tags of the music file at `copy`, which must hold `format`. The file
/// is changed in place, so `copy` is the caller's copy, never the source.
pub fn edit(copy: &Path, format: AudioFormat, edit: &TagEdit) -> Result<(), WriteError> {
    edit.check()?;
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(copy)
        .map_err(|_| WriteError::Read(TagError::Unreadable))?;
    let (found, options) = check_format(&mut file, format).map_err(WriteError::Read)?;
    match found {
        AudioFormat::Mp3 => {
            let mut mp3 = MpegFile::read_from(&mut file, options).map_err(read)?;
            let old: Vec<Tag> = [
                mp3.remove_id3v1().map(Tag::from),
                mp3.remove_lyrics3().map(Tag::from),
                mp3.remove_lyrics3v2().map(Tag::from),
                mp3.remove_ape().map(Tag::from),
            ]
            .into_iter()
            .flatten()
            .collect();
            let id3v2 = mp3.remove_id3v2().unwrap_or_default();
            // An ID3v2.3 tag stays 2.3, for older players.
            let v23 = id3v2.original_version() == Id3v2Version::V3;
            mp3.set_id3v2(edited(id3v2, edit, &old, false));
            for tag in &old {
                rewind(&mut file)?;
                written(tag.tag_type().remove_from(&mut file, WriteOptions::new()))?;
            }
            rewind(&mut file)?;
            written(mp3.save_to(&mut file, WriteOptions::new().use_id3v23(v23)))?;
        }
        AudioFormat::M4a => {
            let mut m4a = Mp4File::read_from(&mut file, options).map_err(read)?;
            let ilst = m4a.remove_ilst().unwrap_or_default();
            m4a.set_ilst(edited(ilst, edit, &[], false));
            rewind(&mut file)?;
            written(m4a.save_to(&mut file, WriteOptions::new()))?;
        }
        AudioFormat::Flac => {
            let mut flac = FlacFile::read_from(&mut file, options).map_err(read)?;
            // ID3v2 in a FLAC file is against its specification; what it says moves into
            // the Vorbis comments.
            let old: Vec<Tag> = flac.remove_id3v2().map(Tag::from).into_iter().collect();
            let has_pictures = !flac.pictures().is_empty();
            let comments = flac.remove_vorbis_comments().unwrap_or_default();
            flac.set_vorbis_comments(edited(comments, edit, &old, has_pictures));
            if !old.is_empty() {
                rewind(&mut file)?;
                written(TagType::Id3v2.remove_from(&mut file, WriteOptions::new()))?;
            }
            rewind(&mut file)?;
            written(flac.save_to(&mut file, WriteOptions::new()))?;
        }
        AudioFormat::OggVorbis => {
            let mut ogg = VorbisFile::read_from(&mut file, options).map_err(read)?;
            let comments = std::mem::take(ogg.vorbis_comments_mut());
            *ogg.vorbis_comments_mut() = edited(comments, edit, &[], false);
            rewind(&mut file)?;
            written(ogg.save_to(&mut file, WriteOptions::new()))?;
        }
        AudioFormat::Opus => {
            let mut opus = OpusFile::read_from(&mut file, options).map_err(read)?;
            let comments = std::mem::take(opus.vorbis_comments_mut());
            *opus.vorbis_comments_mut() = edited(comments, edit, &[], false);
            rewind(&mut file)?;
            written(opus.save_to(&mut file, WriteOptions::new()))?;
        }
    }
    file.flush()
        .and_then(|()| file.sync_all())
        .map_err(|_| WriteError::NotWritten)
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

/// `tag` with `edit` made through lofty's generic view, keeping what that view does not
/// cover. A field kept that `tag` lacks is filled from `old`, the tags being folded in.
fn edited<T>(tag: T, edit: &TagEdit, old: &[Tag], has_pictures: bool) -> T
where
    T: SplitTag,
    T::Remainder: MergeTag<Merged = T>,
{
    let (rest, mut generic) = tag.split_tag();
    for (key, change) in [
        (ItemKey::TrackTitle, &edit.title),
        (ItemKey::TrackArtist, &edit.artist),
        (ItemKey::AlbumTitle, &edit.album),
        (ItemKey::AlbumArtist, &edit.album_artist),
        (ItemKey::Genre, &edit.genre),
    ] {
        match change {
            Change::Keep => {
                if generic.get_string(key).is_none()
                    && let Some(text) = old.iter().find_map(|tag| tag.get_string(key))
                {
                    generic.insert_text(key, text.to_owned());
                }
            }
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
        Change::Keep => {
            if generic.track().is_none() {
                if let Some(track) = old.iter().find_map(Accessor::track) {
                    generic.set_track(track);
                }
                if let Some(total) = old.iter().find_map(Accessor::track_total) {
                    generic.set_track_total(total);
                }
            }
        }
        Change::Clear => {
            generic.remove_track();
            generic.remove_track_total();
        }
        Change::Set(track) => generic.set_track(track),
    }
    let year = |tag: &Tag| tag.date().map(|date| date.year).filter(|year| *year > 0);
    let only = |year: u16| Timestamp {
        year,
        ..Timestamp::default()
    };
    match edit.year {
        Change::Keep => {
            if year(&generic).is_none()
                && let Some(found) = old.iter().find_map(year)
            {
                generic.set_date(only(found));
            }
        }
        Change::Clear => generic.remove_date(),
        Change::Set(set) => {
            if year(&generic) != Some(set) {
                generic.set_date(only(set));
            }
        }
    }
    if !has_pictures
        && generic.pictures().is_empty()
        && let Some(tag) = old.iter().find(|tag| !tag.pictures().is_empty())
    {
        for picture in tag.pictures() {
            generic.push_picture(picture.clone());
        }
    }
    rest.merge_tag(generic)
}

#[cfg(test)]
mod tests;
