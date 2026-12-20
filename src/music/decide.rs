//! 후보 점수에 따른 자동 확정 / 검토 / 매칭 없음 판정(순수 함수).

use crate::music::model::Track;
use crate::music::score::{ScoredCandidate, score_candidates};

/// 자동 확정 최소 점수.
pub const AUTO_MATCH_THRESHOLD: f64 = 0.85;
/// 자동 확정에 필요한 1위·2위 점수 차.
pub const AUTO_MATCH_MARGIN: f64 = 0.05;
/// 검토 목록에 올리는 최소 점수.
pub const REVIEW_THRESHOLD: f64 = 0.50;
/// 검토 항목에 담는 최대 후보 수.
pub const MAX_REVIEW_CANDIDATES: usize = 5;

/// 매칭 판정 결과.
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// 확실한 1위 후보를 자동으로 확정했다.
    AutoMatched(ScoredCandidate),
    /// 자동 확정 조건 미달로 외부 검토가 필요하다(최대 5개 후보).
    Review(Vec<ScoredCandidate>),
    /// 후보가 없거나 1위 점수가 검토 임계값 미만이다.
    Unmatched(Vec<ScoredCandidate>),
}

/// 원본 곡과 후보 목록으로 판정을 내린다.
pub fn decide(source: &Track, candidates: &[Track]) -> Decision {
    let ranked = score_candidates(source, candidates);
    decide_ranked(ranked)
}

/// 이미 점수순 정렬된 후보 목록으로 판정을 내린다.
pub fn decide_ranked(mut ranked: Vec<ScoredCandidate>) -> Decision {
    let Some(first) = ranked.first() else {
        return Decision::Unmatched(Vec::new());
    };

    if first.score >= AUTO_MATCH_THRESHOLD {
        let enough_margin = ranked
            .get(1)
            .is_none_or(|second| (first.score - second.score) >= AUTO_MATCH_MARGIN);
        if enough_margin {
            let winner = ranked.remove(0);
            return Decision::AutoMatched(winner);
        }
    }

    if first.score >= REVIEW_THRESHOLD {
        ranked.truncate(MAX_REVIEW_CANDIDATES);
        return Decision::Review(ranked);
    }

    ranked.truncate(MAX_REVIEW_CANDIDATES);
    Decision::Unmatched(ranked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music::model::{TrackKey, TrackKind};

    fn scored(id: &str, score: f64) -> ScoredCandidate {
        ScoredCandidate {
            track: Track {
                key: TrackKey::ytmusic(id).expect("키"),
                title: id.into(),
                artists: vec![],
                album: None,
                duration_ms: None,
                isrc: None,
                kind: TrackKind::Song,
                added_at: None,
                play_count: None,
            },
            score,
            reasons: vec![],
        }
    }

    #[test]
    fn decision_thresholds_and_margin_boundaries() {
        // 빈 후보
        assert_eq!(decide_ranked(vec![]), Decision::Unmatched(vec![]));

        // 단일 후보 0.85 -> 자동 확정, 0.849 -> 검토
        assert!(matches!(
            decide_ranked(vec![scored("a", 0.85)]),
            Decision::AutoMatched(_)
        ));
        assert!(matches!(
            decide_ranked(vec![scored("a", 0.849)]),
            Decision::Review(_)
        ));

        // 1위·2위 차이 0.05 -> 자동 확정, 0.049 -> 검토
        assert!(matches!(
            decide_ranked(vec![scored("a", 0.90), scored("b", 0.85)]),
            Decision::AutoMatched(_)
        ));
        assert!(matches!(
            decide_ranked(vec![scored("a", 0.90), scored("b", 0.851)]),
            Decision::Review(_)
        ));

        // 검토 하한 0.50 -> 검토, 0.499 -> 매칭 없음
        assert!(matches!(
            decide_ranked(vec![scored("a", 0.50)]),
            Decision::Review(_)
        ));
        assert!(matches!(
            decide_ranked(vec![scored("a", 0.499)]),
            Decision::Unmatched(_)
        ));

        // 검토 후보는 최대 5개까지만 유지
        let many: Vec<_> = (0..8).map(|i| scored(&format!("v{i}"), 0.70)).collect();
        match decide_ranked(many) {
            Decision::Review(items) => assert_eq!(items.len(), 5),
            other => panic!("Review 기대, 실제: {other:?}"),
        }
    }
}
