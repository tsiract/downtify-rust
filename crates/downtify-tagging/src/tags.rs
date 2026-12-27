//! Writing a downloaded file's metadata frames (`RULE-15`, `RES-03`).
//!
//! The frames depend on the output container: ID3v2 for MP3, the iTunes
//! `ilst` atoms for M4A/MP4/AAC, and Vorbis comments for FLAC/Ogg/Opus. The
//! same logical field is therefore written under a different key per
//! container, which `lofty`'s [`ItemKey`] mapping handles for us.
//!
//! Two things are never written: a MusicBrainz *id* (the release type is
//! written under the MusicBrainz Album Type name the taggers use, which is a
//! classification, not an id), and ID3v2.3 (its lack of a UTF-8 encoding
//! corrupts the tail of a frame, so we always save v2.4).
//!
//! Ports `downloader.py`'s `embed_metadata`/`_tag_mp3`/`_tag_mp4`/
//! `_tag_flac`/`_apply_vorbis_comments`/`embed_lyrics` and
//! `compilation.py`'s `write_album_artist_tags`.

use std::fs::OpenOptions;
use std::path::Path;

use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::{BoundTaggedFile, TaggedFileExt};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::tag::{ItemKey, ItemValue, Tag, TagItem, TagType};

use crate::advisory::ADVISORY_EXPLICIT;
use crate::error::{Result, TaggingError};

use downtify_sources::song::Song;

/// The metadata a downloaded file is written with. Every field is optional
/// in the sense that a blank one is simply not written, exactly as the
/// downloader leaves it out.
#[derive(Debug, Clone, Default)]
pub struct TagFields {
    /// The track title. Always written, even when blank.
    pub title: String,
    /// The credited artists, one entry each.
    pub artists: Vec<String>,
    /// The album artist (the source's, else the first artist).
    pub album_artist: Option<String>,
    /// The album title.
    pub album: String,
    /// The recording date, `YYYY-MM-DD` or a bare year.
    pub recording_date: String,
    /// The genre.
    pub genre: String,
    /// YouTube Music's release classification (`album`/`single`/`ep`),
    /// lower-cased; written under the MusicBrainz Album Type name.
    pub release_type: String,
    /// The explicit flag, written as the iTunes advisory mark.
    pub explicit: bool,
    /// The compilation flag.
    pub compilation: bool,
    /// The track's position on its album, when known.
    pub track_number: Option<i64>,
    /// The album's track count, when known.
    pub album_track_total: Option<i64>,
    /// The cover image bytes (JPEG or PNG), embedded when present.
    pub cover: Option<Vec<u8>>,
}

impl TagFields {
    /// The fields a song is written with, with `cover` embedded when present.
    ///
    /// Ports `downloader.tag_fields`: the download and the library upgrade tag
    /// a file the same way, so both build the fields here.
    pub fn from_song(song: &Song, cover: Option<Vec<u8>>) -> Self {
        let (track_number, album_track_total) = crate::naming::album_track_index(song);
        TagFields {
            title: song.name.clone(),
            artists: song.artists.clone(),
            album_artist: crate::naming::album_artist_for_tags(song),
            album: song.album_name.clone(),
            recording_date: crate::naming::recording_date(song),
            genre: song.genre.clone().unwrap_or_default(),
            release_type: crate::naming::release_type_for_tags(song),
            explicit: song.explicit,
            compilation: song.compilation.unwrap_or(false),
            track_number,
            album_track_total,
            cover,
        }
    }
}

/// The tag container a file's extension maps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Container {
    /// MP3: ID3v2 tags.
    Id3,
    /// M4A/MP4/AAC: the iTunes `ilst` atoms.
    Mp4,
    /// FLAC/Ogg/Opus: Vorbis comments.
    Vorbis,
}

impl Container {
    fn for_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "mp3" => Some(Self::Id3),
            "m4a" | "mp4" | "aac" => Some(Self::Mp4),
            "flac" | "ogg" | "oga" | "opus" => Some(Self::Vorbis),
            _ => None,
        }
    }

    fn tag_type(self) -> TagType {
        match self {
            Self::Id3 => TagType::Id3v2,
            Self::Mp4 => TagType::Mp4Ilst,
            Self::Vorbis => TagType::VorbisComments,
        }
    }
}

/// ID3v2.4 by default: v2.3 has no UTF-8 text encoding, so saving frames
/// created as UTF-8 forces a transcode to UTF-16 that corrupts the frame.
fn write_options() -> WriteOptions {
    let mut options = WriteOptions::default();
    options.use_id3v23(false);
    options
}

