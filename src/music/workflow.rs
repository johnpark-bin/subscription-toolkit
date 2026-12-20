//! `stk music` 명령 워크플로우(`pull`, `match`, `review list`, `review apply`).
//!
//! 네트워크·브라우저 호출은 trait([`SpotifyApi`], [`TrackSearcher`]) 뒤에 두어
//! 테스트에서 가짜 구현으로 결정적으로 검증할 수 있게 한다.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::str::FromStr;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::browser::music::YtMusicReader;
use crate::error::AppError;
use crate::music::decide::{Decision, decide};
use crate::music::model::{LibrarySnapshot, Service, Track, TrackKey, merge_search_tracks};
use crate::music::normalize::{normalize_track, search_queries};
use crate::music::store::{
    DecidedBy, MUSIC_SCHEMA_VERSION, ReviewItem, ReviewState, load_music_snapshot, load_pairs,
    load_review, save_music_snapshot, save_pairs, save_review,
};
use crate::paths::Paths;
use crate::spotify::{SpotifyApi, load_spotify_export, read_spotify_library};

/// 곡 후보 검색 추상화(`match` 단계용).
#[async_trait]
pub trait TrackSearcher: Send {
    /// 대상 서비스에서 검색어로 후보 곡 목록을 조회한다.
    async fn search(&mut self, query: &str) -> Result<Vec<Track>, AppError>;
    /// 검색 결과에 포함된 앨범 카드 등을 조회해 추가 후보를 돌려준다.
    async fn search_albums(
        &mut self,
        _source: &Track,
        _query: &str,
    ) -> Result<Vec<Track>, AppError> {
        Ok(Vec::new())
    }
}

/// Spotify Web API 기반 검색기.
pub struct SpotifySearcher<'a> {
    api: &'a dyn SpotifyApi,
}

impl<'a> SpotifySearcher<'a> {
    /// Spotify API 클라이언트를 감싸 검색기를 만든다.
    pub fn new(api: &'a dyn SpotifyApi) -> Self {
        Self { api }
    }
}

#[async_trait]
impl TrackSearcher for SpotifySearcher<'_> {
    async fn search(&mut self, query: &str) -> Result<Vec<Track>, AppError> {
        self.api
            .search_tracks(query, 10)
            .await
            .map_err(AppError::from)
    }
}

/// 브라우저 YouTube Music 기반 검색기.
pub struct YtMusicSearcher<'a> {
    reader: &'a mut dyn YtMusicReader,
}

impl<'a> YtMusicSearcher<'a> {
    /// YouTube Music 리더를 감싸 검색기를 만든다.
    pub fn new(reader: &'a mut dyn YtMusicReader) -> Self {
        Self { reader }
    }
}

#[async_trait]
impl TrackSearcher for YtMusicSearcher<'_> {
    async fn search(&mut self, query: &str) -> Result<Vec<Track>, AppError> {
        self.reader.search(query).await
    }

    async fn search_albums(&mut self, source: &Track, query: &str) -> Result<Vec<Track>, AppError> {
        self.reader.search_albums(source, query).await
    }
}

/// `pull` 실행 결과 요약.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PullSummary {
    /// 스키마 버전.
    pub schema_version: u32,
    /// 읽어 온 서비스.
    pub from: Service,
    /// 좋아요 곡 수.
    pub likes: usize,
    /// 플레이리스트 수.
    pub playlists: usize,
    /// 플레이리스트 내 총 곡 수.
    pub playlist_items: usize,
    /// 지원하지 않아 제외한 항목 수.
    pub unsupported: usize,
    /// 건너뛴 플레이리스트 수.
    pub skipped_playlists: usize,
}

impl PullSummary {
    /// 스냅샷에서 요약을 만든다.
    pub fn from_snapshot(snapshot: &LibrarySnapshot) -> Self {
        Self {
            schema_version: MUSIC_SCHEMA_VERSION,
            from: snapshot.service,
            likes: snapshot.likes.len(),
            playlists: snapshot.playlists.len(),
            playlist_items: snapshot.playlists.iter().map(|p| p.items.len()).sum(),
            unsupported: snapshot.unsupported_count,
            skipped_playlists: snapshot.skipped_playlists.len(),
        }
    }
}

