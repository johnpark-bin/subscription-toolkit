//! Spotify 계정 데이터 내보내기(`YourLibrary.json`, `Playlist*.json`) 파서.
//!
//! 디렉터리 또는 ZIP 파일에서 좋아요 곡과 플레이리스트를 읽어
//! [`LibrarySnapshot`](crate::music::LibrarySnapshot)으로 정규화한다.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use zip::ZipArchive;

use crate::error::AppError;
use crate::music::{LibrarySnapshot, Playlist, Service, Track, TrackKey, TrackKind};

/// 단일 내보내기 JSON 파일 최대 허용 크기(128MB).
pub const MAX_EXPORT_FILE_BYTES: u64 = 128 * 1024 * 1024;

/// 디렉터리 탐색 최대 깊이.
const MAX_DEPTH: usize = 6;

#[derive(Debug, Default, Deserialize)]
struct RawYourLibrary {
    #[serde(default)]
    tracks: Vec<RawLibraryTrack>,
}

#[derive(Debug, Deserialize)]
struct RawLibraryTrack {
    artist: Option<String>,
    album: Option<String>,
    track: Option<String>,
    uri: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct RawPlaylistsFile {
    #[serde(default)]
    playlists: Vec<RawPlaylist>,
}

#[derive(Debug, Deserialize)]
struct RawPlaylist {
    name: Option<String>,
    description: Option<String>,
    #[serde(default)]
    items: Vec<RawPlaylistItem>,
}

#[derive(Debug, Deserialize)]
struct RawPlaylistItem {
    track: Option<RawPlaylistTrack>,
    episode: Option<serde_json::Value>,
    audiobook: Option<serde_json::Value>,
    #[serde(rename = "localTrack")]
    local_track: Option<serde_json::Value>,
    #[serde(rename = "addedDate")]
    added_date: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawPlaylistTrack {
    #[serde(rename = "trackName")]
    track_name: Option<String>,
    #[serde(rename = "artistName")]
    artist_name: Option<String>,
    #[serde(rename = "albumName")]
    album_name: Option<String>,
    #[serde(rename = "trackUri")]
    track_uri: Option<String>,
}

/// 디렉터리 또는 ZIP 내보내기에서 Spotify 라이브러리 스냅샷을 읽는다.
pub fn load_spotify_export(path: &Path, now: DateTime<Utc>) -> Result<LibrarySnapshot, AppError> {
    if !path.exists() {
        return Err(AppError::Config(format!(
            "Spotify 내보내기 경로를 찾을 수 없습니다: {}",
            path.display()
        )));
    }

    let (library_bytes, mut playlist_files) = if path.is_dir() {
        collect_from_dir(path)?
    } else if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        collect_from_zip(path)?
    } else {
        return Err(AppError::Usage(format!(
            "Spotify 내보내기는 디렉터리 또는 .zip 파일이어야 합니다: {}",
            path.display()
        )));
    };

    if library_bytes.is_none() && playlist_files.is_empty() {
        return Err(AppError::Config(format!(
            "YourLibrary.json 또는 Playlist*.json 파일을 찾지 못했습니다: {}",
            path.display()
        )));
    }

    let mut likes = Vec::new();
    let mut unsupported_count = 0usize;
    let mut seen_likes = HashSet::new();

    if let Some(bytes) = library_bytes {
        let (parsed, skipped) = parse_your_library(&bytes)?;
        unsupported_count += skipped;
        for track in parsed {
            if seen_likes.insert(track.key.clone()) {
                likes.push(track);
            }
        }
    }

    playlist_files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut playlists = Vec::new();
    for (name, bytes) in playlist_files {
        let (parsed, skipped) = parse_playlist_export(&bytes, &name)?;
        unsupported_count += skipped;
        playlists.extend(parsed);
    }

