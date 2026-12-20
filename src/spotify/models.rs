//! Spotify Web API 응답 모델과 `music::Track` 변환.
//!
//! 2026년 2월 Web API 개편(`tracks` → `items`, `track` → `item`)과
//! 기존 응답 형식을 함께 수용한다.

use serde::{Deserialize, Serialize};

use crate::music::{Track, TrackKey, TrackKind};

/// Spotify 플레이리스트 요약 정보.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpotifyPlaylistSummary {
    /// 플레이리스트 ID.
    pub id: String,
    /// 플레이리스트 제목.
    pub name: String,
    /// 설명.
    #[serde(default)]
    pub description: Option<String>,
    /// 공개 여부.
    #[serde(default)]
    pub public: Option<bool>,
    /// 소유자 ID.
    #[serde(default)]
    pub owner_id: Option<String>,
    /// 항목 수(알 수 있으면).
    #[serde(default)]
    pub item_count: Option<u64>,
}

/// 페이지네이션 응답 공통 래퍼.
#[derive(Debug, Deserialize)]
pub(crate) struct Paging<T> {
    #[serde(default = "Vec::new")]
    pub(crate) items: Vec<T>,
    pub(crate) next: Option<String>,
}

/// `GET /v1/me/tracks`의 항목.
#[derive(Debug, Deserialize)]
pub(crate) struct RawSavedTrack {
    pub(crate) added_at: Option<String>,
    pub(crate) track: Option<RawMediaItem>,
}

/// `GET /v1/me/playlists`의 항목.
#[derive(Debug, Deserialize)]
pub(crate) struct RawPlaylistObject {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    pub(crate) public: Option<bool>,
    pub(crate) owner: Option<RawOwner>,
    /// 2026년 2월 개편 필드.
    pub(crate) items: Option<RawTotalRef>,
    /// 구형 필드(하위 호환).
    pub(crate) tracks: Option<RawTotalRef>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RawOwner {
    pub(crate) id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RawTotalRef {
    pub(crate) total: Option<u64>,
}

impl RawPlaylistObject {
    pub(crate) fn into_summary(self) -> SpotifyPlaylistSummary {
        let item_count = self
            .items
            .and_then(|r| r.total)
            .or_else(|| self.tracks.and_then(|r| r.total));
        SpotifyPlaylistSummary {
            id: self.id,
            name: self.name,
            description: self.description.filter(|d| !d.trim().is_empty()),
            public: self.public,
            owner_id: self.owner.and_then(|o| o.id),
            item_count,
        }
    }
}

/// `GET /v1/playlists/{id}/items`의 항목.
#[derive(Debug, Deserialize)]
pub(crate) struct RawPlaylistEntry {
    pub(crate) added_at: Option<String>,
    #[serde(default)]
    pub(crate) is_local: bool,
    /// 2026년 2월 개편 필드.
    pub(crate) item: Option<RawMediaItem>,
    /// 구형 필드(하위 호환).
    pub(crate) track: Option<RawMediaItem>,
}

impl RawPlaylistEntry {
    pub(crate) fn into_track(self) -> Option<Track> {
        if self.is_local {
            return None;
        }
        let media = self.item.or(self.track)?;
        media.into_track(self.added_at)
    }
}

/// 트랙 또는 에피소드 공통 JSON.
#[derive(Debug, Deserialize)]
pub(crate) struct RawMediaItem {
    pub(crate) id: Option<String>,
    pub(crate) name: Option<String>,
    #[serde(rename = "type")]
    pub(crate) item_type: Option<String>,
    #[serde(default)]
    pub(crate) is_local: bool,
    #[serde(default)]
    pub(crate) artists: Vec<RawArtist>,
    pub(crate) album: Option<RawAlbum>,
    pub(crate) duration_ms: Option<u64>,
    pub(crate) external_ids: Option<RawExternalIds>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RawArtist {
    pub(crate) name: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RawAlbum {
    pub(crate) name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RawExternalIds {
    pub(crate) isrc: Option<String>,
}

impl RawMediaItem {
    pub(crate) fn into_track(self, added_at: Option<String>) -> Option<Track> {
        if self.is_local {
            return None;
        }
        let kind = match self.item_type.as_deref() {
            Some("episode") => TrackKind::Episode,
            Some("track") | None => TrackKind::Song,
            _ => TrackKind::Unknown,
        };
        if !matches!(kind, TrackKind::Song | TrackKind::Unknown) {
            return None;
        }
        let id = self.id?;
        let key = TrackKey::spotify(id).ok()?;
        let title = self.name?.trim().to_string();
        if title.is_empty() {
            return None;
        }
        let artists = self
            .artists
            .into_iter()
            .map(|a| a.name.trim().to_string())
            .filter(|a| !a.is_empty())
            .collect();
        let album = self
            .album
            .and_then(|a| a.name)
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty());
        let isrc = self
            .external_ids
            .and_then(|e| e.isrc)
            .map(|i| i.trim().to_string())
            .filter(|i| !i.is_empty());

        Some(Track {
            key,
            title,
            artists,
            album,
            duration_ms: self.duration_ms,
            isrc,
            kind,
            added_at,
            play_count: None,
        })
    }
}

/// `GET /v1/search` 응답 래퍼.
#[derive(Debug, Deserialize)]
pub(crate) struct RawSearchResponse {
    pub(crate) tracks: Option<Paging<RawMediaItem>>,
}