/// Spotify 내보내기 파일/디렉터리에서 스냅샷을 읽어 저장한다.
pub fn pull_spotify_from_export(
    paths: &Paths,
    export_path: &std::path::Path,
    now: DateTime<Utc>,
) -> Result<PullSummary, AppError> {
    let snapshot = load_spotify_export(export_path, now)?;
    save_music_snapshot(paths, &snapshot)?;
    Ok(PullSummary::from_snapshot(&snapshot))
}

/// Spotify Web API에서 스냅샷을 읽어 저장한다.
pub async fn pull_spotify_from_api(
    paths: &Paths,
    api: &dyn SpotifyApi,
    now: DateTime<Utc>,
) -> Result<PullSummary, AppError> {
    let snapshot = read_spotify_library(api, now)
        .await
        .map_err(AppError::from)?;
    save_music_snapshot(paths, &snapshot)?;
    Ok(PullSummary::from_snapshot(&snapshot))
}

/// YouTube Music 브라우저 세션에서 스냅샷을 읽어 저장한다.
pub async fn pull_ytmusic_from_browser(
    paths: &Paths,
    reader: &mut dyn YtMusicReader,
    now: DateTime<Utc>,
) -> Result<PullSummary, AppError> {
    let snapshot = reader.read_library(now).await?;
    save_music_snapshot(paths, &snapshot)?;
    Ok(PullSummary::from_snapshot(&snapshot))
}

/// `match` 실행 요약(`--json` 계약).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MatchSummary {
    /// 스키마 버전.
    pub schema_version: u32,
    /// 대상 서비스.
    pub to: Service,
    /// 이번 실행에서 검색한 곡 수.
    pub searched: usize,
    /// 대상 라이브러리 스냅샷만으로 자동 확정한 곡 수.
    pub local_matched: usize,
    /// 자동 확정된 곡 수.
    pub auto_matched: usize,
    /// 검토 대기로 들어간 곡 수.
    pub review: usize,
    /// 매칭 없음으로 기록된 곡 수.
    pub unmatched: usize,
    /// 이미 쌍이 있어 건너뛴 곡 수.
    pub already_paired: usize,
    /// 아직 검색하지 않고 남은 곡 수.
    pub remaining: usize,
}

/// 외부 에이전트가 보완한 검색어·별칭 힌트.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryHint {
    /// 원본 곡 키(`spotify:...`).
    pub source: String,
    /// 검색에 함께 사용할 대체 쿼리.
    #[serde(default)]
    pub queries: Vec<String>,
    /// 원본 제목의 교차 문자/번역 별칭.
    #[serde(default)]
    pub titles: Vec<String>,
    /// 원본 아티스트의 교차 문자/번역 별칭.
    #[serde(default)]
    pub artists: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct QueryHintsFile {
    schema_version: u32,
    hints: Vec<QueryHint>,
}

/// 원본 곡 키로 조회하는 검색 힌트 테이블.
pub type QueryHintMap = HashMap<TrackKey, QueryHint>;

/// 외부 판정 JSON 파일에서 검색 힌트를 읽는다.
pub fn load_query_hints(path: &Path) -> Result<QueryHintMap, AppError> {
    let raw = std::fs::read_to_string(path).map_err(|err| {
        AppError::Config(format!(
            "검색 힌트 파일을 읽을 수 없습니다({}): {err}",
            path.display()
        ))
    })?;
    let file: QueryHintsFile = serde_json::from_str(&raw).map_err(|err| {
        AppError::Config(format!(
            "검색 힌트 JSON을 해석할 수 없습니다({}): {err}",
            path.display()
        ))
    })?;
    if file.schema_version != 1 {
        return Err(AppError::Config(format!(
            "지원하지 않는 검색 힌트 schema_version: {}",
            file.schema_version
        )));
    }
    let mut out = HashMap::new();
    for hint in file.hints {
        let key = TrackKey::from_str(&hint.source).map_err(|err| {
            AppError::Config(format!(
                "검색 힌트 원본 키가 잘못되었습니다({}): {err}",
                hint.source
            ))
        })?;
        out.insert(key, hint);
    }
    Ok(out)
}

