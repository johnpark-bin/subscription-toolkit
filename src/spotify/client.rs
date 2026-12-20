//! Spotify Web API 클라이언트(`SpotifyApi` trait + `HttpSpotifyClient`).
//!
//! 2026년 2월 Web API 개편을 따른다:
//! - 저장한 곡 읽기: `GET /v1/me/tracks` (`limit` 최대 50)
//! - 저장한 곡 추가: `PUT /v1/me/library?uris=...` (최대 40개, 쿼리 파라미터)
//! - 플레이리스트 목록: `GET /v1/me/playlists` (`limit` 최대 50)
//! - 플레이리스트 생성: `POST /v1/me/playlists` (비공개 기본)
//! - 플레이리스트 항목 읽기: `GET /v1/playlists/{id}/items` (`limit` 최대 50)
//! - 플레이리스트 항목 추가: `POST /v1/playlists/{id}/items` (JSON `uris`, 최대 100개)
//! - 검색: `GET /v1/search?q=...&type=track&limit=...` (최대 10개)
//!
//! 삭제(`DELETE`) 요청은 어떤 메서드에도 제공하지 않는다(추가 전용).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::{Method, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::json;
use url::Url;

use crate::auth::spotify::SpotifyTokenSource;
use crate::music::{LibrarySnapshot, Playlist, Service, SkippedPlaylist, Track};
use crate::spotify::error::{SpotifyApiError, truncate_body};
use crate::spotify::models::{
    Paging, RawPlaylistEntry, RawPlaylistObject, RawSavedTrack, RawSearchResponse,
    SpotifyPlaylistSummary,
};

/// Spotify Web API 기본 주소.
pub const DEFAULT_SPOTIFY_API_BASE: &str = "https://api.spotify.com/v1";
/// 기본 재시도 대기(ms).
pub const DEFAULT_RETRY_BASE_MS: u64 = 1_000;
/// `STK_SPOTIFY_API_BASE` 환경 변수 이름(테스트 전용).
pub const ENV_SPOTIFY_API_BASE: &str = "STK_SPOTIFY_API_BASE";
/// `STK_SPOTIFY_RETRY_BASE_MS` 환경 변수 이름(테스트 전용).
pub const ENV_SPOTIFY_RETRY_BASE_MS: &str = "STK_SPOTIFY_RETRY_BASE_MS";

/// `PUT /v1/me/library` 1회 최대 URI 수.
pub const MAX_SAVE_LIBRARY_URIS: usize = 40;
/// `POST /v1/playlists/{id}/items` 1회 최대 URI 수.
pub const MAX_ADD_PLAYLIST_URIS: usize = 100;
/// `GET /v1/search` 개발 모드 최대 결과 수.
pub const MAX_SEARCH_LIMIT: u32 = 10;
/// 목록 조회 기본 페이지 크기.
const PAGE_LIMIT: usize = 50;
/// `429` / `5xx` 최대 재시도 횟수.
const MAX_RETRIES: u32 = 3;

/// Spotify Web API 추상 인터페이스(테스트에서 가짜 구현으로 대체 가능).
#[async_trait]
pub trait SpotifyApi: Send + Sync {
    /// 저장한 곡(Liked Songs)과 제외된(`episode`/`local`/누락) 수를 읽는다.
    async fn list_saved_tracks(&self) -> Result<(Vec<Track>, usize), SpotifyApiError>;

    /// 곡 ID 목록을 Liked Songs(`PUT /v1/me/library`)에 추가한다.
    async fn save_tracks(&self, track_ids: &[String]) -> Result<(), SpotifyApiError>;

    /// 내 플레이리스트 목록을 읽는다.
    async fn list_playlists(&self) -> Result<Vec<SpotifyPlaylistSummary>, SpotifyApiError>;

    /// 플레이리스트의 곡 목록과 제외된(`episode`/`local`/누락) 수를 읽는다.
    async fn list_playlist_items(
        &self,
        playlist_id: &str,
    ) -> Result<(Vec<Track>, usize), SpotifyApiError>;

    /// 비공개 플레이리스트를 만든다.
    async fn create_playlist(
        &self,
        name: &str,
        description: Option<&str>,
    ) -> Result<SpotifyPlaylistSummary, SpotifyApiError>;

