//! 후보 곡 점수 계산(0.0~1.0, 순수 함수).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::music::model::{Track, TrackKind};
use crate::music::normalize::{VersionTag, normalize_track, title_variants};

/// 본제목 유사도 가중치.
pub const WEIGHT_TITLE: f64 = 0.40;
/// 아티스트 일치 가중치.
pub const WEIGHT_ARTIST: f64 = 0.30;
/// 재생 길이 가중치.
pub const WEIGHT_DURATION: f64 = 0.20;
/// 앨범 유사도 가중치.
pub const WEIGHT_ALBUM: f64 = 0.10;

/// 버전 태그 불일치 보정 계수.
pub const VERSION_MISMATCH_FACTOR: f64 = 0.5;
/// 후보 종류가 `song`이 아닐 때의 보정 계수.
pub const NON_SONG_FACTOR: f64 = 0.9;

/// 단일 후보의 점수 계산 결과.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateScore {
    /// 최종 점수(0.0~1.0).
    pub score: f64,
    /// 사람이 읽을 근거 목록.
    pub reasons: Vec<String>,
}

/// 점수가 붙은 후보 곡(검토 목록에 그대로 출력 가능).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoredCandidate {
    /// 후보 곡 메타데이터.
    pub track: Track,
    /// 최종 점수(0.0~1.0).
    pub score: f64,
    /// 사람이 읽을 근거 목록.
    pub reasons: Vec<String>,
}

/// 원본 곡과 후보 곡의 점수와 근거를 계산한다.
pub fn score_candidate(source: &Track, candidate: &Track) -> CandidateScore {
    let src = normalize_track(source);
    let cand = normalize_track(candidate);

    let mut weighted_sum = 0.0;
    let mut weight_total = 0.0;
    let mut reasons = Vec::new();

    let mut src_titles = title_variants(&source.title);
    if !src.main_title.is_empty() && !src_titles.contains(&src.main_title) {
        src_titles.push(src.main_title.clone());
    }
    let mut cand_titles = title_variants(&candidate.title);
    if !cand.main_title.is_empty() && !cand_titles.contains(&cand.main_title) {
        cand_titles.push(cand.main_title.clone());
    }
    let title_sim = if src_titles.is_empty() || cand_titles.is_empty() {
        text_similarity(&src.main_title, &cand.main_title)
    } else {
        src_titles
            .iter()
            .flat_map(|s| cand_titles.iter().map(move |c| text_similarity(s, c)))
            .fold(0.0_f64, f64::max)
    };
    weighted_sum += title_sim * WEIGHT_TITLE;
    weight_total += WEIGHT_TITLE;
    reasons.push(format!("title {title_sim:.2}"));

    if !src.artists.is_empty() && !cand.artists.is_empty() {
        let artist_sim = artist_match_score(&src.artist_groups, &cand.artist_groups);
        weighted_sum += artist_sim * WEIGHT_ARTIST;
        weight_total += WEIGHT_ARTIST;
        reasons.push(format!("artist {artist_sim:.2}"));
    }

    if let (Some(src_ms), Some(cand_ms)) = (source.duration_ms, candidate.duration_ms) {
        let dur_sim = duration_score(src_ms, cand_ms);
        weighted_sum += dur_sim * WEIGHT_DURATION;
        weight_total += WEIGHT_DURATION;
        reasons.push(format!("duration {dur_sim:.2}"));
    }

    if let (Some(src_album), Some(cand_album)) = (src.album.as_deref(), cand.album.as_deref()) {
        let album_sim = text_similarity(src_album, cand_album);
        weighted_sum += album_sim * WEIGHT_ALBUM;
        weight_total += WEIGHT_ALBUM;
        reasons.push(format!("album {album_sim:.2}"));
    }

    let mut score = if weight_total > 0.0 {
        weighted_sum / weight_total
    } else {
        0.0
    };

    let diff_tags: Vec<VersionTag> = src
        .version_tags
        .symmetric_difference(&cand.version_tags)
        .copied()
        .collect();
    if !diff_tags.is_empty() {
        score *= VERSION_MISMATCH_FACTOR;
        let label = diff_tags
            .iter()
            .copied()
            .map(VersionTag::as_str)
            .collect::<Vec<_>>()
            .join(",");
        reasons.push(format!("version: {label} ×{VERSION_MISMATCH_FACTOR}"));
    }

    if candidate.kind != TrackKind::Song {
        score *= NON_SONG_FACTOR;
        reasons.push(format!("kind: {:?} ×{NON_SONG_FACTOR}", candidate.kind));
    }
    if let Some(plays) = candidate.play_count {
        reasons.push(format!("plays {plays}"));
    }

    score = score.clamp(0.0, 1.0);
    CandidateScore { score, reasons }
}