fn apply_query_hint(track: &Track, hint: &QueryHint) -> Track {
    let mut out = track.clone();
    if !hint.titles.is_empty() {
        let mut title = track.title.clone();
        let lower = title.to_lowercase();
        for alias in &hint.titles {
            let alias = alias.trim();
            if !alias.is_empty() && !lower.contains(&alias.to_lowercase()) {
                title = format!("{title} ({alias})");
            }
        }
        out.title = title;
    }
    if !hint.artists.is_empty() {
        // 원본 아티스트를 지우지 않고, 별칭을 같은 본명의 괄호 별칭으로 추가한다.
        // 정규화 시 하나의 별칭 묶음이 되어 원본/힌트 중 일치하는 쪽으로 최대 점수를 낸다.
        let aliases: Vec<String> = hint
            .artists
            .iter()
            .map(|alias| alias.trim().to_string())
            .filter(|alias| !alias.is_empty())
            .collect();
        if out.artists.is_empty() {
            out.artists = aliases;
        } else if let Some(original) = out.artists.first().cloned() {
            for alias in aliases {
                let already_present = out.artists.iter().any(|artist| {
                    artist.to_lowercase() == alias.to_lowercase()
                        || artist
                            .to_lowercase()
                            .contains(&format!("({})", alias.to_lowercase()))
                        || artist
                            .to_lowercase()
                            .contains(&format!("[{}]", alias.to_lowercase()))
                });
                if !already_present {
                    out.artists.push(format!("{original} ({alias})"));
                }
            }
        }
    }
    out
}

/// 검색 힌트를 사용해 원본 스냅샷의 미매칭 곡을 검색·점수화·판정한다.
pub async fn match_tracks_with_hints(
    paths: &Paths,
    target: Service,
    searcher: &mut dyn TrackSearcher,
    limit: Option<usize>,
    now: DateTime<Utc>,
    query_hints: Option<&QueryHintMap>,
) -> Result<MatchSummary, AppError> {
    let source_service = target.opposite();
    let Some(snapshot) = load_music_snapshot(paths, source_service, now)? else {
        return Err(AppError::Config(format!(
            "{source_service} 스냅샷이 없습니다. 먼저 `stk music pull --from {source_service}`를 실행하세요."
        )));
    };

    let unique_tracks = collect_unique_supported_tracks(&snapshot);
    // 대상 라이브러리가 이미 있다면 먼저 그 안에서 후보를 찾는다. 기존에 같은 곡이
    // 있으면 검색 요청 없이 쌍으로 확정해 작업 수를 줄인다.
    let target_snapshot = load_music_snapshot(paths, target, now)?;
    let local_index = target_snapshot.as_ref().map(build_local_candidate_index);
    let mut pairs = load_pairs(paths)?;
    let mut review_store = load_review(paths, now)?;

    let mut already_paired = 0usize;
    let mut pending = Vec::new();
    for track in unique_tracks {
        if pairs.find_pair(&track.key, target).is_some() {
            already_paired += 1;
            continue;
        }
        if pairs.is_rejected(&track.key, target) || review_store.has_item(&track.key, target) {
            continue;
        }
        pending.push(track);
    }

    let total_pending = pending.len();
    let run_count = limit.map_or(total_pending, |l| l.min(total_pending));
    let mut searched = 0usize;
    let mut local_matched = 0usize;
    let mut auto_matched = 0usize;
    let mut review = 0usize;
    let mut unmatched = 0usize;
    let mut processed = 0usize;

    for track in pending.into_iter().take(run_count) {
        processed += 1;
        let scoring_track = query_hints
            .and_then(|hints| hints.get(&track.key))
            .map_or_else(|| track.clone(), |hint| apply_query_hint(&track, hint));
        let local_candidates = local_index
            .as_ref()
            .map(|index| local_title_candidates(index, &scoring_track))
            .unwrap_or_default();
        if !local_candidates.is_empty()
            && let Decision::AutoMatched(winner) = decide(&scoring_track, &local_candidates)
        {
            pairs.upsert_pair(
                &track.key,
                &winner.track.key,
                DecidedBy::Heuristic,
                Some(winner.score),
                now,
            );
            review_store.remove_item(&track.key, target, now);
            auto_matched += 1;
            local_matched += 1;
            save_pairs(paths, &pairs)?;
            save_review(paths, &review_store)?;
            continue;
        }

        let mut queries: Vec<String> = Vec::new();
        let mut push_query = |query: String| {
            let trimmed = query.trim();
            if !trimmed.is_empty() && !queries.iter().any(|q| q == trimmed) && queries.len() < 3 {
                queries.push(trimmed.to_string());
            }
        };
        if let Some(hint) = query_hints.and_then(|hints| hints.get(&track.key)) {
            for query in &hint.queries {
                push_query(query.clone());
            }
        }
        for query in search_queries(&track, target) {
            push_query(query);
        }
        drop(push_query);
        let mut candidates = local_candidates;
        for query in queries {
            let found = searcher.search(&query).await?;
            if !found.is_empty() {
                candidates = merge_search_tracks(candidates, found);
            }
            if matches!(
                decide(&scoring_track, &candidates),
                Decision::AutoMatched(_)
            ) {
                break;
            }
            let album_found = searcher.search_albums(&scoring_track, &query).await?;
            if !album_found.is_empty() {
                candidates = merge_search_tracks(candidates, album_found);
            }
            // 후보가 노이즈뿐이면 다음 쿼리도 실행해 원본/힌트/앨범 쿼리 결과를 합친다.
            if matches!(
                decide(&scoring_track, &candidates),
                Decision::AutoMatched(_)
            ) {
                break;
            }
        }
        searched += 1;

        match decide(&scoring_track, &candidates) {
            Decision::AutoMatched(winner) => {
                pairs.upsert_pair(
                    &track.key,
                    &winner.track.key,
                    DecidedBy::Heuristic,
                    Some(winner.score),
                    now,
                );
                review_store.remove_item(&track.key, target, now);
                auto_matched += 1;
            }
            Decision::Review(cands) => {
                review_store.upsert_item(
                    ReviewItem {
                        source: track,
                        target_service: target,
                        state: ReviewState::Review,
                        candidates: cands,
                        updated_at: now,
                    },
                    now,
                );
                review += 1;
            }
            Decision::Unmatched(cands) => {
                review_store.upsert_item(
                    ReviewItem {
                        source: track,
                        target_service: target,
                        state: ReviewState::Unmatched,
                        candidates: cands,
                        updated_at: now,
                    },
                    now,
                );
                unmatched += 1;
            }
        }

        // 중단 후 재실행 시 이어서 진행하도록 곡마다 저장한다.
        save_pairs(paths, &pairs)?;
        save_review(paths, &review_store)?;
    }

    Ok(MatchSummary {
        schema_version: MUSIC_SCHEMA_VERSION,
        to: target,
        searched,
        local_matched,
        auto_matched,
        review,
        unmatched,
        already_paired,
        remaining: total_pending.saturating_sub(processed),
    })
}

