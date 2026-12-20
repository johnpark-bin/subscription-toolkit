//! 브라우저 세션 기반 실행 백엔드.
//!
//! OAuth API 경로와 별개로, 사용자가 직접 로그인한 Chrome에 DevTools Protocol로 붙어
//! 동기화를 수행한다. 지문 위장이나 자동화 탐지 우회는 하지 않으며, 서비스 약관과 계정
//! 제재 위험은 사용자가 감수한다.

pub mod cdp;
pub mod jitter;
pub mod music;
pub mod music_write;
pub mod page;
pub mod playlists;
pub mod reconcile;
pub mod sync;
pub mod watch_later;

pub use cdp::{CdpClient, CdpError, PageResponse};
pub use music::{
    CdpYtMusicClient, YOUTUBE_MUSIC_URL, YTMUSIC_LIKED_BROWSE_ID, YTMUSIC_PLAYLISTS_BROWSE_ID,
    YTMUSIC_SONGS_SEARCH_PARAMS, YtMusicReadOptions, YtMusicReader, ensure_auth_error,
    parse_duration_ms, parse_playlist_list_response, parse_search_response,
    parse_track_list_response, read_ytmusic_library, read_ytmusic_liked, read_ytmusic_playlists,
    search_ytmusic, ytmusic_browse_js, ytmusic_search_js,
};
pub use music_write::{CdpYtMusicWriter, YtMusicWriteOptions};
pub use playlists::{
    HistoryPlaylistReport, PlaylistCopyReport, copy_history_playlist, copy_missing_playlists,
    read_target_playlists,
};
pub use reconcile::{
    ReconcileReport, diff_missing, read_liked_videos, read_subscriptions, reconcile,
    reconcile_via_api,
};
pub use sync::{BrowserSyncOptions, BrowserSyncReport, sync_actions, verify_account};
pub use watch_later::{
    WatchLaterFile, WatchLaterItem, WatchLaterReport, plan_watch_later, read_watch_later,
    sync_watch_later,
};