/// 후보 목록에 점수를 매겨 내림차순(동점은 키 오름차순)으로 정렬한다.
pub fn score_candidates(source: &Track, candidates: &[Track]) -> Vec<ScoredCandidate> {
    let mut scored: Vec<ScoredCandidate> = candidates
        .iter()
        .cloned()
        .map(|track| {
            let result = score_candidate(source, &track);
            ScoredCandidate {
                track,
                score: result.score,
                reasons: result.reasons,
            }
        })
        .collect();

    scored.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.track.play_count.cmp(&a.track.play_count))
            .then_with(|| a.track.key.cmp(&b.track.key))
    });
    scored
}

/// 재생 길이 차이 점수(3초/10초/30초 경계).
pub fn duration_score(src_ms: u64, cand_ms: u64) -> f64 {
    let diff = src_ms.abs_diff(cand_ms);
    if diff <= 3_000 {
        1.0
    } else if diff <= 10_000 {
        0.6
    } else if diff <= 30_000 {
        0.2
    } else {
        0.0
    }
}

fn artist_match_score(src: &[Vec<String>], cand: &[Vec<String>]) -> f64 {
    if src.is_empty() || cand.is_empty() {
        return 0.0;
    }
    let mut matched = 0usize;
    for group in src {
        if group.iter().any(|s| {
            cand.iter()
                .any(|c| c.iter().any(|candidate| artist_matches(s, candidate)))
        }) {
            matched += 1;
        }
    }
    let ratio = matched as f64 / src.len() as f64;
    let first_matches = src[0].iter().any(|s| {
        cand.iter()
            .any(|c| c.iter().any(|candidate| artist_matches(s, candidate)))
    });
    if first_matches { ratio.max(0.7) } else { ratio }
}

fn artist_matches(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    text_similarity(a, b) >= 0.85
}

/// 토큰 집합 유사도(Jaccard)와 정규화 편집 거리 유사도 중 큰 값을 돌려준다.
pub fn text_similarity(a: &str, b: &str) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    if a == b {
        return 1.0;
    }
    let token_sim = token_jaccard(a, b);
    let edit_sim = normalized_levenshtein(a, b);
    token_sim.max(edit_sim)
}

fn token_jaccard(a: &str, b: &str) -> f64 {
    let sa: BTreeSet<&str> = a.split_whitespace().collect();
    let sb: BTreeSet<&str> = b.split_whitespace().collect();
    if sa.is_empty() && sb.is_empty() {
        return 1.0;
    }
    let inter = sa.intersection(&sb).count() as f64;
    let union = sa.union(&sb).count() as f64;
    if union == 0.0 { 0.0 } else { inter / union }
}

fn normalized_levenshtein(a: &str, b: &str) -> f64 {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let max_len = a_chars.len().max(b_chars.len());
    if max_len == 0 {
        return 1.0;
    }
    let dist = levenshtein(&a_chars, &b_chars);
    1.0 - (dist as f64 / max_len as f64)
}