/// 검색 힌트 없이 원본 스냅샷에서 아직 쌍/거절/검토 상태가 없는 곡을 검색해 점수화·판정한다.
pub async fn match_tracks(
    paths: &Paths,
    target: Service,
    searcher: &mut dyn TrackSearcher,
    limit: Option<usize>,
    now: DateTime<Utc>,
) -> Result<MatchSummary, AppError> {
    match_tracks_with_hints(paths, target, searcher, limit, now, None).await
}

struct LocalCandidateIndex {
    tracks: Vec<Track>,
    by_title_token: HashMap<String, Vec<usize>>,
}

fn build_local_candidate_index(snapshot: &LibrarySnapshot) -> LocalCandidateIndex {
    let tracks = collect_unique_supported_tracks(snapshot);
    let mut by_title_token: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, track) in tracks.iter().enumerate() {
        let norm = normalize_track(track);
        for token in norm.main_title.split_whitespace() {
            by_title_token
                .entry(token.to_string())
                .or_default()
                .push(index);
        }
    }
    LocalCandidateIndex {
        tracks,
        by_title_token,
    }
}

/// 본제목 토큰이 겹치는 대상 라이브러리 곡을 후보로 추린다.
fn local_title_candidates(index: &LocalCandidateIndex, source: &Track) -> Vec<Track> {
    let norm = normalize_track(source);
    let mut indices: Vec<usize> = Vec::new();
    for token in norm.main_title.split_whitespace() {
        if let Some(found) = index.by_title_token.get(token) {
            indices.extend(found.iter().copied());
        }
    }
    indices.sort_unstable();
    indices.dedup();
    indices
        .into_iter()
        .map(|i| index.tracks[i].clone())
        .collect()
}

