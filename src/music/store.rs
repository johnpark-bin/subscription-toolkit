//! 음악 라이브러리 스냅샷, 확정 쌍, 검토 대기 저장소(`data/music/`).
//!
//! - 스냅샷(`library.json`)과 검토 항목(`review.json`)은 30일이 지나면 로드 시 삭제한다.
//! - 확정 쌍(`pairs.json`)은 곡 키와 판정 정보(`decided_by`, 시각, 점수)만 보관한다.
//! - 모든 쓰기는 [`Paths::write_atomic`]으로 원자적으로 저장하고 `0600`/`0700` 권한을 적용한다.

use std::fs;
use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::error::AppError;
use crate::music::model::{LibrarySnapshot, Service, Track, TrackKey};
use crate::music::score::ScoredCandidate;
use crate::paths::Paths;

/// 저장소 스키마 버전.
pub const MUSIC_SCHEMA_VERSION: u32 = 1;
/// 스냅샷·검토 항목 최대 보관 기간(일).
pub const MUSIC_RETENTION_DAYS: i64 = 30;

/// 쌍 확정 주체.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DecidedBy {
    /// 휴리스틱 점수 자동 확정.
    Heuristic,
    /// 외부 검토 판정(`review apply`).
    Review,
}

/// 확정된 곡 쌍(메타데이터 없이 ID와 판정 정보만 보관한다).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairEntry {
    /// Spotify 곡 키.
    pub spotify: TrackKey,
    /// YouTube Music 곡 키.
    pub ytmusic: TrackKey,
    /// 확정 주체.
    pub decided_by: DecidedBy,
    /// 휴리스틱 점수(직접 지정 시 `None` 가능).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    /// 확정 시각.
    pub decided_at: DateTime<Utc>,
}

impl PairEntry {
    /// 원본 곡 키에 대응하는 반대쪽 곡 키를 돌려준다.
    pub fn target_for(&self, source: &TrackKey, target_service: Service) -> Option<&TrackKey> {
        match (source.service(), target_service) {
            (Service::Spotify, Service::YtMusic) if &self.spotify == source => Some(&self.ytmusic),
            (Service::YtMusic, Service::Spotify) if &self.ytmusic == source => Some(&self.spotify),
            _ => None,
        }
    }
}

/// 거절("대응 곡 없음") 판정 기록.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejectedEntry {
    /// 원본 곡 키.
    pub source: TrackKey,
    /// 대상 서비스.
    pub target_service: Service,
    /// 판정 시각.
    pub decided_at: DateTime<Utc>,
}

/// 확정 쌍·거절 저장소(`data/music/pairs.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairsStore {
    /// 스키마 버전.
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// 확정된 곡 쌍 목록.
    #[serde(default)]
    pub pairs: Vec<PairEntry>,
    /// 거절 판정 목록.
    #[serde(default)]
    pub rejected: Vec<RejectedEntry>,
}

fn default_schema_version() -> u32 {
    MUSIC_SCHEMA_VERSION
}

impl Default for PairsStore {
    fn default() -> Self {
        Self {
            schema_version: MUSIC_SCHEMA_VERSION,
            pairs: Vec::new(),
            rejected: Vec::new(),
        }
    }
}

impl PairsStore {
    /// 양방향으로 확정 쌍을 조회한다.
    pub fn find_pair(&self, source: &TrackKey, target_service: Service) -> Option<TrackKey> {
        self.pairs
            .iter()
            .find_map(|entry| entry.target_for(source, target_service).cloned())
    }

    /// 거절 판정이 있는지 확인한다.
    pub fn is_rejected(&self, source: &TrackKey, target_service: Service) -> bool {
        self.rejected
            .iter()
            .any(|r| &r.source == source && r.target_service == target_service)
    }