/// Open `path` for reading and writing, hand its tag to `edit`, then save.
/// A file that is missing or whose extension isn't a known container is left
/// untouched.
///
/// `BoundTaggedFile` is the save-capable handle: unlike `TaggedFile` it writes
/// through the read+write `File` it was read from, and reflects removals.
pub(crate) fn edit_tags<F>(path: &Path, edit: F) -> Result<()>
where
    F: FnOnce(&mut Tag, Container) -> Result<()>,
{
    if !path.exists() {
        return Ok(());
    }
    let Some(container) = Container::for_path(path) else {
        return Ok(());
    };
    let tag_type = container.tag_type();
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|error| TaggingError::io(path, error))?;
    let mut bound = BoundTaggedFile::read_from(file, ParseOptions::new())
        .map_err(|error| TaggingError::tag(path, error))?;
    if bound.tag(tag_type).is_none() {
        bound.insert_tag(Tag::new(tag_type));
    }
    let tag = bound.tag_mut(tag_type).ok_or_else(|| {
        TaggingError::message(format!("no {tag_type:?} tag could be created for {path:?}"))
    })?;
    edit(tag, container)?;
    bound
        .save(write_options())
        .map_err(|error| TaggingError::tag(path, error))
}

/// Write `fields` into `path`, leaving every other frame as it was.
pub fn embed_metadata(path: &Path, fields: &TagFields) -> Result<()> {
    edit_tags(path, |tag, container| {
        apply_metadata(tag, fields, container);
        Ok(())
    })
}

/// Set the file's album-artist tag (removed when blank) and add or remove
/// its compilation flag. Only those two tags change. Ports
/// `compilation.write_album_artist_tags`.
pub fn write_album_artist_tags(path: &Path, album_artist: &str, compilation: bool) -> Result<()> {
    edit_tags(path, |tag, _container| {
        tag.remove_key(&ItemKey::AlbumArtist);
        tag.remove_key(&ItemKey::FlagCompilation);
        if !album_artist.is_empty() {
            tag.insert_unchecked(TagItem::new(
                ItemKey::AlbumArtist,
                ItemValue::Text(album_artist.to_string()),
            ));
        }
        if compilation {
            tag.insert_unchecked(TagItem::new(
                ItemKey::FlagCompilation,
                ItemValue::Text("1".to_string()),
            ));
        }
        Ok(())
    })
}

/// Write `text` as the file's lyrics tag: an ID3v2 `USLT` frame (MP3), the
/// MP4 `©lyr` atom or the Vorbis `LYRICS` comment. Ports
/// `lyrics._embed_lyrics_text`.
pub fn embed_lyrics_text(path: &Path, text: &str) -> Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    edit_tags(path, |tag, _container| {
        tag.remove_key(&ItemKey::Lyrics);
        tag.insert_unchecked(TagItem::new(
            ItemKey::Lyrics,
            ItemValue::Text(text.to_string()),
        ));
        Ok(())
    })
}

/// `copy_tags`: put every tag of `source` on `target` — both the same
/// container — replacing whatever `target` had (pictures included). Ports
/// `audio_replace.copy_tags`/`_copy_all_tags`.
///
/// The Python original also removes `target`'s ReplayGain track gain (it
/// measured `source`'s audio, not `target`'s); this port leaves any existing
/// gain alone, since the ReplayGain tags are written only by the opt-in
/// loudness step and never read back here.
pub fn copy_tags(source: &Path, target: &Path) -> Result<()> {
    if !source.is_file() || !target.is_file() {
        return Ok(());
    }
    let Ok(tagged) = lofty::read_from_path(source) else {
        return Ok(());
    };
    let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) else {
        return Ok(());
    };
    let items: Vec<TagItem> = tag.items().cloned().collect();
    let pictures: Vec<Picture> = tag.pictures().to_vec();
    edit_tags(target, |target_tag, _container| {
        // Replace whatever the target arrived with: `target.delete()` then
        // copy every frame and picture of the source over.
        target_tag.retain(|_| false);
        while !target_tag.pictures().is_empty() {
            target_tag.remove_picture(0);
        }
        for item in &items {
            target_tag.insert_unchecked(item.clone());
        }
        for picture in &pictures {
            target_tag.push_picture(picture.clone());
        }
        Ok(())
    })
}

