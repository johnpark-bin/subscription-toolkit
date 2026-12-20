//! 음악 동기화 실행 계획 계산 및 journal 키 규칙(순수 로직).
//!
//! Spotify와 YouTube Music 양방향이 같은 계획 모델과 `music:` journal 키 접두사를 공유한다.
//! 기존 YouTube 이전(`subscription:`, `playlist:`, `playlist-item:`, `like:`)의
//! 집계·출력과 충돌하지 않도록 `music:<대상>:` 접두사를 사용한다.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::migrate::journal::{Journal, JournalStatus};
use crate::music::model::{LibrarySnapshot, Service};
use crate::music::store::{MUSIC_SCHEMA_VERSION, PairsStore, ReviewStore};

/// 동기화할 데이터 유형.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MusicSyncType {
    /// 좋아요 곡.
    Likes,
    /// 플레이리스트와 항목.
    Playlists,
}

/// 대상 서비스의 좋아요 journal 키.
pub fn music_like_key(target: Service, target_id: &str) -> String {
    format!("music:{target}:like:{target_id}")
}

/// 대상 서비스의 플레이리스트 생성 journal 키.
pub fn music_playlist_key(target: Service, source_playlist_id: &str) -> String {
    format!("music:{target}:playlist:{source_playlist_id}")
}

/// 대상 서비스의 플레이리스트 항목 추가 journal 키.
pub fn music_playlist_item_key(
    target: Service,
    source_playlist_id: &str,
    target_id: &str,
) -> String {
    format!("music:{target}:playlist-item:{source_playlist_id}:{target_id}")
}

/// journal에서 이전에 생성/연결된 `music:<target>:playlist:<source_id>` 매핑을 복원한다.
pub fn music_created_playlists(journal: &Journal, target: Service) -> HashMap<String, String> {
    let prefix = format!("music:{target}:playlist:");
    let mut map = HashMap::new();
    for entry in journal.entries() {
        if entry.status == JournalStatus::Success
            && let Some(source_id) = entry.key.strip_prefix(&prefix)
            && let Some(target_id) = entry
                .detail
                .as_ref()
                .and_then(|d| d.get("target_playlist_id"))
                .and_then(serde_json::Value::as_str)
        {
            map.insert(source_id.to_string(), target_id.to_string());
        }
    }
    map
}

/// 대상 계정의 현재 상태(읽기 전용 조회 결과).
#[derive(Debug, Clone, Default)]
pub struct TargetLibraryState {
    /// 이미 좋아요 표시된 대상 곡 ID 집합.
    pub liked_ids: HashSet<String>,
    /// 제목별 기존 플레이리스트 ID 목록(순서 보존).
    pub playlists_by_title: HashMap<String, Vec<String>>,
    /// 플레이리스트 ID별 기존 곡 ID 집합.
    pub playlist_items: HashMap<String, HashSet<String>>,
}

/// 계획된 플레이리스트 작업 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedPlaylist {
    /// 원본 플레이리스트 ID.
    pub source_id: String,
    /// 플레이리스트 제목.
    pub title: String,
    /// 기존 대상 플레이리스트 ID(없으면 새로 비공개 생성).
    pub existing_target_id: Option<String>,
    /// 추가할 대상 곡 ID 목록(원본 순서).
    pub items_to_add: Vec<String>,
}

/// 실행 계획(순수 데이터).
#[derive(Debug, Clone, Default)]
pub struct MusicPlan {
    /// 대상 서비스.
    pub target: Option<Service>,
    /// 추가할 좋아요 곡 ID 목록(원본 추가 시각 오름차순).
    pub likes_to_add: Vec<String>,
    /// 처리할 플레이리스트 목록.
    pub playlists: Vec<PlannedPlaylist>,
    /// 쌍이 없어 건너뛴 곡 수(검토 대기 제외).
    pub skipped_no_pair: usize,
    /// 검토 대기 상태라 건너뛴 곡 수.
    pub skipped_review: usize,
    /// 경고 메시지(예: 동일 제목 플레이리스트 복수 존재).
    pub warnings: Vec<String>,
}

impl MusicPlan {
    /// 새로 만들어야 하는 플레이리스트 수.
    pub fn playlists_to_create(&self) -> usize {
        self.playlists
            .iter()
            .filter(|p| p.existing_target_id.is_none())
            .count()
    }

    /// 추가해야 하는 플레이리스트 항목 총수.
    pub fn items_to_add(&self) -> usize {
        self.playlists.iter().map(|p| p.items_to_add.len()).sum()
    }

    /// 쓰기 작업 총수(좋아요 + 플레이리스트 생성 + 항목 추가).
    pub fn total_writes(&self) -> usize {
        self.likes_to_add.len() + self.playlists_to_create() + self.items_to_add()
    }

    /// `--json` 요약 모델을 만든다.
    pub fn summary(
        &self,
        target: Service,
        write_cost: Option<u64>,
        daily_budget: u64,
    ) -> MusicPlanSummary {
        let quota = if target == Service::YtMusic {
            let cost = write_cost
                .unwrap_or(crate::migrate::WRITE_QUOTA_UNIT)
                .max(1);
            let estimated_units = self.total_writes() as u64 * cost;
            let budget = daily_budget.max(1);
            let estimated_days = if estimated_units == 0 {
                0
            } else {
                estimated_units.div_ceil(budget)
            };
            Some(MusicQuotaEstimate {
                estimated_units,
                estimated_days,
                write_cost: cost,
            })
        } else {
            None
        };

        MusicPlanSummary {
            schema_version: MUSIC_SCHEMA_VERSION,
            to: target,
            likes_to_add: self.likes_to_add.len(),
            playlists_to_create: self.playlists_to_create(),
            items_to_add: self.items_to_add(),
            skipped_no_pair: self.skipped_no_pair,
            skipped_review: self.skipped_review,
            quota,
            warnings: self.warnings.clone(),
        }
    }
}

