//! Parse library-export CSV files (Soundiiz, TuneMyMusic, Exportify, …) into
//! song rows the download pipeline can resolve (`API-05-03`).
//!
//! These tools all export "one row per track" CSVs, but name the columns
//! differently for the same data (Exportify's `Track Name` / `Artist Name(s)`
//! vs. a plain `Title` / `Artist`). Rather than hard-coding one tool's schema,
//! headers are matched case-insensitively against a set of known aliases, so
//! the same importer works across exporters without the user renaming columns.
//!
//! Title and artist are required. Album is copied onto `album_name` when the
//! CSV has a recognizable album column. Other columns some exporters include
//! (ISRC, a Spotify track URI, duration) are ignored. Each row still goes
//! through the same YouTube Music matching a free-text search does today.
//!
//! Ports `downtify/library/csv_import.py`.

use serde_json::{Value, json};

/// The most rows one import may carry: a sanity cap, not a real-world library
/// size limit (`MAX_CSV_ROWS`).
pub const MAX_CSV_ROWS: usize = 5000;

/// Column headers that name the track title (`_TITLE_HEADERS`).
const TITLE_HEADERS: [&str; 8] = [
    "title",
    "track",
    "track title",
    "track name",
    "song",
    "song title",
    "song name",
    "name",
];

/// Column headers that name the artist (`_ARTIST_HEADERS`).
const ARTIST_HEADERS: [&str; 7] = [
    "artist",
    "artists",
    "artist name",
    "artist name(s)",
    "track artist",
    "song artist",
    "performer",
];

/// Column headers that name the album (`_ALBUM_HEADERS`).
const ALBUM_HEADERS: [&str; 5] = [
    "album",
    "album name",
    "album title",
    "release",
    "release name",
];

/// Raised when a CSV can't be parsed into track/artist rows
/// (`LibraryCsvError`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct LibraryCsvError(pub String);

/// Parse `text` (a CSV file's decoded content) into song rows.
///
/// Each row has `name` (track title), `artists` (one or more names), a
/// synthetic `song_id` (`csv:0`, `csv:1`, …) and `album_name` when the CSV has
/// a non-empty album cell. `name`/`artists` are the minimum shape a download
/// needs to resolve a track by search when no direct video/Spotify URL is
/// known; `album_name` is omitted rather than set blank so YouTube Music can
/// still fill it. `song_id` exists because the queue keys every song by it and
/// would otherwise conflate every CSV row of one file into a single entry.
/// Ids restart at `csv:0` on each call; `POST /api/download/csv` re-scopes them
/// with a per-import token before the rows are queued, so two files do not
/// share queue keys.
///
/// Fails when the file has no rows, when its header has no recognizable title
/// and artist column, or when it exceeds [`MAX_CSV_ROWS`] rows.
pub fn parse_library_csv(text: &str) -> Result<Vec<Value>, LibraryCsvError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let sample: String = text.chars().take(4096).collect();
    let delimiter = detect_delimiter(&sample);
    let mut rows = parse_rows(text, delimiter).into_iter();
    let header = rows.next().unwrap_or_default();
    let title_col = find_column(&header, &TITLE_HEADERS);
    let artist_col = find_column(&header, &ARTIST_HEADERS);
    let album_col = find_column(&header, &ALBUM_HEADERS);
    let (Some(title_col), Some(artist_col)) = (title_col, artist_col) else {
        let found = if header.is_empty() {
            "(none)".to_string()
        } else {
            header
                .iter()
                .map(|name| name.trim())
                .collect::<Vec<_>>()
                .join(", ")
        };
        return Err(LibraryCsvError(format!(
            "Could not find title/artist columns in the CSV. Columns found: {found}"
        )));
    };

    let mut songs: Vec<Value> = Vec::new();
    for row in rows {
        if songs.len() >= MAX_CSV_ROWS {
            return Err(LibraryCsvError(format!(
                "CSV has more than {MAX_CSV_ROWS} rows; split it into smaller \
                 files and import them separately."
            )));
        }
        let title = cell(&row, title_col);
        let artist_field = cell(&row, artist_col);
        if title.is_empty() || artist_field.is_empty() {
            continue;
        }
        let artists: Vec<&str> = artist_field
            .split([',', ';'])
            .map(str::trim)
            .filter(|artist| !artist.is_empty())
            .collect();
        if artists.is_empty() {
            continue;
        }
        let mut song = json!({
            "song_id": format!("csv:{}", songs.len()),
            "name": title,
            "artists": artists,
        });
        if let Some(album_col) = album_col {
            let album = cell(&row, album_col);
            if !album.is_empty() {
                song["album_name"] = Value::String(album);
            }
        }
        songs.push(song);
    }

    if songs.is_empty() {
        return Err(LibraryCsvError(
            "No track/artist rows found in the CSV.".to_string(),
        ));
    }
    Ok(songs)
}

