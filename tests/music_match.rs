use serde::Deserialize;
use subscription_toolkit::music::{Decision, Track, decide};

#[derive(Debug, Deserialize)]
struct GoldenCase {
    name: String,
    source: Track,
    candidates: Vec<Track>,
    expected_decision: String,
    expected_top_key: Option<String>,
}

#[test]
fn golden_fixtures_match_expected_decisions() {
    let raw = std::fs::read_to_string("tests/fixtures/music/golden.json")
        .expect("골든 픽스처를 읽을 수 없습니다");
    let cases: Vec<GoldenCase> = serde_json::from_str(&raw).expect("골든 픽스처 JSON 오류");
    assert!(cases.len() >= 11, "최소 11개 이상의 사례가 있어야 합니다");

    for case in cases {
        let decision = decide(&case.source, &case.candidates);
        let (actual_kind, actual_top, actual_score) = match &decision {
            Decision::AutoMatched(winner) => (
                "auto_matched",
                Some(winner.track.key.to_string()),
                Some(winner.score),
            ),
            Decision::Review(items) => (
                "review",
                items.first().map(|c| c.track.key.to_string()),
                items.first().map(|c| c.score),
            ),
            Decision::Unmatched(items) => (
                "unmatched",
                items.first().map(|c| c.track.key.to_string()),
                items.first().map(|c| c.score),
            ),
        };

        assert_eq!(
            actual_kind, case.expected_decision,
            "사례 '{}' 판정 불일치 (top={actual_top:?}, score={actual_score:?})",
            case.name
        );
        assert_eq!(
            actual_top, case.expected_top_key,
            "사례 '{}' 1위 후보 불일치 (decision={actual_kind}, score={actual_score:?})",
            case.name
        );
    }
}
