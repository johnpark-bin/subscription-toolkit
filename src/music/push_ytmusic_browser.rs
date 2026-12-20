//! YouTube Music(`--to ytmusic`) 브라우저(CDP) 백엔드용 대상 상태·쓰기 실행기.
//!
//! YouTube Data API 쿼터를 사용하지 않고, 사용자가 로그인한 Chrome 세션에서
//! 페이지 요청으로 좋아요·플레이리스트 생성·항목 추가를 수행한다.
//! 계획·journal·대상 판정은 API 경로와 같은 모델과 키 규칙을 공유한다.

use std::collections::HashSet;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::json;

use crate::error::AppError;
use crate::migrate::journal::{Journal, JournalStatus};
use crate::music::model::{LibrarySnapshot, Service};
use crate::music::plan::{
    MusicPlan, MusicPushSummary, MusicTypeCounts, TargetLibraryState, music_created_playlists,
    music_like_key, music_playlist_item_key, music_playlist_key,
};
use crate::music::store::MUSIC_SCHEMA_VERSION;
use crate::paths::Paths;

/// 브라우저 쓰기 한 건의 실패 분류.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BrowserWriteError {
    /// 세션 만료·권한 문제(종료 코드 3).
    #[error("{0}")]
    Auth(String),
    /// 재생목록 최대 크기 도달(남은 항목 건너뜀).
    #[error("{0}")]
    PlaylistFull(String),
    /// 해당 곡을 추가할 수 없어 건너뛴다(`videoNotFound` 등).
    #[error("{0}")]
    Skippable(String),
    /// 일시적 요청 제한·서버 오류·그 밖의 쓰기 실패(부분 실패로 기록).
    #[error("{0}")]
    Failed(String),
}

/// YouTube Music 웹 세션에 쓰기를 수행하는 인터페이스.
///
/// 테스트에서 가짜 구현으로 결정적으로 검증할 수 있도록 CDP 호출을 추상화한다.
#[async_trait]
pub trait YtMusicBrowserWriter: Send {
    /// 곡에 좋아요를 표시한다.
    async fn like(&mut self, video_id: &str) -> Result<(), BrowserWriteError>;
    /// 비공개 플레이리스트를 만들고 새 플레이리스트 ID를 돌려준다.
    async fn create_playlist(
        &mut self,
        title: &str,
        description: &str,
    ) -> Result<String, BrowserWriteError>;
    /// 플레이리스트에 곡을 추가한다.
    async fn add_playlist_item(
        &mut self,
        playlist_id: &str,
        video_id: &str,
    ) -> Result<(), BrowserWriteError>;
}

/// YouTube Music 브라우저 읽기 스냅샷에서 대상 상태를 만든다(순수 함수).
pub fn target_state_from_snapshot(snapshot: &LibrarySnapshot) -> TargetLibraryState {
    let mut state = TargetLibraryState::default();
    for track in &snapshot.likes {
        state.liked_ids.insert(track.key.id().to_string());
    }
    for playlist in &snapshot.playlists {
        let ids = state
            .playlists_by_title
            .entry(playlist.title.clone())
            .or_default();
        if !ids.contains(&playlist.id) {
            ids.push(playlist.id.clone());
        }
        let items: HashSet<String> = playlist
            .items
            .iter()
            .map(|track| track.key.id().to_string())
            .collect();
        state.playlist_items.insert(playlist.id.clone(), items);
    }
    state
}

/// `push --to ytmusic --via browser` 실행 옵션.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YtMusicBrowserPushOptions {
    /// 유형별 최대 쓰기 수.
    pub limit: Option<usize>,
    /// 쓰기 없이 결과만 계산.
    pub dry_run: bool,
}

