//! `stk music status` 진행 상태 집계(네트워크 없음).

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::error::AppError;
use crate::migrate::journal::Journal;
use crate::music::model::Service;
use crate::music::plan::{music_like_key, music_playlist_item_key};
use crate::music::store::{
    MUSIC_SCHEMA_VERSION, PairsStore, ReviewState, ReviewStore, load_music_snapshot, load_pairs,
    load_review, prune_expired_music_data,
};
use crate::music::workflow::collect_unique_supported_tracks;
use crate::paths::Paths;

/// 방향 하나의 진행 상태 요약.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DirectionStatus {
    /// 대상 서비스.
    pub to: Service,
    /// 원본 스냅샷 보유 여부.
    pub has_snapshot: bool,
    /// 지원되는 고유 원본 곡 수.
    pub total: usize,
    /// 확정 쌍이 있는 곡 수.
    pub paired: usize,
    /// 검토 대기 곡 수.
    pub review: usize,
    /// 매칭 없음(검토 파일 내) 곡 수.
    pub unmatched: usize,
    /// 거절(대응 곡 없음 판정) 곡 수.
    pub rejected: usize,
    /// 아직 검색하지 않은 곡 수.
    pub unsearched: usize,
    /// journal 기준 아직 완료되지 않은 확정 곡 쓰기 수(좋아요 + 플레이리스트 항목).
    pub remaining_writes: usize,
}

/// `stk music status --json` 출력 모델.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MusicStatusReport {
    /// 스키마 버전.
    pub schema_version: u32,
    /// 정리된 만료 파일/항목 수.
    pub pruned_expired: usize,
    /// 전체 확정 쌍 수(양방향 공유).
    pub total_pairs: usize,
    /// Spotify → YouTube Music 상태.
    pub to_ytmusic: DirectionStatus,
    /// YouTube Music → Spotify 상태.
    pub to_spotify: DirectionStatus,
}

/// 저장된 스냅샷·쌍·검토·journal로 음악 동기화 상태를 집계한다.
pub fn build_music_status(
    paths: &Paths,
    now: DateTime<Utc>,
) -> Result<MusicStatusReport, AppError> {
    let pruned_expired = prune_expired_music_data(paths, now)?;
    let pairs = load_pairs(paths)?;
    let review = load_review(paths, now)?;
    let journal = Journal::open(paths, now)?;

    let to_ytmusic = build_direction(paths, Service::YtMusic, &pairs, &review, &journal, now)?;
    let to_spotify = build_direction(paths, Service::Spotify, &pairs, &review, &journal, now)?;

    Ok(MusicStatusReport {
        schema_version: MUSIC_SCHEMA_VERSION,
        pruned_expired,
        total_pairs: pairs.pairs.len(),
        to_ytmusic,
        to_spotify,
    })
}

fn build_direction(
    paths: &Paths,
    to: Service,
    pairs: &PairsStore,
    review: &ReviewStore,
    journal: &Journal,
    now: DateTime<Utc>,
) -> Result<DirectionStatus, AppError> {
    let source_service = to.opposite();
    let Some(snapshot) = load_music_snapshot(paths, source_service, now)? else {
        return Ok(DirectionStatus {
            to,
            has_snapshot: false,
            total: 0,
            paired: 0,
            review: 0,
            unmatched: 0,
            rejected: 0,
            unsearched: 0,
            remaining_writes: 0,
        });
    };

    let unique = collect_unique_supported_tracks(&snapshot);
    let total = unique.len();
    let mut paired = 0usize;
    let mut review_count = 0usize;
    let mut unmatched = 0usize;
    let mut rejected = 0usize;
    let mut unsearched = 0usize;

    for track in &unique {
        if pairs.find_pair(&track.key, to).is_some() {
            paired += 1;
        } else if pairs.is_rejected(&track.key, to) {
            rejected += 1;
        } else if let Some(item) = review
            .items
            .iter()
            .find(|i| i.source.key == track.key && i.target_service == to)
        {
            match item.state {
                ReviewState::Review => review_count += 1,
                ReviewState::Unmatched => unmatched += 1,
            }
        } else {
            unsearched += 1;
        }
    }

    let mut remaining_writes = 0usize;
    for track in snapshot.likes.iter().filter(|t| t.is_supported()) {
        if let Some(target_key) = pairs.find_pair(&track.key, to)
            && !journal.is_complete(&music_like_key(to, target_key.id()))
        {
            remaining_writes += 1;
        }
    }
    for pl in &snapshot.playlists {
        for track in pl.items.iter().filter(|t| t.is_supported()) {
            if let Some(target_key) = pairs.find_pair(&track.key, to)
                && !journal.is_complete(&music_playlist_item_key(to, &pl.id, target_key.id()))
            {
                remaining_writes += 1;
            }
        }
    }

    Ok(DirectionStatus {
        to,
        has_snapshot: true,
        total,
        paired,
        review: review_count,
        unmatched,
        rejected,
        unsearched,
        remaining_writes,
    })
}