/// Apply every field to an in-memory tag, per container.
fn apply_metadata(tag: &mut Tag, fields: &TagFields, container: Container) {
    // The title frame is always written, like the source's TIT2/©nam/title.
    set_single(tag, ItemKey::TrackTitle, &fields.title);

    if !fields.artists.is_empty() {
        if container == Container::Id3 {
            // One TPE1 value joined with "; ", plus one ARTISTS entry per
            // artist so a reader never splits "Earth, Wind & Fire".
            set_single(tag, ItemKey::TrackArtist, &fields.artists.join("; "));
        } else {
            set_many(tag, ItemKey::TrackArtist, &fields.artists);
        }
        set_many(tag, ItemKey::TrackArtists, &fields.artists);
    }

    if let Some(album_artist) = fields.album_artist.as_deref()
        && !album_artist.is_empty()
    {
        set_single(tag, ItemKey::AlbumArtist, album_artist);
    }

    if fields.compilation {
        set_single(tag, ItemKey::FlagCompilation, "1");
    }

    if !fields.album.is_empty() {
        set_single(tag, ItemKey::AlbumTitle, &fields.album);
    }

    if let Some(track_number) = fields.track_number {
        // Track number and total are stored together per container: TRCK
        // "n/total" (ID3), the trkn pair (MP4) and TRACKNUMBER/TRACKTOTAL
        // (Vorbis). lofty combines the two keys for the pair containers.
        set_single(tag, ItemKey::TrackNumber, &track_number.to_string());
        if let Some(total) = fields.album_track_total {
            set_single(tag, ItemKey::TrackTotal, &total.to_string());
        }
        // Downtify never handles multi-disc releases, so the disc is always
        // "1" - written because a missing disc tag read as 0 breaks matching
        // against the same recording tagged elsewhere.
        set_single(tag, ItemKey::DiscNumber, "1");
    }

    if !fields.recording_date.is_empty() {
        set_single(tag, ItemKey::RecordingDate, &fields.recording_date);
    }

    if !fields.genre.is_empty() {
        set_single(tag, ItemKey::Genre, &fields.genre);
    }

    if !fields.release_type.is_empty() {
        set_single(tag, release_type_key(container), &fields.release_type);
    }

    if fields.explicit {
        set_single(tag, explicit_key(container), ADVISORY_EXPLICIT);
    }

    if let Some(cover) = fields.cover.as_deref() {
        // The sources' covers replace any the file arrived with.
        while !tag.pictures().is_empty() {
            tag.remove_picture(0);
        }
        tag.push_picture(cover_picture(cover.to_vec()));
    }
}

/// The key the release type is written under: the MusicBrainz Album Type
/// freeform per container (a classification, never an id).
fn release_type_key(container: Container) -> ItemKey {
    match container {
        Container::Id3 => ItemKey::Unknown("MusicBrainz Album Type".to_string()),
        Container::Mp4 => {
            ItemKey::Unknown("----:com.apple.iTunes:MusicBrainz Album Type".to_string())
        }
        Container::Vorbis => ItemKey::Unknown("RELEASETYPE".to_string()),
    }
}

/// The key the explicit mark is written under. Vorbis has no mapped
/// advisory key, so the downloader's own `ITUNESADVISORY` name is used.
fn explicit_key(container: Container) -> ItemKey {
    match container {
        Container::Vorbis => ItemKey::Unknown("ITUNESADVISORY".to_string()),
        Container::Id3 | Container::Mp4 => ItemKey::ParentalAdvisory,
    }
}

/// A front cover with the mime its bytes actually are (JPEG unless the PNG
/// signature is seen), so every container's picture block reads correctly.
fn cover_picture(data: Vec<u8>) -> Picture {
    let mime = if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        MimeType::Png
    } else {
        MimeType::Jpeg
    };
    Picture::new_unchecked(
        PictureType::CoverFront,
        Some(mime),
        Some("Cover".to_string()),
        data,
    )
}

/// Replace every value of `key` with one `value`. Uses the unchecked insert
/// so an `ItemKey::Unknown` (the freeform MusicBrainz Album Type / Vorbis
/// advisory keys) is accepted; lofty still verifies the key on write.
fn set_single(tag: &mut Tag, key: ItemKey, value: &str) {
    tag.remove_key(&key);
    tag.insert_unchecked(TagItem::new(key, ItemValue::Text(value.to_string())));
}