    /// 플레이리스트에 곡 ID 목록을 순서대로 추가한다.
    async fn add_playlist_items(
        &self,
        playlist_id: &str,
        track_ids: &[String],
    ) -> Result<(), SpotifyApiError>;

    /// 곡을 검색한다(`limit`은 최대 10으로 제한된다).
    async fn search_tracks(&self, query: &str, limit: u32) -> Result<Vec<Track>, SpotifyApiError>;
}

/// [`SpotifyApi`]로 전체 라이브러리 스냅샷을 읽는다.
///
/// 에디토리얼/알고리즘 플레이리스트(404) 또는 접근 불가 플레이리스트(403)는 건너뛰고
/// `skipped_playlists`에 사유와 함께 기록한다.
pub async fn read_spotify_library(
    api: &dyn SpotifyApi,
    now: DateTime<Utc>,
) -> Result<LibrarySnapshot, SpotifyApiError> {
    let (likes, mut unsupported_count) = api.list_saved_tracks().await?;
    let summaries = api.list_playlists().await?;

    let mut playlists = Vec::new();
    let mut skipped_playlists = Vec::new();

    for summary in summaries {
        match api.list_playlist_items(&summary.id).await {
            Ok((items, skipped)) => {
                unsupported_count += skipped;
                playlists.push(Playlist {
                    id: summary.id,
                    title: summary.name,
                    description: summary.description,
                    owner_id: summary.owner_id,
                    is_owned: true,
                    items,
                });
            }
            Err(err) if err.is_not_found() || err.is_forbidden() => {
                skipped_playlists.push(SkippedPlaylist {
                    id: summary.id,
                    title: summary.name,
                    reason: err.to_string(),
                });
            }
            Err(err) => return Err(err),
        }
    }

    Ok(LibrarySnapshot {
        service: Service::Spotify,
        fetched_at: now,
        likes,
        playlists,
        unsupported_count,
        skipped_playlists,
    })
}

/// 실제 HTTP로 Spotify Web API를 호출하는 클라이언트.
pub struct HttpSpotifyClient {
    http: reqwest::Client,
    base_url: String,
    retry_base_ms: u64,
    token_source: Arc<dyn SpotifyTokenSource>,
}