fn levenshtein(a: &[char], b: &[char]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music::model::TrackKey;

    fn track(key: &str, title: &str, artists: &[&str], duration_ms: Option<u64>) -> Track {
        Track {
            key: key.parse::<TrackKey>().expect("키"),
            title: title.into(),
            artists: artists.iter().map(|s| (*s).to_string()).collect(),
            album: None,
            duration_ms,
            isrc: None,
            kind: TrackKind::Song,
            added_at: None,
            play_count: None,
        }
    }

    #[test]
    fn duration_boundaries_match_spec() {
        assert_eq!(duration_score(200_000, 200_000), 1.0);
        assert_eq!(duration_score(200_000, 203_000), 1.0);
        assert_eq!(duration_score(200_000, 203_001), 0.6);
        assert_eq!(duration_score(200_000, 210_000), 0.6);
        assert_eq!(duration_score(200_000, 210_001), 0.2);
        assert_eq!(duration_score(200_000, 230_000), 0.2);
        assert_eq!(duration_score(200_000, 230_001), 0.0);
    }

    #[test]
    fn missing_duration_and_album_renormalize_weights() {
        let src = track("spotify:a", "Hello", &["Adele"], None);
        let cand = track("ytmusic:b", "Hello", &["Adele"], Some(295_000));
        let scored = score_candidate(&src, &cand);
        assert!((scored.score - 1.0).abs() < 1e-9);
        assert!(scored.reasons.iter().all(|r| !r.starts_with("duration")));
        assert!(scored.reasons.iter().all(|r| !r.starts_with("album")));
    }

    #[test]
    fn primary_artist_match_has_floor_of_0_7() {
        let src = track("spotify:a", "Song", &["Main", "G1", "G2", "G3"], None);
        let cand = track("ytmusic:b", "Song", &["Main"], None);
        let scored = score_candidate(&src, &cand);
        // title 1.0 * 0.4 + artist 0.7 * 0.3 over 0.7 = 0.61 / 0.7
        let expected = (0.40 + 0.7 * 0.30) / 0.70;
        assert!((scored.score - expected).abs() < 1e-9);
    }

    #[test]
    fn title_parenthetical_alias_and_artist_alias_match() {
        let src = track("spotify:a", "BOOMBAYAH", &["BLACKPINK"], Some(240_793));
        let cand = track(
            "ytmusic:b",
            "붐바야(Boombayah)",
            &["BLACKPINK"],
            Some(241_000),
        );
        let scored = score_candidate(&src, &cand);
        assert!(scored.score > 0.95, "score={}", scored.score);
        assert!(scored.reasons.iter().any(|r| r.starts_with("title 1.00")));

        let src = track("spotify:c", "Any song", &["ZICO"], Some(227_226));
        let cand = track("ytmusic:d", "아무노래", &["지코 (ZICO)"], Some(228_000));
        let scored = score_candidate(&src, &cand);
        assert!(scored.reasons.iter().any(|r| r.starts_with("artist 1.00")));
    }

    #[test]
    fn equal_scores_prefer_higher_play_count() {
        let src = track("spotify:a", "Song", &["Band"], Some(200_000));
        let mut low = track("ytmusic:low", "Song", &["Band"], Some(200_000));
        low.play_count = Some(100);
        let mut high = track("ytmusic:high", "Song", &["Band"], Some(200_000));
        high.play_count = Some(100_000_000);
        let ranked = score_candidates(&src, &[low, high]);
        assert_eq!(ranked[0].track.key.id(), "high");
    }

    #[test]
    fn version_mismatch_and_non_song_apply_multipliers() {
        let src = track("spotify:a", "Song", &["Band"], Some(200_000));
        let mut cand = track("ytmusic:b", "Song (Live)", &["Band"], Some(200_000));
        cand.kind = TrackKind::Video;
        let scored = score_candidate(&src, &cand);
        assert!((scored.score - 0.45).abs() < 1e-9);
        assert!(scored.reasons.iter().any(|r| r.contains("version: live")));
        assert!(scored.reasons.iter().any(|r| r.contains("kind: Video")));
    }
}