/// Replace every value of `key` with `values`, one entry each.
fn set_many(tag: &mut Tag, key: ItemKey, values: &[String]) {
    tag.remove_key(&key);
    for value in values {
        tag.push_unchecked(TagItem::new(key.clone(), ItemValue::Text(value.clone())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields() -> TagFields {
        TagFields {
            title: "The Wind".to_string(),
            artists: vec!["Renata".to_string(), "Béranger".to_string()],
            album_artist: Some("Renata".to_string()),
            album: "Winds".to_string(),
            recording_date: "2021-05-04".to_string(),
            genre: "Indie".to_string(),
            release_type: "single".to_string(),
            explicit: true,
            compilation: true,
            track_number: Some(5),
            album_track_total: Some(12),
            cover: None,
        }
    }

    #[test]
    fn id3_joins_the_artists_and_keeps_one_entry_per_artist() {
        let mut tag = Tag::new(TagType::Id3v2);
        apply_metadata(&mut tag, &fields(), Container::Id3);
        assert_eq!(tag.get_string(&ItemKey::TrackTitle), Some("The Wind"));
        assert_eq!(
            tag.get_string(&ItemKey::TrackArtist),
            Some("Renata; Béranger")
        );
        let artists: Vec<&str> = tag.get_strings(&ItemKey::TrackArtists).collect();
        assert_eq!(artists, vec!["Renata", "Béranger"]);
        assert_eq!(tag.get_string(&ItemKey::AlbumArtist), Some("Renata"));
        assert_eq!(tag.get_string(&ItemKey::FlagCompilation), Some("1"));
        assert_eq!(tag.get_string(&ItemKey::TrackNumber), Some("5"));
        assert_eq!(tag.get_string(&ItemKey::TrackTotal), Some("12"));
        assert_eq!(tag.get_string(&ItemKey::DiscNumber), Some("1"));
        assert_eq!(tag.get_string(&ItemKey::Genre), Some("Indie"));
        assert_eq!(tag.get_string(&ItemKey::RecordingDate), Some("2021-05-04"));
        assert_eq!(
            tag.get_string(&ItemKey::Unknown("MusicBrainz Album Type".to_string())),
            Some("single")
        );
        assert_eq!(
            tag.get_string(&ItemKey::ParentalAdvisory),
            Some(ADVISORY_EXPLICIT)
        );
    }

    #[test]
    fn vorbis_uses_its_own_release_type_and_advisory_keys() {
        let mut tag = Tag::new(TagType::VorbisComments);
        apply_metadata(&mut tag, &fields(), Container::Vorbis);
        let artists: Vec<&str> = tag.get_strings(&ItemKey::TrackArtist).collect();
        assert_eq!(artists, vec!["Renata", "Béranger"]);
        assert_eq!(
            tag.get_string(&ItemKey::Unknown("RELEASETYPE".to_string())),
            Some("single")
        );
        assert_eq!(
            tag.get_string(&ItemKey::Unknown("ITUNESADVISORY".to_string())),
            Some(ADVISORY_EXPLICIT)
        );
    }

    #[test]
    fn mp4_keeps_artists_as_a_list_and_uses_the_freeform_release_type() {
        let mut tag = Tag::new(TagType::Mp4Ilst);
        apply_metadata(&mut tag, &fields(), Container::Mp4);
        let artists: Vec<&str> = tag.get_strings(&ItemKey::TrackArtist).collect();
        assert_eq!(artists, vec!["Renata", "Béranger"]);
        assert_eq!(
            tag.get_string(&ItemKey::Unknown(
                "----:com.apple.iTunes:MusicBrainz Album Type".to_string()
            )),
            Some("single")
        );
        assert_eq!(
            tag.get_string(&ItemKey::ParentalAdvisory),
            Some(ADVISORY_EXPLICIT)
        );
    }

    #[test]
    fn blank_optional_fields_are_left_out() {
        let mut tag = Tag::new(TagType::Id3v2);
        let minimal = TagFields {
            title: "Only A Title".to_string(),
            ..TagFields::default()
        };
        apply_metadata(&mut tag, &minimal, Container::Id3);
        assert_eq!(tag.get_string(&ItemKey::TrackTitle), Some("Only A Title"));
        assert!(tag.get_string(&ItemKey::AlbumArtist).is_none());
        assert!(tag.get_string(&ItemKey::TrackNumber).is_none());
        assert!(tag.get_string(&ItemKey::DiscNumber).is_none());
        assert!(tag.get_string(&ItemKey::ParentalAdvisory).is_none());
    }

    #[test]
    fn a_cover_is_marked_with_the_mime_its_bytes_are() {
        let jpeg = cover_picture(vec![0xFF, 0xD8, 0xFF, 0xE0]);
        assert_eq!(jpeg.mime_type(), Some(&MimeType::Jpeg));
        let png = cover_picture(vec![0x89, b'P', b'N', b'G', 0x0D]);
        assert_eq!(png.mime_type(), Some(&MimeType::Png));
        assert_eq!(jpeg.pic_type(), PictureType::CoverFront);
    }
}
