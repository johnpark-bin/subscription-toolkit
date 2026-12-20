//! 음악 라이브러리 동기화 공통 데이터 모델.

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

/// 지원하는 음악 서비스.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    /// Spotify.
    Spotify,
    /// YouTube Music.
    YtMusic,
}

impl Service {
    /// 반대쪽 서비스를 돌려준다.
    pub fn opposite(self) -> Self {
        match self {
            Self::Spotify => Self::YtMusic,
            Self::YtMusic => Self::Spotify,
        }
    }

    /// 명령어/키 접두사에 쓰는 소문자 이름.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spotify => "spotify",
            Self::YtMusic => "ytmusic",
        }
    }
}

impl fmt::Display for Service {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Service {
    type Err = TrackKeyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "spotify" => Ok(Self::Spotify),
            "ytmusic" => Ok(Self::YtMusic),
            other => Err(TrackKeyError::UnknownService(other.to_string())),
        }
    }
}

/// 곡 키 파싱/검증 오류.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TrackKeyError {
    /// 서비스 접두사가 없다(`:` 구분자 누락).
    #[error("곡 키 형식이 올바르지 않습니다('{0}'). '<spotify|ytmusic>:<id>' 형식이어야 합니다.")]
    MissingSeparator(String),
    /// 지원하지 않는 서비스 접두사.
    #[error("알 수 없는 서비스 접두사입니다: {0}")]
    UnknownService(String),
    /// ID가 비었거나 허용되지 않은 문자를 포함한다.
    #[error("곡 ID 형식이 올바르지 않습니다: {0}")]
    InvalidId(String),
}

/// 서비스와 곡 ID로 이뤄진 정규 곡 키(`spotify:<id>`, `ytmusic:<id>`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TrackKey {
    /// 곡이 속한 서비스.
    pub service: Service,
    /// 서비스별 곡 ID(Spotify track ID 또는 YouTube video ID).
    pub id: String,
}

impl TrackKey {
    /// 서비스와 ID를 검증해 곡 키를 만든다.
    pub fn new(service: Service, id: impl Into<String>) -> Result<Self, TrackKeyError> {
        let id = id.into();
        if !is_valid_track_id(service, &id) {
            return Err(TrackKeyError::InvalidId(id));
        }
        Ok(Self { service, id })
    }

    /// Spotify 곡 키를 만든다.
    pub fn spotify(id: impl Into<String>) -> Result<Self, TrackKeyError> {
        Self::new(Service::Spotify, id)
    }

    /// YouTube Music 곡 키를 만든다.
    pub fn ytmusic(id: impl Into<String>) -> Result<Self, TrackKeyError> {
        Self::new(Service::YtMusic, id)
    }

    /// 서비스 접두사를 돌려준다.
    pub fn service(&self) -> Service {
        self.service
    }

    /// 서비스별 원시 ID를 돌려준다.
    pub fn id(&self) -> &str {
        &self.id
    }
}

impl fmt::Display for TrackKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.service, self.id)
    }
}

impl FromStr for TrackKey {
    type Err = TrackKeyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (service_str, id) = s
            .split_once(':')
            .ok_or_else(|| TrackKeyError::MissingSeparator(s.to_string()))?;
        let service = Service::from_str(service_str)?;
        Self::new(service, id)
    }
}

impl Serialize for TrackKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for TrackKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        TrackKey::from_str(&text).map_err(serde::de::Error::custom)
    }
}

fn is_valid_track_id(service: Service, id: &str) -> bool {
    if id.is_empty() || id.len() > 64 {
        return false;
    }
    match service {
        Service::Spotify => id.bytes().all(|b| b.is_ascii_alphanumeric()),
        Service::YtMusic => id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
    }
}

/// 곡 항목의 종류.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrackKind {
    /// 공식 음원/트랙.
    Song,
    /// 뮤직비디오 등 영상형 항목.
    Video,
    /// 팟캐스트 에피소드(동기화 제외).
    Episode,
    /// 로컬 파일(동기화 제외).
    Local,
    /// 종류를 판별할 수 없는 항목.
    #[default]
    Unknown,
}

/// 스냅샷과 검색 후보가 공유하는 곡 모델.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Track {
    /// 곡 키(`spotify:<id>` 또는 `ytmusic:<id>`).
    pub key: TrackKey,
    /// 곡 제목.
    pub title: String,
    /// 아티스트 목록.
    #[serde(default)]
    pub artists: Vec<String>,
    /// 앨범 이름.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    /// 재생 길이(밀리초).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// ISRC 코드(보조 정보 및 Spotify 검색용).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isrc: Option<String>,
    /// 항목 종류.
    #[serde(default)]
    pub kind: TrackKind,
    /// 좋아요/플레이리스트 추가 시각(ISO 8601 또는 YYYY-MM-DD).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_at: Option<String>,
    /// 검색 결과의 대략적 재생 횟수(YouTube Music 검색 응답에서만 채워진다).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play_count: Option<u64>,
}

impl Track {
    /// 동기화·매칭 대상인지 여부(`episode`와 `local`은 제외한다).
    pub fn is_supported(&self) -> bool {
        !matches!(self.kind, TrackKind::Episode | TrackKind::Local)
    }
}

fn track_kind_priority(kind: TrackKind) -> u8 {
    match kind {
        TrackKind::Song => 4,
        TrackKind::Video => 3,
        TrackKind::Episode => 2,
        TrackKind::Local => 1,
        TrackKind::Unknown => 0,
    }
}