/// 스냅샷의 좋아요 + 플레이리스트에서 지원되는 고유 곡을 순서대로 모은다.
pub fn collect_unique_supported_tracks(snapshot: &LibrarySnapshot) -> Vec<Track> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for track in snapshot
        .likes
        .iter()
        .chain(snapshot.playlists.iter().flat_map(|p| p.items.iter()))
    {
        if track.is_supported() && seen.insert(track.key.clone()) {
            out.push(track.clone());
        }
    }
    out
}

/// `stk music review list --json` 출력 항목.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReviewListOutput {
    /// 스키마 버전.
    pub schema_version: u32,
    /// 대상 서비스.
    pub to: Service,
    /// 검토 항목 목록.
    pub items: Vec<ReviewListItem>,
}

/// `review list`의 개별 항목.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReviewListItem {
    /// 원본 곡 정보.
    pub source: Track,
    /// 상태(`review` 또는 `unmatched`).
    pub state: ReviewState,
    /// 후보 목록.
    pub candidates: Vec<ReviewListCandidate>,
}

/// `review list`의 후보 항목(스펙 7.5 평탄화 형태).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReviewListCandidate {
    /// 후보 곡 키.
    pub key: TrackKey,
    /// 후보 제목.
    pub title: String,
    /// 후보 아티스트.
    pub artists: Vec<String>,
    /// 후보 앨범.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    /// 후보 재생 길이(ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// 후보 종류.
    pub kind: crate::music::model::TrackKind,
    /// 점수.
    pub score: f64,
    /// 점수 근거.
    pub reasons: Vec<String>,
}

/// 대상 서비스 기준 검토 대기 목록을 만든다.
pub fn review_list(
    paths: &Paths,
    to: Service,
    now: DateTime<Utc>,
) -> Result<ReviewListOutput, AppError> {
    let store = load_review(paths, now)?;
    let items = store
        .items
        .into_iter()
        .filter(|item| item.target_service == to)
        .map(|item| ReviewListItem {
            source: item.source,
            state: item.state,
            candidates: item
                .candidates
                .into_iter()
                .map(|c| ReviewListCandidate {
                    key: c.track.key,
                    title: c.track.title,
                    artists: c.track.artists,
                    album: c.track.album,
                    duration_ms: c.track.duration_ms,
                    kind: c.track.kind,
                    score: c.score,
                    reasons: c.reasons,
                })
                .collect(),
        })
        .collect();

    Ok(ReviewListOutput {
        schema_version: MUSIC_SCHEMA_VERSION,
        to,
        items,
    })
}

/// `stk music review apply --file` 입력 파일.
#[derive(Debug, Clone, Deserialize)]
pub struct ReviewDecisionFile {
    /// 스키마 버전(선택).
    #[serde(default)]
    pub schema_version: Option<u32>,
    /// 판정 항목 목록.
    pub decisions: Vec<RawReviewDecision>,
}

/// 개별 검토 판정 입력.
#[derive(Debug, Clone, Deserialize)]
pub struct RawReviewDecision {
    /// 원본 곡 키 문자열.
    pub source: String,
    /// 동작(`accept` 또는 `reject`).
    pub action: String,
    /// `accept` 시 대상 곡 키 문자열.
    #[serde(default)]
    pub target: Option<String>,
}

/// 거부된 판정 항목 사유.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RejectedDecision {
    /// 입력 원본 키.
    pub source: String,
    /// 거부 사유.
    pub reason: String,
}

/// `review apply` 실행 결과.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewApplyOutput {
    /// 스키마 버전.
    pub schema_version: u32,
    /// `accept`로 저장된 수.
    pub accepted: usize,
    /// `reject`로 기록된 수.
    pub rejected_count: usize,
    /// 검증 실패로 거부된 항목과 사유.
    pub invalid: Vec<RejectedDecision>,
}

