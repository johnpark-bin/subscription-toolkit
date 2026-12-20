//! Spotify ↔ YouTube Music 음악 라이브러리 동기화.
//!
//! 곡 모델, 정규화, 유사도 점수, 자동 확정/검토 판정 등 순수 로직을 먼저 제공한다.

pub mod decide;
pub mod model;
pub mod normalize;
pub mod score;

pub use decide::{
    AUTO_MATCH_MARGIN, AUTO_MATCH_THRESHOLD, Decision, MAX_REVIEW_CANDIDATES, REVIEW_THRESHOLD,
    decide,
};
pub use model::{
    LibrarySnapshot, Playlist, Service, SkippedPlaylist, Track, TrackKey, TrackKeyError, TrackKind,
};
pub use normalize::{NormalizedTrack, VersionTag, normalize_track, search_queries};
pub use score::{
    CandidateScore, ScoredCandidate, WEIGHT_ALBUM, WEIGHT_ARTIST, WEIGHT_DURATION, WEIGHT_TITLE,
    score_candidate, score_candidates,
};