fn track_richness(track: &Track) -> usize {
    let mut score = 0usize;
    if !track.title.is_empty() {
        score += 2;
    }
    score += track.artists.len() * 2;
    if track.album.is_some() {
        score += 2;
    }
    if track.duration_ms.is_some() {
        score += 2;
    }
    if track.isrc.is_some() {
        score += 1;
    }
    if track.added_at.is_some() {
        score += 1;
    }
    if track.play_count.is_some() {
        score += 1;
    }
    score
}

fn merge_track_metadata(left: Track, right: &Track) -> Track {
    let right_priority = track_kind_priority(right.kind);
    let left_priority = track_kind_priority(left.kind);
    let (mut base, other) = if right_priority > left_priority
        || (right_priority == left_priority && track_richness(right) > track_richness(&left))
    {
        (right.clone(), &left)
    } else {
        (left, right)
    };
    if base.title.is_empty() {
        base.title = other.title.clone();
    }
    if base.artists.is_empty() {
        base.artists = other.artists.clone();
    } else {
        for artist in &other.artists {
            if !base.artists.contains(artist) {
                base.artists.push(artist.clone());
            }
        }
    }
    if base.album.is_none() {
        base.album = other.album.clone();
    }
    if base.duration_ms.is_none() {
        base.duration_ms = other.duration_ms;
    }
    if base.isrc.is_none() {
        base.isrc = other.isrc.clone();
    }
    if base.added_at.is_none() {
        base.added_at = other.added_at.clone();
    }
    base.play_count = match (base.play_count, other.play_count) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    base
}

/// 같은 `videoId`(곡 키)의 검색 후보를 하나로 병합한다.
///
/// 입력 순서를 유지하고, 중복 키는 `Song` 종류와 더 풍부한 메타데이터를 우선 보존한다.
pub fn merge_search_tracks(base: Vec<Track>, incoming: Vec<Track>) -> Vec<Track> {
    let mut tracks = base;
    let mut index: HashMap<TrackKey, usize> = tracks
        .iter()
        .enumerate()
        .map(|(i, track)| (track.key.clone(), i))
        .collect();
    for track in incoming {
        if let Some(&existing) = index.get(&track.key) {
            let merged = merge_track_metadata(tracks[existing].clone(), &track);
            tracks[existing] = merged;
        } else {
            let key = track.key.clone();
            let position = tracks.len();
            tracks.push(track);
            index.insert(key, position);
        }
    }
    tracks
}

/// 스냅샷에 저장되는 플레이리스트.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Playlist {
    /// 원본 플레이리스트 식별자(서비스별 ID).
    pub id: String,
    /// 플레이리스트 제목.
    pub title: String,
    /// 설명.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 소유자 ID(알 수 없으면 `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<String>,
    /// 현재 사용자가 소유한 플레이리스트인지 여부.
    #[serde(default = "default_true")]
    pub is_owned: bool,
    /// 포함된 곡 목록(원본 순서).
    #[serde(default)]
    pub items: Vec<Track>,
}

fn default_true() -> bool {
    true
}

/// 조회하지 못해 건너뛴 플레이리스트 기록.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedPlaylist {
    /// 플레이리스트 ID.
    pub id: String,
    /// 플레이리스트 제목.
    pub title: String,
    /// 건너뛴 이유.
    pub reason: String,
}

/// 한 서비스에서 읽은 라이브러리 스냅샷.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibrarySnapshot {
    /// 스냅샷을 읽은 서비스.
    pub service: Service,
    /// 스냅샷 생성 시각.
    pub fetched_at: DateTime<Utc>,
    /// 좋아요 곡 목록.
    #[serde(default)]
    pub likes: Vec<Track>,
    /// 플레이리스트 목록.
    #[serde(default)]
    pub playlists: Vec<Playlist>,
    /// 지원하지 않아(`episode`, `local`) 제외한 항목 수.
    #[serde(default)]
    pub unsupported_count: usize,
    /// 조회 불가(예: Spotify 에디토리얼/알고리즘 플레이리스트 404)로 건너뛴 목록.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_playlists: Vec<SkippedPlaylist>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_key_validates_format() {
        let key = TrackKey::from_str("spotify:2IZZqH4K02UIYg5EohpNHF").expect("유효한 키");
        assert_eq!(key.service(), Service::Spotify);
        assert_eq!(key.id(), "2IZZqH4K02UIYg5EohpNHF");
        assert_eq!(key.to_string(), "spotify:2IZZqH4K02UIYg5EohpNHF");

        let yt = TrackKey::from_str("ytmusic:dQw4w9WgXcQ").expect("유효한 YT 키");
        assert_eq!(yt.service(), Service::YtMusic);

        assert!(TrackKey::from_str("no-colon").is_err());
        assert!(TrackKey::from_str("apple:12345").is_err());
        assert!(TrackKey::from_str("spotify:").is_err());
        assert!(TrackKey::from_str("spotify:bad_id!").is_err());
        assert!(TrackKey::from_str("ytmusic:bad id").is_err());
    }

    #[test]
    fn unsupported_kinds_are_flagged() {
        let mk = |kind| Track {
            key: TrackKey::spotify("abc123").expect("키"),
            title: "t".into(),
            artists: vec![],
            album: None,
            duration_ms: None,
            isrc: None,
            kind,
            added_at: None,
            play_count: None,
        };
        assert!(mk(TrackKind::Song).is_supported());
        assert!(mk(TrackKind::Video).is_supported());
        assert!(mk(TrackKind::Unknown).is_supported());
        assert!(!mk(TrackKind::Episode).is_supported());
        assert!(!mk(TrackKind::Local).is_supported());
    }
}