/// The trimmed cell `row[index]`, or `""` when the row is shorter.
fn cell(row: &[String], index: usize) -> String {
    row.get(index)
        .map(|value| value.trim().to_string())
        .unwrap_or_default()
}

/// The index of the first header matching one of `aliases` (case-insensitive),
/// like `_find_column`.
fn find_column(fieldnames: &[String], aliases: &[&str]) -> Option<usize> {
    fieldnames.iter().position(|name| {
        !name.trim().is_empty() && aliases.contains(&name.trim().to_lowercase().as_str())
    })
}

/// The delimiter of a CSV sample: whichever of `,`, `;` or tab is most common
/// on its first line (defaulting to a comma), like `csv.Sniffer`.
fn detect_delimiter(sample: &str) -> char {
    let line = sample.lines().next().unwrap_or("");
    let mut best = (',', 0usize);
    for candidate in [',', ';', '\t'] {
        let count = line.matches(candidate).count();
        if count > best.1 {
            best = (candidate, count);
        }
    }
    best.0
}

/// Split `text` into rows of fields, honoring RFC-4180 double-quoted fields
/// (a doubled `""` inside a quoted field is one literal quote). A trailing
/// newline produces no empty final row.
fn parse_rows(text: &str, delimiter: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if in_quotes {
            if character == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(character);
            }
        } else if character == '"' {
            in_quotes = true;
        } else if character == delimiter {
            row.push(std::mem::take(&mut field));
        } else if character == '\n' {
            row.push(std::mem::take(&mut field));
            rows.push(std::mem::take(&mut row));
        } else if character != '\r' {
            field.push(character);
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exportify_file_becomes_song_rows() {
        let csv = "Track Name,Artist Name(s),Album Name\n\
                   Yellow,Coldplay,Parachutes\n\
                   \"Fix You\",Coldplay,\"X&Y\"\n";
        let songs = parse_library_csv(csv).unwrap();
        assert_eq!(songs.len(), 2);
        assert_eq!(songs[0]["song_id"], "csv:0");
        assert_eq!(songs[0]["name"], "Yellow");
        assert_eq!(songs[0]["artists"], json!(["Coldplay"]));
        assert_eq!(songs[0]["album_name"], "Parachutes");
        assert_eq!(songs[1]["name"], "Fix You");
        assert_eq!(songs[1]["album_name"], "X&Y");
    }

    #[test]
    fn artist_names_are_split_on_commas_and_semicolons() {
        let csv = "Title,Artist\nSong,\"A, B; C\"\n";
        let songs = parse_library_csv(csv).unwrap();
        assert_eq!(songs[0]["artists"], json!(["A", "B", "C"]));
    }

    #[test]
    fn a_different_delimiter_and_bom_are_handled() {
        let csv = "\u{feff}Title;Artist\nSong;Band\n";
        let songs = parse_library_csv(csv).unwrap();
        assert_eq!(songs[0]["name"], "Song");
        assert_eq!(songs[0]["artists"], json!(["Band"]));
    }

    #[test]
    fn an_album_column_is_optional() {
        let csv = "Title,Artist\nSong,Band\n";
        let songs = parse_library_csv(csv).unwrap();
        assert!(songs[0].get("album_name").is_none());
    }

    #[test]
    fn rows_without_a_title_or_artist_are_skipped() {
        let csv = "Title,Artist\n, Band\nSong,\nOk,Band\n";
        let songs = parse_library_csv(csv).unwrap();
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0]["name"], "Ok");
        assert_eq!(songs[0]["song_id"], "csv:0");
    }

    #[test]
    fn a_header_without_title_or_artist_is_refused() {
        let csv = "Foo,Bar\n1,2\n";
        let err = parse_library_csv(csv).unwrap_err();
        assert!(err.to_string().contains("Could not find title/artist"));
    }

    #[test]
    fn a_file_with_no_rows_is_refused() {
        let csv = "Title,Artist\n";
        let err = parse_library_csv(csv).unwrap_err();
        assert_eq!(err.to_string(), "No track/artist rows found in the CSV.");
    }

    #[test]
    fn more_than_the_cap_is_refused() {
        let mut csv = String::from("Title,Artist\n");
        for index in 0..(MAX_CSV_ROWS + 1) {
            csv.push_str(&format!("Song {index},Band\n"));
        }
        let err = parse_library_csv(&csv).unwrap_err();
        assert!(err.to_string().contains("more than 5000 rows"));
    }
}