/// YouTube 쿼터 추정치.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MusicQuotaEstimate {
    /// 예상 소모 units.
    pub estimated_units: u64,
    /// 예상 소요 일수.
    pub estimated_days: u64,
    /// 쓰기 1회 단가.
    pub write_cost: u64,
}

/// `stk music plan --json` 출력 요약.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MusicPlanSummary {
    /// 스키마 버전.
    pub schema_version: u32,
    /// 대상 서비스.
    pub to: Service,
    /// 추가할 좋아요 곡 수.
    pub likes_to_add: usize,
    /// 새로 생성할 플레이리스트 수.
    pub playlists_to_create: usize,
    /// 추가할 플레이리스트 항목 수.
    pub items_to_add: usize,
    /// 쌍이 없어 건너뛴 곡 수.
    pub skipped_no_pair: usize,
    /// 검토 대기 상태라 건너뛴 곡 수.
    pub skipped_review: usize,
    /// YouTube 대상일 때만 포함되는 쿼터 추정치.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota: Option<MusicQuotaEstimate>,
    /// 경고 목록.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// 유형별 실행 결과 카운트.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct MusicTypeCounts {
    /// 성공 건수.
    pub success: usize,
    /// 건너뜀 건수.
    pub skipped: usize,
    /// 실패 건수.
    pub failed: usize,
    /// `--limit` 상한 도달 여부.
    pub limit_reached: bool,
}

/// `stk music push --json` 출력 요약.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MusicPushSummary {
    /// 스키마 버전.
    pub schema_version: u32,
    /// 대상 서비스.
    pub to: Service,
    /// `--dry-run` 여부.
    pub dry_run: bool,
    /// 좋아요 실행 결과.
    pub likes: MusicTypeCounts,
    /// 플레이리스트 생성 결과.
    pub playlists: MusicTypeCounts,
    /// 플레이리스트 항목 추가 결과.
    pub playlist_items: MusicTypeCounts,
}

/// 원본 스냅샷과 대상 상태를 비교해 실행 계획을 만든다(순수 함수).
#[allow(clippy::too_many_arguments)]
pub fn build_music_plan(
    source: &LibrarySnapshot,
    target: Service,
    target_state: &TargetLibraryState,
    pairs: &PairsStore,
    review: &ReviewStore,
    journal: &Journal,
    types: &[MusicSyncType],
    playlist_filters: &[String],
) -> MusicPlan {
    let mut plan = MusicPlan {
        target: Some(target),
        ..Default::default()
    };
    let created_map = music_created_playlists(journal, target);

    if types.contains(&MusicSyncType::Likes) {
        let mut likes: Vec<_> = source.likes.iter().filter(|t| t.is_supported()).collect();
        // 원본 추가 시각 오름차순으로 써서 대상에서도 최근 순서가 유지되게 한다.
        likes.sort_by(|a, b| a.added_at.cmp(&b.added_at));

        let mut seen_target = HashSet::new();
        for track in likes {
            let Some(target_key) = pairs.find_pair(&track.key, target) else {
                if review.has_item(&track.key, target) {
                    plan.skipped_review += 1;
                } else {
                    plan.skipped_no_pair += 1;
                }
                continue;
            };
            let target_id = target_key.id();
            if !seen_target.insert(target_id.to_string()) {
                continue;
            }
            if target_state.liked_ids.contains(target_id)
                || journal.is_complete(&music_like_key(target, target_id))
            {
                continue;
            }
            plan.likes_to_add.push(target_id.to_string());
        }
    }

    if types.contains(&MusicSyncType::Playlists) {
        for pl in &source.playlists {
            if !playlist_filters.is_empty()
                && !playlist_filters
                    .iter()
                    .any(|f| f == &pl.id || f.eq_ignore_ascii_case(&pl.title))
            {
                continue;
            }

            let existing_target_id = if let Some(id) = created_map.get(&pl.id) {
                Some(id.clone())
            } else if let Some(ids) = target_state.playlists_by_title.get(&pl.title) {
                if ids.len() > 1 {
                    plan.warnings.push(format!(
                        "대상에 같은 제목('{}')의 플레이리스트가 {}개 있어 첫 번째 항목을 재사용합니다.",
                        pl.title,
                        ids.len()
                    ));
                }
                ids.first().cloned()
            } else {
                None
            };

            let existing_items = existing_target_id
                .as_deref()
                .and_then(|id| target_state.playlist_items.get(id));

            let mut seen_in_pl = HashSet::new();
            let mut items_to_add = Vec::new();
            for track in &pl.items {
                if !track.is_supported() {
                    continue;
                }
                let Some(target_key) = pairs.find_pair(&track.key, target) else {
                    if review.has_item(&track.key, target) {
                        plan.skipped_review += 1;
                    } else {
                        plan.skipped_no_pair += 1;
                    }
                    continue;
                };
                let target_id = target_key.id();
                if !seen_in_pl.insert(target_id.to_string()) {
                    continue;
                }
                if existing_items.is_some_and(|set| set.contains(target_id))
                    || journal.is_complete(&music_playlist_item_key(target, &pl.id, target_id))
                {
                    continue;
                }
                items_to_add.push(target_id.to_string());
            }

            // 추가할 확정 곡이 없으면 빈 플레이리스트를 새로 만들지 않는다.
            if items_to_add.is_empty() {
                continue;
            }

            plan.playlists.push(PlannedPlaylist {
                source_id: pl.id.clone(),
                title: pl.title.clone(),
                existing_target_id,
                items_to_add,
            });
        }
    }

    plan
}