    Ok(LibrarySnapshot {
        service: Service::Spotify,
        fetched_at: now,
        likes,
        playlists,
        unsupported_count,
        skipped_playlists: Vec::new(),
    })
}

/// `YourLibrary.json` 바이트를 파싱해 좋아요 곡과 건너뛴(unsupported) 항목 수를 돌려준다.
pub fn parse_your_library(bytes: &[u8]) -> Result<(Vec<Track>, usize), AppError> {
    let raw: RawYourLibrary = serde_json::from_slice(bytes)
        .map_err(|err| AppError::json("YourLibrary.json 파싱 실패", err))?;

    let mut tracks = Vec::new();
    let mut unsupported = 0usize;
    for entry in raw.tracks {
        let Some(key) = entry.uri.as_deref().and_then(parse_spotify_track_uri) else {
            unsupported += 1;
            continue;
        };
        let title = entry.track.unwrap_or_default().trim().to_string();
        if title.is_empty() {
            unsupported += 1;
            continue;
        }
        let artists = entry
            .artist
            .map(|a| a.trim().to_string())
            .filter(|a| !a.is_empty())
            .into_iter()
            .collect();
        let album = entry
            .album
            .map(|a| a.trim().to_string())
            .filter(|a| !a.is_empty());

        tracks.push(Track {
            key,
            title,
            artists,
            album,
            duration_ms: None,
            isrc: None,
            kind: TrackKind::Song,
            added_at: None,
            play_count: None,
        });
    }
    Ok((tracks, unsupported))
}

/// `Playlist*.json` 바이트를 파싱해 플레이리스트 목록과 건너뛴(unsupported) 항목 수를 돌려준다.
pub fn parse_playlist_export(
    bytes: &[u8],
    source_name: &str,
) -> Result<(Vec<Playlist>, usize), AppError> {
    let raw: RawPlaylistsFile = serde_json::from_slice(bytes)
        .map_err(|err| AppError::json(format!("{source_name} 파싱 실패"), err))?;

    let mut playlists = Vec::new();
    let mut unsupported = 0usize;

    for (idx, pl) in raw.playlists.into_iter().enumerate() {
        let title = pl
            .name
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("Playlist {}", idx + 1));

        let mut items = Vec::new();
        for item in pl.items {
            if item.episode.is_some() || item.audiobook.is_some() || item.local_track.is_some() {
                unsupported += 1;
                continue;
            }
            let Some(track) = item.track else {
                unsupported += 1;
                continue;
            };
            let Some(key) = track.track_uri.as_deref().and_then(parse_spotify_track_uri) else {
                unsupported += 1;
                continue;
            };
            let track_title = track.track_name.unwrap_or_default().trim().to_string();
            if track_title.is_empty() {
                unsupported += 1;
                continue;
            }
            let artists = track
                .artist_name
                .map(|a| a.trim().to_string())
                .filter(|a| !a.is_empty())
                .into_iter()
                .collect();
            let album = track
                .album_name
                .map(|a| a.trim().to_string())
                .filter(|a| !a.is_empty());
            let added_at = item
                .added_date
                .map(|d| d.trim().to_string())
                .filter(|d| !d.is_empty());

            items.push(Track {
                key,
                title: track_title,
                artists,
                album,
                duration_ms: None,
                isrc: None,
                kind: TrackKind::Song,
                added_at,
                play_count: None,
            });
        }

        let id = deterministic_export_playlist_id(&title);
        playlists.push(Playlist {
            id,
            title,
            description: pl.description.filter(|d| !d.trim().is_empty()),
            owner_id: None,
            is_owned: true,
            items,
        });
    }

    Ok((playlists, unsupported))
}

/// `spotify:track:<id>` 형식의 URI에서 [`TrackKey`]를 추출한다.
fn parse_spotify_track_uri(uri: &str) -> Option<TrackKey> {
    let id = uri.trim().strip_prefix("spotify:track:")?;
    TrackKey::spotify(id).ok()
}

/// 플레이리스트 제목으로 결정적인 내보내기용 ID를 만든다(FNV-1a 64bit).
fn deterministic_export_playlist_id(title: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in title.trim().to_lowercase().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("export-{hash:016x}")
}

fn is_your_library_name(file_name: &str) -> bool {
    file_name.eq_ignore_ascii_case("YourLibrary.json")
}

fn is_playlist_export_name(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    lower.starts_with("playlist") && lower.ends_with(".json")
}