    /// 확정 쌍을 추가하거나 갱신한다(같은 원본 키에 대한 기존 거절은 제거한다).
    pub fn upsert_pair(
        &mut self,
        source: &TrackKey,
        target: &TrackKey,
        decided_by: DecidedBy,
        score: Option<f64>,
        now: DateTime<Utc>,
    ) {
        let (spotify, ytmusic) = match (source.service(), target.service()) {
            (Service::Spotify, Service::YtMusic) => (source.clone(), target.clone()),
            (Service::YtMusic, Service::Spotify) => (target.clone(), source.clone()),
            _ => return,
        };
        let target_service = target.service();
        self.rejected
            .retain(|r| !(&r.source == source && r.target_service == target_service));

        if let Some(existing) = self
            .pairs
            .iter_mut()
            .find(|p| p.spotify == spotify && p.ytmusic == ytmusic)
        {
            existing.decided_by = decided_by;
            existing.score = score.or(existing.score);
            existing.decided_at = now;
            return;
        }
        // 같은 원본 키가 다른 대상에 매핑돼 있던 경우 최신 판정으로 교체한다.
        self.pairs.retain(|p| match source.service() {
            Service::Spotify => p.spotify != spotify,
            Service::YtMusic => p.ytmusic != ytmusic,
        });
        self.pairs.push(PairEntry {
            spotify,
            ytmusic,
            decided_by,
            score,
            decided_at: now,
        });
    }

    /// 거절 판정을 추가하거나 갱신한다(같은 원본 키의 기존 쌍은 유지하지 않고 제거한다).
    pub fn upsert_rejected(
        &mut self,
        source: &TrackKey,
        target_service: Service,
        now: DateTime<Utc>,
    ) {
        self.pairs.retain(|p| match source.service() {
            Service::Spotify => &p.spotify != source,
            Service::YtMusic => &p.ytmusic != source,
        });
        if let Some(existing) = self
            .rejected
            .iter_mut()
            .find(|r| &r.source == source && r.target_service == target_service)
        {
            existing.decided_at = now;
            return;
        }
        self.rejected.push(RejectedEntry {
            source: source.clone(),
            target_service,
            decided_at: now,
        });
    }
}

/// 검토 항목 상태.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewState {
    /// 후보가 있으나 자동 확정 기준 미달.
    Review,
    /// 후보가 없거나 점수가 너무 낮음.
    Unmatched,
}

/// 검토 대기 항목 하나.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewItem {
    /// 원본 곡 정보.
    pub source: Track,
    /// 대상 서비스.
    pub target_service: Service,
    /// 상태(`review` 또는 `unmatched`).
    pub state: ReviewState,
    /// 점수순 상위 후보 목록(최대 5개).
    #[serde(default)]
    pub candidates: Vec<ScoredCandidate>,
    /// 항목 갱신 시각.
    pub updated_at: DateTime<Utc>,
}

/// 검토 대기 저장소(`data/music/review.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewStore {
    /// 스키마 버전.
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// 마지막 갱신 시각.
    pub updated_at: DateTime<Utc>,
    /// 검토 항목 목록.
    #[serde(default)]
    pub items: Vec<ReviewItem>,
}

impl ReviewStore {
    /// 빈 검토 저장소를 만든다.
    pub fn empty(now: DateTime<Utc>) -> Self {
        Self {
            schema_version: MUSIC_SCHEMA_VERSION,
            updated_at: now,
            items: Vec::new(),
        }
    }

    /// 해당 원본 곡이 이미 검토 대기 중인지 확인한다.
    pub fn has_item(&self, source: &TrackKey, target_service: Service) -> bool {
        self.items
            .iter()
            .any(|item| &item.source.key == source && item.target_service == target_service)
    }

    /// 검토 항목을 추가하거나 갱신한다.
    pub fn upsert_item(&mut self, item: ReviewItem, now: DateTime<Utc>) {
        if let Some(existing) = self.items.iter_mut().find(|existing| {
            existing.source.key == item.source.key && existing.target_service == item.target_service
        }) {
            *existing = item;
        } else {
            self.items.push(item);
        }
        self.updated_at = now;
    }

    /// 검토 항목을 제거한다.
    pub fn remove_item(&mut self, source: &TrackKey, target_service: Service, now: DateTime<Utc>) {
        let before = self.items.len();
        self.items
            .retain(|item| !(&item.source.key == source && item.target_service == target_service));
        if self.items.len() != before {
            self.updated_at = now;
        }
    }
}

/// 스냅샷을 저장한다.
pub fn save_music_snapshot(paths: &Paths, snapshot: &LibrarySnapshot) -> Result<(), AppError> {
    let path = paths.music_snapshot(snapshot.service.as_str());
    write_json_atomic(paths, &path, snapshot)
}

