//! Spotify ↔ YouTube Music 음악 라이브러리 동기화.
//!
//! 곡 모델, 정규화, 유사도 점수, 자동 확정/검토 판정 등 순수 로직을 먼저 제공한다.

pub mod decide;
pub mod model;
pub mod normalize;
pub mod plan;
pub mod push_spotify;
pub mod push_ytmusic;
pub mod push_ytmusic_browser;
pub mod score;
pub mod status;
pub mod store;
pub mod workflow;

pub use decide::{
    AUTO_MATCH_MARGIN, AUTO_MATCH_THRESHOLD, Decision, MAX_REVIEW_CANDIDATES, REVIEW_THRESHOLD,
    decide,
};
pub use model::{
    LibrarySnapshot, Playlist, Service, SkippedPlaylist, Track, TrackKey, TrackKeyError, TrackKind,
};
pub use normalize::{NormalizedTrack, VersionTag, normalize_track, search_queries};
pub use plan::{
    MusicPlan, MusicPlanSummary, MusicPushSummary, MusicQuotaEstimate, MusicSyncType,
    MusicTypeCounts, PlannedPlaylist, TargetLibraryState, build_music_plan,
    music_created_playlists, music_like_key, music_playlist_item_key, music_playlist_key,
};
pub use push_spotify::{SpotifyPushOptions, fetch_spotify_target_state, push_to_spotify};
pub use push_ytmusic::{YtMusicPushOptions, fetch_ytmusic_target_state, push_to_ytmusic};
pub use push_ytmusic_browser::{
    BrowserWriteError, YtMusicBrowserPushOptions, YtMusicBrowserWriter, push_to_ytmusic_browser,
    target_state_from_snapshot,
};
pub use score::{
    CandidateScore, ScoredCandidate, WEIGHT_ALBUM, WEIGHT_ARTIST, WEIGHT_DURATION, WEIGHT_TITLE,
    score_candidate, score_candidates,
};
pub use status::{DirectionStatus, MusicStatusReport, build_music_status};
pub use store::{
    DecidedBy, MUSIC_RETENTION_DAYS, MUSIC_SCHEMA_VERSION, PairEntry, PairsStore, RejectedEntry,
    ReviewItem, ReviewState, ReviewStore, is_expired, load_music_snapshot, load_pairs, load_review,
    prune_expired_music_data, save_music_snapshot, save_pairs, save_review,
};
pub use workflow::{
    MatchSummary, PullSummary, QueryHint, QueryHintMap, ReviewApplyOutput, ReviewListOutput,
    SpotifySearcher, TrackSearcher, YtMusicSearcher, collect_unique_supported_tracks,
    load_query_hints, match_tracks, match_tracks_with_hints, pull_spotify_from_api,
    pull_spotify_from_export, pull_ytmusic_from_browser, review_apply, review_list,
};