/// YouTube Music 방향 계획을 브라우저 세션으로 실행한다.
///
/// `options.dry_run`이면 `writer`는 쓰이지 않는다.
pub async fn push_to_ytmusic_browser(
    paths: &Paths,
    writer: Option<&mut dyn YtMusicBrowserWriter>,
    plan: &MusicPlan,
    options: &YtMusicBrowserPushOptions,
    now: DateTime<Utc>,
) -> Result<MusicPushSummary, AppError> {
    let mut summary = MusicPushSummary {
        schema_version: MUSIC_SCHEMA_VERSION,
        to: Service::YtMusic,
        dry_run: options.dry_run,
        likes: MusicTypeCounts::default(),
        playlists: MusicTypeCounts::default(),
        playlist_items: MusicTypeCounts::default(),
    };

    if options.dry_run {
        summary.likes.success = plan.likes_to_add.len();
        summary.playlists.success = plan.playlists_to_create();
        summary.playlist_items.success = plan.items_to_add();
        return Ok(summary);
    }

    let Some(writer) = writer else {
        return Err(AppError::Config(
            "브라우저 쓰기 실행기에 연결되지 않았습니다.".to_string(),
        ));
    };
    let mut journal = Journal::open(paths, now)?;
    let mut created_playlists = music_created_playlists(&journal, Service::YtMusic);

    // 1. 좋아요 추가
    let mut like_writes = 0usize;
    for video_id in &plan.likes_to_add {
        let key = music_like_key(Service::YtMusic, video_id);
        if journal.is_complete(&key) {
            summary.likes.skipped += 1;
            continue;
        }
        if options.limit.is_some_and(|l| like_writes >= l) {
            summary.likes.limit_reached = true;
            break;
        }
        match writer.like(video_id).await {
            Ok(()) => {
                journal.record(&key, JournalStatus::Success, None, now)?;
                summary.likes.success += 1;
                like_writes += 1;
            }
            Err(BrowserWriteError::Auth(reason)) => return Err(AppError::Auth(reason)),
            Err(error @ BrowserWriteError::Skippable(_))
            | Err(error @ BrowserWriteError::PlaylistFull(_)) => {
                journal.record(
                    &key,
                    JournalStatus::Skipped,
                    Some(json!({ "reason": error.to_string() })),
                    now,
                )?;
                summary.likes.skipped += 1;
            }
            Err(BrowserWriteError::Failed(reason)) => {
                journal.record(
                    &key,
                    JournalStatus::Failed,
                    Some(json!({ "reason": reason })),
                    now,
                )?;
                summary.likes.failed += 1;
            }
        }
    }

    // 2. 플레이리스트 생성 및 항목 추가
    let mut pl_writes = 0usize;
    let mut item_writes = 0usize;
    for pl in &plan.playlists {
        let target_pl_id = match &pl.existing_target_id {
            Some(id) => id.clone(),
            None => {
                // 같은 계획을 다시 실행했거나 중간에 끊긴 뒤 이어 실행하면 journal에
                // 기록된 대상 플레이리스트를 재사용한다(중복 생성 방지).
                if let Some(existing_id) = created_playlists.get(&pl.source_id).cloned() {
                    summary.playlists.skipped += 1;
                    existing_id
                } else {
                    if options.limit.is_some_and(|l| pl_writes >= l) {
                        summary.playlists.limit_reached = true;
                        continue;
                    }
                    let pl_key = music_playlist_key(Service::YtMusic, &pl.source_id);
                    match writer.create_playlist(&pl.title, "").await {
                        Ok(new_id) => {
                            journal.record(
                                &pl_key,
                                JournalStatus::Success,
                                Some(json!({ "target_playlist_id": new_id })),
                                now,
                            )?;
                            created_playlists.insert(pl.source_id.clone(), new_id.clone());
                            summary.playlists.success += 1;
                            pl_writes += 1;
                            new_id
                        }
                        Err(BrowserWriteError::Auth(reason)) => {
                            return Err(AppError::Auth(reason));
                        }
                        Err(error) => {
                            journal.record(
                                &pl_key,
                                JournalStatus::Failed,
                                Some(json!({ "reason": error.to_string() })),
                                now,
                            )?;
                            summary.playlists.failed += 1;
                            continue;
                        }
                    }
                }
            }
        };

        let mut playlist_full = false;
        for video_id in &pl.items_to_add {
            let item_key = music_playlist_item_key(Service::YtMusic, &pl.source_id, video_id);
            if journal.is_complete(&item_key) {
                summary.playlist_items.skipped += 1;
                continue;
            }
            if playlist_full {
                journal.record(
                    &item_key,
                    JournalStatus::Skipped,
                    Some(json!({ "reason": "playlistContainsMaximumNumberOfVideos" })),
                    now,
                )?;
                summary.playlist_items.skipped += 1;
                continue;
            }
            if options.limit.is_some_and(|l| item_writes >= l) {
                summary.playlist_items.limit_reached = true;
                break;
            }
            match writer.add_playlist_item(&target_pl_id, video_id).await {
                Ok(()) => {
                    journal.record(&item_key, JournalStatus::Success, None, now)?;
                    summary.playlist_items.success += 1;
                    item_writes += 1;
                }
                Err(BrowserWriteError::Auth(reason)) => return Err(AppError::Auth(reason)),
                Err(BrowserWriteError::PlaylistFull(_)) => {
                    playlist_full = true;
                    journal.record(
                        &item_key,
                        JournalStatus::Skipped,
                        Some(json!({ "reason": "playlistContainsMaximumNumberOfVideos" })),
                        now,
                    )?;
                    summary.playlist_items.skipped += 1;
                }
                Err(error @ BrowserWriteError::Skippable(_)) => {
                    journal.record(
                        &item_key,
                        JournalStatus::Skipped,
                        Some(json!({ "reason": error.to_string() })),
                        now,
                    )?;
                    summary.playlist_items.skipped += 1;
                }
                Err(BrowserWriteError::Failed(reason)) => {
                    journal.record(
                        &item_key,
                        JournalStatus::Failed,
                        Some(json!({ "reason": reason })),
                        now,
                    )?;
                    summary.playlist_items.failed += 1;
                }
            }
        }
    }

    Ok(summary)
}