type CollectedExport = (Option<Vec<u8>>, Vec<(String, Vec<u8>)>);

fn collect_from_dir(root: &Path) -> Result<CollectedExport, AppError> {
    let mut library = None;
    let mut playlists = Vec::new();
    walk_dir(root, 0, &mut library, &mut playlists)?;
    Ok((library, playlists))
}

fn walk_dir(
    dir: &Path,
    depth: usize,
    library: &mut Option<Vec<u8>>,
    playlists: &mut Vec<(String, Vec<u8>)>,
) -> Result<(), AppError> {
    if depth > MAX_DEPTH {
        return Ok(());
    }
    let entries = fs::read_dir(dir).map_err(|err| {
        AppError::io(
            format!("디렉터리를 읽을 수 없습니다: {}", dir.display()),
            err,
        )
    })?;
    for entry in entries {
        let entry =
            entry.map_err(|err| AppError::io(format!("항목 읽기 실패: {}", dir.display()), err))?;
        let path = entry.path();
        if path.is_dir() {
            walk_dir(&path, depth + 1, library, playlists)?;
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_your_library_name(name) && library.is_none() {
            *library = Some(read_bounded_file(&path)?);
        } else if is_playlist_export_name(name) {
            playlists.push((name.to_string(), read_bounded_file(&path)?));
        }
    }
    Ok(())
}

fn read_bounded_file(path: &Path) -> Result<Vec<u8>, AppError> {
    let meta = fs::metadata(path).map_err(|err| {
        AppError::io(
            format!("파일 정보를 읽을 수 없습니다: {}", path.display()),
            err,
        )
    })?;
    if meta.len() > MAX_EXPORT_FILE_BYTES {
        return Err(AppError::Config(format!(
            "내보내기 파일이 너무 큽니다(최대 {}MB): {}",
            MAX_EXPORT_FILE_BYTES / (1024 * 1024),
            path.display()
        )));
    }
    fs::read(path)
        .map_err(|err| AppError::io(format!("파일을 읽을 수 없습니다: {}", path.display()), err))
}

fn collect_from_zip(path: &Path) -> Result<CollectedExport, AppError> {
    let file = File::open(path).map_err(|err| {
        AppError::io(
            format!("ZIP 파일을 열 수 없습니다: {}", path.display()),
            err,
        )
    })?;
    let mut archive = ZipArchive::new(file).map_err(|err| {
        AppError::Config(format!(
            "ZIP 파일 형식이 올바르지 않습니다({}): {err}",
            path.display()
        ))
    })?;

    let mut library = None;
    let mut playlists = Vec::new();
    for idx in 0..archive.len() {
        let entry = archive
            .by_index(idx)
            .map_err(|err| AppError::Config(format!("ZIP 항목을 읽을 수 없습니다: {err}")))?;
        if entry.is_dir() {
            continue;
        }
        let Some(base_name) = Path::new(entry.name())
            .file_name()
            .and_then(|n| n.to_str())
            .map(ToString::to_string)
        else {
            continue;
        };
        if !is_your_library_name(&base_name) && !is_playlist_export_name(&base_name) {
            continue;
        }
        if entry.size() > MAX_EXPORT_FILE_BYTES {
            return Err(AppError::Config(format!(
                "ZIP 항목이 너무 큽니다(최대 {}MB): {base_name}",
                MAX_EXPORT_FILE_BYTES / (1024 * 1024)
            )));
        }
        let mut buf = Vec::new();
        entry
            .take(MAX_EXPORT_FILE_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|err| AppError::io(format!("ZIP 항목 읽기 실패: {base_name}"), err))?;
        if buf.len() as u64 > MAX_EXPORT_FILE_BYTES {
            return Err(AppError::Config(format!(
                "ZIP 항목이 허용 크기를 초과했습니다: {base_name}"
            )));
        }
        if is_your_library_name(&base_name) && library.is_none() {
            library = Some(buf);
        } else if is_playlist_export_name(&base_name) {
            playlists.push((base_name, buf));
        }
    }
    Ok((library, playlists))
}