impl HttpSpotifyClient {
    /// 환경 변수(`STK_SPOTIFY_API_BASE`, `STK_SPOTIFY_RETRY_BASE_MS`)를 반영해 생성한다.
    pub fn from_env(token_source: Arc<dyn SpotifyTokenSource>) -> Result<Self, SpotifyApiError> {
        let base_url = std::env::var(ENV_SPOTIFY_API_BASE)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_SPOTIFY_API_BASE.to_string());
        let retry_base_ms = std::env::var(ENV_SPOTIFY_RETRY_BASE_MS)
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(DEFAULT_RETRY_BASE_MS);
        Self::new(base_url, retry_base_ms, token_source)
    }

    /// 지정된 기본 주소와 재시도 지연으로 생성한다.
    pub fn new(
        base_url: impl Into<String>,
        retry_base_ms: u64,
        token_source: Arc<dyn SpotifyTokenSource>,
    ) -> Result<Self, SpotifyApiError> {
        let http = reqwest::Client::builder().build().map_err(|err| {
            SpotifyApiError::Transport(format!("HTTP 클라이언트 생성 실패: {err}"))
        })?;
        Ok(Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            retry_base_ms,
            token_source,
        })
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    async fn send_with_retry(
        &self,
        method: Method,
        url: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<Response, SpotifyApiError> {
        let mut refreshed = false;
        let mut retry_count = 0u32;

        loop {
            let token = self
                .token_source
                .access_token(refreshed && retry_count == 0)
                .await
                .map_err(|err| SpotifyApiError::Auth {
                    status: 401,
                    message: err.to_string(),
                })?;

            let mut req = self.http.request(method.clone(), url).bearer_auth(token);
            if let Some(json_body) = body {
                req = req.json(json_body);
            }

            let resp = req
                .send()
                .await
                .map_err(|err| SpotifyApiError::Transport(err.to_string()))?;
            let status = resp.status();

            if status.is_success() {
                return Ok(resp);
            }

            if status == StatusCode::UNAUTHORIZED {
                if !refreshed {
                    refreshed = true;
                    continue;
                }
                let text = resp.text().await.unwrap_or_default();
                return Err(SpotifyApiError::Auth {
                    status: status.as_u16(),
                    message: truncate_body(&text),
                });
            }

            if status == StatusCode::TOO_MANY_REQUESTS {
                let retry_after_secs = resp
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.trim().parse::<u64>().ok());
                let text = resp.text().await.unwrap_or_default();
                if retry_count < MAX_RETRIES {
                    retry_count += 1;
                    let wait = retry_after_secs
                        .map(Duration::from_secs)
                        .unwrap_or_else(|| self.backoff_duration(retry_count));
                    if !wait.is_zero() {
                        tokio::time::sleep(wait).await;
                    }
                    continue;
                }
                return Err(SpotifyApiError::RateLimited {
                    retry_after_secs,
                    message: truncate_body(&text),
                });
            }

            if status.is_server_error() {
                let text = resp.text().await.unwrap_or_default();
                if retry_count < MAX_RETRIES {
                    retry_count += 1;
                    let wait = self.backoff_duration(retry_count);
                    if !wait.is_zero() {
                        tokio::time::sleep(wait).await;
                    }
                    continue;
                }
                return Err(SpotifyApiError::Http {
                    status: status.as_u16(),
                    message: truncate_body(&text),
                });
            }

            let text = resp.text().await.unwrap_or_default();
            let message = truncate_body(&text);
            return Err(match status {
                StatusCode::FORBIDDEN => SpotifyApiError::Forbidden { message },
                StatusCode::NOT_FOUND => SpotifyApiError::NotFound { message },
                _ => SpotifyApiError::Http {
                    status: status.as_u16(),
                    message,
                },
            });
        }
    }

    fn backoff_duration(&self, attempt: u32) -> Duration {
        let factor = 1u64 << attempt.saturating_sub(1);
        Duration::from_millis(self.retry_base_ms.saturating_mul(factor))
    }

    async fn get_json<T: DeserializeOwned>(&self, url: &str) -> Result<T, SpotifyApiError> {
        let resp = self.send_with_retry(Method::GET, url, None).await?;
        let bytes = resp
            .bytes()
            .await
            .map_err(|err| SpotifyApiError::Transport(err.to_string()))?;
        serde_json::from_slice(&bytes).map_err(|err| SpotifyApiError::Decode(err.to_string()))
    }

    /// `next` URL이 다른 오리진을 가리키지 않도록 기본 주소의 경로·쿼리로 안전하게 이어 붙인다.
    fn resolve_next_url(&self, next: &str) -> String {
        if let Ok(parsed) = Url::parse(next)
            && let Some(base) = Url::parse(&self.base_url).ok()
            && parsed.origin() == base.origin()
        {
            return next.to_string();
        }
        // 테스트 서버 등에서 host가 같고 base_url이 경로 접두사를 가질 경우 안전하게 매핑한다.
        if let Ok(parsed) = Url::parse(next) {
            let base_trimmed = self.base_url.trim_end_matches('/');
            let mut path = parsed.path().to_string();
            if let Some(stripped) = path.strip_prefix("/v1") {
                path = stripped.to_string();
            }
            let query = parsed.query().map(|q| format!("?{q}")).unwrap_or_default();
            return format!("{base_trimmed}{path}{query}");
        }
        format!("{}{}", self.base_url, next)
    }
}

#[async_trait]
impl SpotifyApi for HttpSpotifyClient {
    async fn list_saved_tracks(&self) -> Result<(Vec<Track>, usize), SpotifyApiError> {
        let mut tracks = Vec::new();
        let mut unsupported = 0usize;
        let mut url = format!(
            "{}?limit={PAGE_LIMIT}&offset=0",
            self.endpoint("/me/tracks")
        );

        loop {
            let page: Paging<RawSavedTrack> = self.get_json(&url).await?;
            for entry in page.items {
                match entry.track.and_then(|t| t.into_track(entry.added_at)) {
                    Some(track) => tracks.push(track),
                    None => unsupported += 1,
                }
            }
            match page.next {
                Some(next) if !next.trim().is_empty() => url = self.resolve_next_url(&next),
                _ => break,
            }
        }
        Ok((tracks, unsupported))
    }

