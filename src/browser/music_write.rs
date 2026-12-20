//! YouTube Music(웹) 쓰기를 브라우저 세션으로 실행하는 클라이언트.
//!
//! `www.youtube.com` 오리진의 Innertube 요청(`like/like`, `playlist/create`,
//! `browse/edit_playlist`)을 사용한다. 같은 Google 계정의 YouTube Music 라이브러리와
//! 좋아요·플레이리스트를 공유한다. 지문 위장이나 자동화 탐지 우회는 하지 않으며
//! 고정 지연 + 지터와 429/5xx 재시도만 둔다.

use std::time::Duration;

use async_trait::async_trait;

use crate::browser::cdp::{CdpClient, PageResponse};
use crate::browser::jitter::Jitter;
use crate::browser::page;
use crate::browser::playlists::is_playlist_full;
use crate::music::push_ytmusic_browser::{BrowserWriteError, YtMusicBrowserWriter};

/// 브라우저 쓰기 옵션.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YtMusicWriteOptions {
    /// 요청 사이 최소 대기(밀리초).
    pub delay_ms: u64,
    /// 최소 대기에 더할 무작위 폭 상한(밀리초).
    pub jitter_ms: u64,
    /// 지터 시드(테스트에서 고정).
    pub seed: u64,
    /// 429/5xx 재시도 기본 대기(밀리초, 2배씩 증가).
    pub retry_base_ms: u64,
}

impl Default for YtMusicWriteOptions {
    fn default() -> Self {
        Self {
            delay_ms: 3_000,
            jitter_ms: 1_500,
            seed: 0,
            retry_base_ms: 5_000,
        }
    }
}

/// CDP 페이지 요청으로 YouTube Music 쓰기를 수행한다.
pub struct CdpYtMusicWriter {
    cdp: CdpClient,
    options: YtMusicWriteOptions,
    jitter: Jitter,
    started: bool,
}

impl CdpYtMusicWriter {
    /// 새 브라우저 쓰기 클라이언트를 만든다.
    pub fn new(cdp: CdpClient, options: YtMusicWriteOptions) -> Self {
        let jitter = if options.seed == 0 {
            Jitter::from_clock()
        } else {
            Jitter::with_seed(options.seed)
        };
        Self {
            cdp,
            options,
            jitter,
            started: false,
        }
    }

    /// CDP 연결을 닫는다.
    pub async fn close(self) {
        self.cdp.close().await;
    }

    async fn prepare(&mut self) -> Result<(), BrowserWriteError> {
        let href = self
            .cdp
            .evaluate("location.href")
            .await
            .map_err(cdp_failure)?
            .as_str()
            .unwrap_or_default()
            .to_string();
        if !href.starts_with(page::YOUTUBE_URL.trim_end_matches('/')) {
            self.cdp
                .navigate(page::YOUTUBE_URL)
                .await
                .map_err(cdp_failure)?;
            self.cdp.wait_for_ytcfg().await.map_err(cdp_failure)?;
        }
        if self.started {
            let delay = Duration::from_millis(self.options.delay_ms)
                + self
                    .jitter
                    .duration(Duration::from_millis(self.options.jitter_ms));
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
        } else {
            self.started = true;
        }
        Ok(())
    }

    async fn post(
        &mut self,
        endpoint: &str,
        body: &serde_json::Value,
    ) -> Result<PageResponse, BrowserWriteError> {
        let expression = page::request_js(endpoint, body);
        let mut attempt = 0u32;
        loop {
            let value = self.cdp.evaluate(&expression).await.map_err(cdp_failure)?;
            let response = page::response_from(value)
                .map_err(|error| BrowserWriteError::Failed(error.to_string()))?;
            let retryable = response.is_rate_limited() || response.is_server_error();
            if !retryable || attempt >= 3 {
                return Ok(response);
            }
            let wait =
                Duration::from_millis(self.options.retry_base_ms).saturating_mul(2u32.pow(attempt));
            tokio::time::sleep(wait).await;
            attempt += 1;
        }
    }
}

fn cdp_failure(error: crate::browser::CdpError) -> BrowserWriteError {
    BrowserWriteError::Failed(format!("{error} — {}", error.hint()))
}

fn clip(text: &str) -> String {
    if text.chars().count() <= 300 {
        return text.to_string();
    }
    let mut out: String = text.chars().take(300).collect();
    out.push('…');
    out
}

fn response_failure(label: &str, response: &PageResponse) -> BrowserWriteError {
    if response.is_auth_problem() {
        BrowserWriteError::Auth(format!(
            "{label}: 브라우저 세션이 만료되었거나 권한이 없습니다(HTTP {}). Chrome에서 다시 로그인하세요.",
            response.status
        ))
    } else {
        BrowserWriteError::Failed(format!(
            "{label}: HTTP {} — {}",
            response.status,
            clip(&response.body)
        ))
    }
}

#[async_trait]
impl YtMusicBrowserWriter for CdpYtMusicWriter {
    async fn like(&mut self, video_id: &str) -> Result<(), BrowserWriteError> {
        self.prepare().await?;
        let response = self
            .post(page::LIKE_ENDPOINT, &page::like_body(video_id))
            .await?;
        if !response.ok {
            return Err(response_failure(&format!("좋아요:{video_id}"), &response));
        }
        if response.body.contains("STATUS_FAILED") {
            return Err(BrowserWriteError::Skippable(clip(&response.body)));
        }
        Ok(())
    }

    async fn create_playlist(
        &mut self,
        title: &str,
        description: &str,
    ) -> Result<String, BrowserWriteError> {
        self.prepare().await?;
        let response = self
            .post(
                page::CREATE_PLAYLIST_ENDPOINT,
                &page::create_playlist_body(title, description, "PRIVATE"),
            )
            .await?;
        if !response.ok {
            return Err(response_failure(
                &format!("플레이리스트 생성:{title}"),
                &response,
            ));
        }
        response
            .json()
            .and_then(|value| {
                value["playlistId"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| value["playlistId"].as_u64().map(|id| id.to_string()))
            })
            .ok_or_else(|| {
                BrowserWriteError::Failed(format!(
                    "플레이리스트 생성:{title}: 응답에 playlistId가 없습니다 — {}",
                    clip(&response.body)
                ))
            })
    }

    async fn add_playlist_item(
        &mut self,
        playlist_id: &str,
        video_id: &str,
    ) -> Result<(), BrowserWriteError> {
        self.prepare().await?;
        let response = self
            .post(
                page::EDIT_PLAYLIST_ENDPOINT,
                &page::add_item_body(playlist_id, video_id),
            )
            .await?;
        if is_playlist_full(&response.body) {
            return Err(BrowserWriteError::PlaylistFull(clip(&response.body)));
        }
        if response.is_auth_problem() {
            return Err(response_failure(
                &format!("플레이리스트 항목 추가:{video_id}"),
                &response,
            ));
        }
        if response.ok && !response.body.contains("STATUS_FAILED") {
            return Ok(());
        }
        if response.body.contains("already") {
            return Ok(());
        }
        if response.status == 404 || response.body.contains("videoNotFound") {
            return Err(BrowserWriteError::Skippable(clip(&response.body)));
        }
        Err(BrowserWriteError::Failed(format!(
            "플레이리스트 항목 추가:{video_id}: HTTP {} — {}",
            response.status,
            clip(&response.body)
        )))
    }
}
