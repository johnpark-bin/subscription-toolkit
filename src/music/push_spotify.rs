//! Spotify(`--to spotify`) 대상 상태 조회와 쓰기 실행기.
//!
//! [`SpotifyApi`]를 통해 Liked Songs(`PUT /me/library`, 40개 배치)와
//! 비공개 플레이리스트 생성(`POST /me/playlists`)·항목 추가(`POST /playlists/{id}/items`, 100개 배치)를
//! 수행한다. 일일 쿼터 장부는 쓰지 않으며(A8), `429`는 클라이언트의 `Retry-After` 재시도를 따른다.
//! 삭제 요청은 보내지 않는다(추가 전용).

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use serde_json::json;

use crate::error::AppError;
use crate::migrate::journal::{Journal, JournalStatus};
use crate::music::model::Service;
use crate::music::plan::{
    MusicPlan, MusicPushSummary, MusicTypeCounts, TargetLibraryState, music_like_key,
    music_playlist_item_key, music_playlist_key,
};
use crate::music::store::MUSIC_SCHEMA_VERSION;
use crate::paths::Paths;
use crate::spotify::{MAX_ADD_PLAYLIST_URIS, MAX_SAVE_LIBRARY_URIS, SpotifyApi};

/// Spotify 대상 계정의 좋아요·플레이리스트·항목 상태를 읽는다.
pub async fn fetch_spotify_target_state(
    api: &dyn SpotifyApi,
) -> Result<TargetLibraryState, AppError> {
    let mut state = TargetLibraryState::default();
    let (liked, _) = api.list_saved_tracks().await.map_err(AppError::from)?;
    for track in liked {
        state.liked_ids.insert(track.key.id().to_string());
    }

    let playlists = api.list_playlists().await.map_err(AppError::from)?;
    for pl in playlists {
        state
            .playlists_by_title
            .entry(pl.name)
            .or_default()
            .push(pl.id.clone());
        match api.list_playlist_items(&pl.id).await {
            Ok((items, _)) => {
                let set: HashSet<String> =
                    items.into_iter().map(|t| t.key.id().to_string()).collect();
                state.playlist_items.insert(pl.id, set);
            }
            Err(err) if err.is_not_found() || err.is_forbidden() => {
                // 에디토리얼/비소유 플레이리스트는 건너뛴다.
                continue;
            }
            Err(err) => return Err(AppError::from(err)),
        }
    }

    Ok(state)
}

/// `push --to spotify` 실행 옵션.
#[derive(Debug, Clone)]
pub struct SpotifyPushOptions {
    /// 유형별 최대 쓰기 곡 수.
    pub limit: Option<usize>,
    /// 쓰기 없이 결과만 계산.
    pub dry_run: bool,
}

/// Spotify 방향으로 계획을 실행한다.
pub async fn push_to_spotify(
    paths: &Paths,
    api: &dyn SpotifyApi,
    plan: &MusicPlan,
    options: &SpotifyPushOptions,
    now: DateTime<Utc>,
) -> Result<MusicPushSummary, AppError> {
    let mut summary = MusicPushSummary {
        schema_version: MUSIC_SCHEMA_VERSION,
        to: Service::Spotify,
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

    // 1. 좋아요 저장(40개 배치)
    let mut pending_likes = Vec::new();
    for track_id in &plan.likes_to_add {
        let key = music_like_key(Service::Spotify, track_id);
        if journal.is_complete(&key) {
            summary.likes.skipped += 1;
            continue;
        }
        if options.limit.is_some_and(|l| pending_likes.len() >= l) {
            summary.likes.limit_reached = true;
            break;
        }
        pending_likes.push(track_id.clone());
    }

    for chunk in pending_likes.chunks(MAX_SAVE_LIBRARY_URIS) {
        match api.save_tracks(chunk).await {
            Ok(()) => {
                for track_id in chunk {
                    let key = music_like_key(Service::Spotify, track_id);
                    journal.record(&key, JournalStatus::Success, None, now)?;
                }
                summary.likes.success += chunk.len();
            }
            Err(err) if err.is_auth() || err.is_rate_limited() => {
                return Err(AppError::from(err));
            }
            Err(err) if err.is_not_found() => {
                for track_id in chunk {
                    let key = music_like_key(Service::Spotify, track_id);
                    journal.record(
                        &key,
                        JournalStatus::Skipped,
                        Some(json!({ "reason": err.to_string() })),
                        now,
                    )?;
                }
                summary.likes.skipped += chunk.len();
            }
            Err(err) => {
                for track_id in chunk {
                    let key = music_like_key(Service::Spotify, track_id);
                    journal.record(
                        &key,
                        JournalStatus::Failed,
                        Some(json!({ "reason": err.to_string() })),
                        now,
                    )?;
                }
                summary.likes.failed += chunk.len();
            }
        }
    }

    // 2. 플레이리스트 생성 및 항목 추가(100개 배치)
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
                let pl_key = music_playlist_key(Service::Spotify, &pl.source_id);
                match api.create_playlist(&pl.title, None).await {
                    Ok(created) => {
                        journal.record(
                            &pl_key,
                            JournalStatus::Success,
                            Some(json!({ "target_playlist_id": created.id })),
                            now,
                        )?;
                        summary.playlists.success += 1;
                        pl_writes += 1;
                        created.id
                    }
                    Err(err) if err.is_auth() || err.is_rate_limited() => {
                        return Err(AppError::from(err));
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

        let mut pending_items = Vec::new();
        for track_id in &pl.items_to_add {
            let item_key = music_playlist_item_key(Service::Spotify, &pl.source_id, track_id);
            if journal.is_complete(&item_key) {
                summary.playlist_items.skipped += 1;
                continue;
            }
            if options
                .limit
                .is_some_and(|l| item_writes + pending_items.len() >= l)
            {
                summary.playlist_items.limit_reached = true;
                break;
            }
            pending_items.push(track_id.clone());
        }

        for chunk in pending_items.chunks(MAX_ADD_PLAYLIST_URIS) {
            match api.add_playlist_items(&target_pl_id, chunk).await {
                Ok(()) => {
                    for track_id in chunk {
                        let item_key =
                            music_playlist_item_key(Service::Spotify, &pl.source_id, track_id);
                        journal.record(&item_key, JournalStatus::Success, None, now)?;
                    }
                    summary.playlist_items.success += chunk.len();
                    item_writes += chunk.len();
                }
                Err(err) if err.is_auth() || err.is_rate_limited() => {
                    return Err(AppError::from(err));
                }
                Err(err) if err.is_not_found() => {
                    for track_id in chunk {
                        let item_key =
                            music_playlist_item_key(Service::Spotify, &pl.source_id, track_id);
                        journal.record(
                            &item_key,
                            JournalStatus::Skipped,
                            Some(json!({ "reason": err.to_string() })),
                            now,
                        )?;
                    }
                    summary.playlist_items.skipped += chunk.len();
                }
                Err(err) => {
                    for track_id in chunk {
                        let item_key =
                            music_playlist_item_key(Service::Spotify, &pl.source_id, track_id);
                        journal.record(
                            &item_key,
                            JournalStatus::Failed,
                            Some(json!({ "reason": err.to_string() })),
                            now,
                        )?;
                    }
                    summary.playlist_items.failed += chunk.len();
                }
            }
        }
    }

    Ok(summary)
}
