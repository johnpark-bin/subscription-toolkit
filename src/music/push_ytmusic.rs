//! YouTube Music(`--to ytmusic`) 대상 상태 조회와 쓰기 실행기.
//!
//! YouTube Data API v3(`YouTubeApi`)를 사용하고 기존 `data/journal.jsonl`과
//! `data/quota.json`을 공유한다. 검색(`search.list`)이나 삭제 요청은 쓰지 않는다.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use serde_json::json;

use crate::error::AppError;
use crate::migrate::journal::{Journal, JournalStatus};
use crate::migrate::quota::QuotaLedger;
use crate::music::model::Service;
use crate::music::plan::{
    MusicPlan, MusicPushSummary, MusicTypeCounts, TargetLibraryState, music_like_key,
    music_playlist_item_key, music_playlist_key,
};
use crate::music::store::MUSIC_SCHEMA_VERSION;
use crate::paths::Paths;
use crate::youtube::{Privacy, YouTubeApi};

/// YouTube 대상 계정의 좋아요·플레이리스트·항목 상태를 읽는다.
pub async fn fetch_ytmusic_target_state(
    api: &dyn YouTubeApi,
) -> Result<TargetLibraryState, AppError> {
    let mut state = TargetLibraryState::default();
    let liked = api.list_liked_videos().await?;
    for video in liked {
        state.liked_ids.insert(video.video_id);
    }

    let playlists = api.list_playlists().await?;
    for pl in playlists {
        state
            .playlists_by_title
            .entry(pl.title)
            .or_default()
            .push(pl.id.clone());
        let items = api.list_playlist_items(&pl.id).await?;
        let set: HashSet<String> = items.into_iter().map(|i| i.video_id).collect();
        state.playlist_items.insert(pl.id, set);
    }

    Ok(state)
}

/// `push --to ytmusic` 실행 옵션.
#[derive(Debug, Clone)]
pub struct YtMusicPushOptions {
    /// 유형별 최대 쓰기 수.
    pub limit: Option<usize>,
    /// 하루 쿼터 예산(units).
    pub budget: u64,
    /// 쓰기 1회 단가 override.
    pub write_cost: Option<u64>,
    /// 쓰기 없이 결과만 계산.
    pub dry_run: bool,
}

/// YouTube Music 방향으로 계획을 실행한다.
pub async fn push_to_ytmusic(
    paths: &Paths,
    api: &dyn YouTubeApi,
    plan: &MusicPlan,
    options: &YtMusicPushOptions,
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

    let mut journal = Journal::open(paths, now)?;
    let mut ledger = QuotaLedger::open_with_cost(paths, options.budget, options.write_cost, now)?;
    let cost = ledger.write_cost();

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
        ledger.reserve(cost)?;
        match api.like(video_id).await {
            Ok(()) => {
                journal.record(&key, JournalStatus::Success, None, now)?;
                summary.likes.success += 1;
                like_writes += 1;
            }
            Err(err) if err.is_quota() => {
                ledger.mark_exhausted()?;
                return Err(AppError::Quota(err.to_string()));
            }
            Err(err) if err.is_auth() => {
                return Err(AppError::Auth(err.to_string()));
            }
            Err(err) if is_skippable_youtube_like_error(&err) => {
                journal.record(
                    &key,
                    JournalStatus::Skipped,
                    Some(json!({ "reason": err.to_string() })),
                    now,
                )?;
                summary.likes.skipped += 1;
            }
            Err(err) => {
                journal.record(
                    &key,
                    JournalStatus::Failed,
                    Some(json!({ "reason": err.to_string() })),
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
                if options.limit.is_some_and(|l| pl_writes >= l) {
                    summary.playlists.limit_reached = true;
                    continue;
                }
                let pl_key = music_playlist_key(Service::YtMusic, &pl.source_id);
                ledger.reserve(cost)?;
                match api.create_playlist(&pl.title, "", Privacy::Private).await {
                    Ok(new_id) => {
                        journal.record(
                            &pl_key,
                            JournalStatus::Success,
                            Some(json!({ "target_playlist_id": new_id })),
                            now,
                        )?;
                        summary.playlists.success += 1;
                        pl_writes += 1;
                        new_id
                    }
                    Err(err) if err.is_quota() => {
                        ledger.mark_exhausted()?;
                        return Err(AppError::Quota(err.to_string()));
                    }
                    Err(err) if err.is_auth() => {
                        return Err(AppError::Auth(err.to_string()));
                    }
                    Err(err) => {
                        journal.record(
                            &pl_key,
                            JournalStatus::Failed,
                            Some(json!({ "reason": err.to_string() })),
                            now,
                        )?;
                        summary.playlists.failed += 1;
                        continue;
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
            ledger.reserve(cost)?;
            match api.add_playlist_item(&target_pl_id, video_id).await {
                Ok(()) => {
                    journal.record(&item_key, JournalStatus::Success, None, now)?;
                    summary.playlist_items.success += 1;
                    item_writes += 1;
                }
                Err(err) if err.is_quota() => {
                    ledger.mark_exhausted()?;
                    return Err(AppError::Quota(err.to_string()));
                }
                Err(err) if err.is_auth() => {
                    return Err(AppError::Auth(err.to_string()));
                }
                Err(crate::youtube::ApiError::PlaylistFull) => {
                    playlist_full = true;
                    journal.record(
                        &item_key,
                        JournalStatus::Skipped,
                        Some(json!({ "reason": "playlistContainsMaximumNumberOfVideos" })),
                        now,
                    )?;
                    summary.playlist_items.skipped += 1;
                }
                Err(err) if is_skippable_youtube_item_error(&err) => {
                    journal.record(
                        &item_key,
                        JournalStatus::Skipped,
                        Some(json!({ "reason": err.to_string() })),
                        now,
                    )?;
                    summary.playlist_items.skipped += 1;
                }
                Err(err) => {
                    journal.record(
                        &item_key,
                        JournalStatus::Failed,
                        Some(json!({ "reason": err.to_string() })),
                        now,
                    )?;
                    summary.playlist_items.failed += 1;
                }
            }
        }
    }

    Ok(summary)
}

fn is_skippable_youtube_like_error(err: &crate::youtube::ApiError) -> bool {
    matches!(
        err,
        crate::youtube::ApiError::NotFound(_) | crate::youtube::ApiError::Forbidden(_)
    )
}

fn is_skippable_youtube_item_error(err: &crate::youtube::ApiError) -> bool {
    matches!(
        err,
        crate::youtube::ApiError::NotFound(_) | crate::youtube::ApiError::Unsupported(_)
    )
}