    async fn save_tracks(&self, track_ids: &[String]) -> Result<(), SpotifyApiError> {
        for chunk in track_ids.chunks(MAX_SAVE_LIBRARY_URIS) {
            let uris = chunk
                .iter()
                .map(|id| format!("spotify:track:{id}"))
                .collect::<Vec<_>>()
                .join(",");
            let mut url = Url::parse(&self.endpoint("/me/library"))
                .map_err(|err| SpotifyApiError::Transport(err.to_string()))?;
            url.query_pairs_mut().append_pair("uris", &uris);
            let _ = self
                .send_with_retry(Method::PUT, url.as_str(), None)
                .await?;
        }
        Ok(())
    }

    async fn list_playlists(&self) -> Result<Vec<SpotifyPlaylistSummary>, SpotifyApiError> {
        let mut playlists = Vec::new();
        let mut url = format!(
            "{}?limit={PAGE_LIMIT}&offset=0",
            self.endpoint("/me/playlists")
        );

        loop {
            let page: Paging<RawPlaylistObject> = self.get_json(&url).await?;
            playlists.extend(page.items.into_iter().map(RawPlaylistObject::into_summary));
            match page.next {
                Some(next) if !next.trim().is_empty() => url = self.resolve_next_url(&next),
                _ => break,
            }
        }
        Ok(playlists)
    }

    async fn list_playlist_items(
        &self,
        playlist_id: &str,
    ) -> Result<(Vec<Track>, usize), SpotifyApiError> {
        let mut tracks = Vec::new();
        let mut unsupported = 0usize;
        let mut url = format!(
            "{}?limit={PAGE_LIMIT}&offset=0",
            self.endpoint(&format!("/playlists/{playlist_id}/items"))
        );

        loop {
            let page: Paging<RawPlaylistEntry> = self.get_json(&url).await?;
            for entry in page.items {
                match entry.into_track() {
                    Some(track) => tracks.push(track),
                    None => unsupported += 1,
                }
            }
            match page.next {
                Some(next) if !next.trim().is_empty() => url = self.resolve_next_url(&next),
                _ => break,
            }
        }
        Ok((tracks, unsupported))
    }

    async fn create_playlist(
        &self,
        name: &str,
        description: Option<&str>,
    ) -> Result<SpotifyPlaylistSummary, SpotifyApiError> {
        let mut body = json!({
            "name": name,
            "public": false,
        });
        if let Some(desc) = description.filter(|d| !d.trim().is_empty()) {
            body["description"] = json!(desc);
        }
        let resp = self
            .send_with_retry(Method::POST, &self.endpoint("/me/playlists"), Some(&body))
            .await?;
        let bytes = resp
            .bytes()
            .await
            .map_err(|err| SpotifyApiError::Transport(err.to_string()))?;
        let raw: RawPlaylistObject = serde_json::from_slice(&bytes)
            .map_err(|err| SpotifyApiError::Decode(err.to_string()))?;
        Ok(raw.into_summary())
    }

    async fn add_playlist_items(
        &self,
        playlist_id: &str,
        track_ids: &[String],
    ) -> Result<(), SpotifyApiError> {
        let url = self.endpoint(&format!("/playlists/{playlist_id}/items"));
        for chunk in track_ids.chunks(MAX_ADD_PLAYLIST_URIS) {
            let uris: Vec<String> = chunk
                .iter()
                .map(|id| format!("spotify:track:{id}"))
                .collect();
            let body = json!({ "uris": uris });
            let _ = self
                .send_with_retry(Method::POST, &url, Some(&body))
                .await?;
        }
        Ok(())
    }

    async fn search_tracks(&self, query: &str, limit: u32) -> Result<Vec<Track>, SpotifyApiError> {
        let clamped = limit.clamp(1, MAX_SEARCH_LIMIT);
        let mut url = Url::parse(&self.endpoint("/search"))
            .map_err(|err| SpotifyApiError::Transport(err.to_string()))?;
        url.query_pairs_mut()
            .append_pair("q", query)
            .append_pair("type", "track")
            .append_pair("limit", &clamped.to_string());
        let resp: RawSearchResponse = self.get_json(url.as_str()).await?;
        let items = resp
            .tracks
            .map(|p| p.items)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|m| m.into_track(None))
            .collect();
        Ok(items)
    }
}