/// 스냅샷을 읽는다. 30일이 지났으면 파일을 삭제하고 `None`을 돌려준다.
pub fn load_music_snapshot(
    paths: &Paths,
    service: Service,
    now: DateTime<Utc>,
) -> Result<Option<LibrarySnapshot>, AppError> {
    let path = paths.music_snapshot(service.as_str());
    let Some(snapshot): Option<LibrarySnapshot> = read_json_if_exists(&path)? else {
        return Ok(None);
    };
    if is_expired(snapshot.fetched_at, now) {
        remove_if_exists(&path)?;
        return Ok(None);
    }
    Ok(Some(snapshot))
}

/// 확정 쌍 저장소를 저장한다.
pub fn save_pairs(paths: &Paths, store: &PairsStore) -> Result<(), AppError> {
    write_json_atomic(paths, &paths.music_pairs(), store)
}

/// 확정 쌍 저장소를 읽는다(파일이 없으면 빈 저장소).
pub fn load_pairs(paths: &Paths) -> Result<PairsStore, AppError> {
    Ok(read_json_if_exists(&paths.music_pairs())?.unwrap_or_default())
}

/// 검토 대기 저장소를 저장한다.
pub fn save_review(paths: &Paths, store: &ReviewStore) -> Result<(), AppError> {
    write_json_atomic(paths, &paths.music_review(), store)
}

/// 검토 대기 저장소를 읽는다. 30일이 지난 항목(또는 파일)을 삭제하고 정리한다.
pub fn load_review(paths: &Paths, now: DateTime<Utc>) -> Result<ReviewStore, AppError> {
    let path = paths.music_review();
    let Some(mut store): Option<ReviewStore> = read_json_if_exists(&path)? else {
        return Ok(ReviewStore::empty(now));
    };
    if is_expired(store.updated_at, now) {
        remove_if_exists(&path)?;
        return Ok(ReviewStore::empty(now));
    }
    let before = store.items.len();
    store.items.retain(|item| !is_expired(item.updated_at, now));
    if store.items.len() != before {
        save_review(paths, &store)?;
    }
    Ok(store)
}

/// 저장 시각 기준으로 보관 기간(30일)을 넘겼는지 확인한다.
pub fn is_expired(saved_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    now.signed_duration_since(saved_at) > Duration::days(MUSIC_RETENTION_DAYS)
}

/// 30일이 지난 음악 스냅샷과 검토 파일을 삭제한다(확정 쌍은 유지).
pub fn prune_expired_music_data(paths: &Paths, now: DateTime<Utc>) -> Result<usize, AppError> {
    let mut pruned = 0usize;
    for service in [Service::Spotify, Service::YtMusic] {
        let path = paths.music_snapshot(service.as_str());
        if let Some(snapshot) = read_json_if_exists::<LibrarySnapshot>(&path)?
            && is_expired(snapshot.fetched_at, now)
        {
            remove_if_exists(&path)?;
            pruned += 1;
        }
    }
    let review_path = paths.music_review();
    if let Some(store) = read_json_if_exists::<ReviewStore>(&review_path)? {
        if is_expired(store.updated_at, now) {
            remove_if_exists(&review_path)?;
            pruned += 1;
        } else {
            let before = store.items.len();
            let mut updated = store;
            updated
                .items
                .retain(|item| !is_expired(item.updated_at, now));
            if updated.items.len() != before {
                pruned += before - updated.items.len();
                save_review(paths, &updated)?;
            }
        }
    }
    Ok(pruned)
}

fn read_json_if_exists<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>, AppError> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(AppError::io(
                format!("파일을 읽을 수 없습니다: {}", path.display()),
                err,
            ));
        }
    };
    let parsed = serde_json::from_str(&raw)
        .map_err(|err| AppError::json(format!("JSON 해석 실패: {}", path.display()), err))?;
    Ok(Some(parsed))
}

fn write_json_atomic<T: Serialize>(paths: &Paths, path: &Path, value: &T) -> Result<(), AppError> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|err| AppError::json(format!("JSON 직렬화 실패: {}", path.display()), err))?;
    paths.write_atomic(path, &bytes)
}

fn remove_if_exists(path: &Path) -> Result<(), AppError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(AppError::io(
            format!("파일을 삭제할 수 없습니다: {}", path.display()),
            err,
        )),
    }
}