/// 판정 파일 JSON을 검증·반영한다(부분 실패 시 유효 항목을 저장하고 `invalid`에 사유를 담는다).
pub fn review_apply(
    paths: &Paths,
    json_bytes: &[u8],
    now: DateTime<Utc>,
) -> Result<ReviewApplyOutput, AppError> {
    let file: ReviewDecisionFile = serde_json::from_slice(json_bytes)
        .map_err(|err| AppError::json("판정 파일 JSON 해석 실패", err))?;

    let mut pairs = load_pairs(paths)?;
    let mut review_store = load_review(paths, now)?;
    let mut accepted = 0usize;
    let mut rejected_count = 0usize;
    let mut invalid = Vec::new();

    for decision in file.decisions {
        let source = match TrackKey::from_str(&decision.source) {
            Ok(key) => key,
            Err(err) => {
                invalid.push(RejectedDecision {
                    source: decision.source,
                    reason: err.to_string(),
                });
                continue;
            }
        };
        let expected_target = source.service().opposite();

        match decision.action.as_str() {
            "accept" => {
                let Some(raw_target) = decision.target.as_deref() else {
                    invalid.push(RejectedDecision {
                        source: decision.source,
                        reason: "accept 판정에는 target 곡 키가 필요합니다.".to_string(),
                    });
                    continue;
                };
                let target = match TrackKey::from_str(raw_target) {
                    Ok(key) => key,
                    Err(err) => {
                        invalid.push(RejectedDecision {
                            source: decision.source,
                            reason: format!("target 형식 오류: {err}"),
                        });
                        continue;
                    }
                };
                if target.service() != expected_target {
                    invalid.push(RejectedDecision {
                        source: decision.source,
                        reason: format!(
                            "방향이 맞지 않습니다. {expected_target} 곡 키여야 합니다: {raw_target}"
                        ),
                    });
                    continue;
                }
                pairs.upsert_pair(&source, &target, DecidedBy::Review, None, now);
                review_store.remove_item(&source, expected_target, now);
                accepted += 1;
            }
            "reject" => {
                pairs.upsert_rejected(&source, expected_target, now);
                review_store.remove_item(&source, expected_target, now);
                rejected_count += 1;
            }
            other => {
                invalid.push(RejectedDecision {
                    source: decision.source,
                    reason: format!(
                        "알 수 없는 action입니다('{other}'). accept 또는 reject여야 합니다."
                    ),
                });
            }
        }
    }

    save_pairs(paths, &pairs)?;
    save_review(paths, &review_store)?;

    Ok(ReviewApplyOutput {
        schema_version: MUSIC_SCHEMA_VERSION,
        accepted,
        rejected_count,
        invalid,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music::model::TrackKind;
    use crate::music::score::score_candidate;

    fn track(key: &str, title: &str, artists: Vec<&str>) -> Track {
        Track {
            key: TrackKey::spotify(key).expect("키"),
            title: title.into(),
            artists: artists.into_iter().map(str::to_string).collect(),
            album: Some("Album".into()),
            duration_ms: Some(215_000),
            isrc: None,
            kind: TrackKind::Song,
            added_at: None,
            play_count: None,
        }
    }

    #[test]
    fn query_hint_preserves_original_artist_and_matches_best_alias() {
        let source = track("spHint", "Merry Christmas", vec!["Ryuichi Sakamoto"]);
        let hint = QueryHint {
            source: "spotify:spHint".into(),
            queries: vec!["坂本龍一 メリクリ".into()],
            titles: vec![],
            artists: vec!["坂本龍一".into()],
        };
        let hinted = apply_query_hint(&source, &hint);
        assert!(
            hinted.artists.iter().any(|a| a == "Ryuichi Sakamoto"),
            "원본 아티스트가 보존되어야 한다: {:?}",
            hinted.artists
        );
        assert!(
            hinted.artists.iter().any(|a| a.contains("坂本龍一")),
            "힌트 아티스트가 추가되어야 한다: {:?}",
            hinted.artists
        );
        let candidate = Track {
            key: TrackKey::ytmusic("ytHint").expect("키"),
            title: "Merry Christmas".into(),
            artists: vec!["坂本龍一".into()],
            album: Some("Album".into()),
            duration_ms: Some(215_000),
            isrc: None,
            kind: TrackKind::Song,
            added_at: None,
            play_count: None,
        };
        let scored = score_candidate(&hinted, &candidate);
        assert!(
            scored.reasons.iter().any(|r| r.starts_with("artist 1.00")),
            "별칭 최댓값 매칭이어야 한다: {:?}",
            scored.reasons
        );
        assert!(scored.score >= 0.99, "score={}", scored.score);
    }
}
