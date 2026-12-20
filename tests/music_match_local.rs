//! 대상 라이브러리 스냅샷을 이용한 사전 매칭(`match --to`) 테스트.
//!
//! 이미 대상 라이브러리에 있는 곡은 원격 검색 없이 자동 확정하고, 없는 곡만
//! 검색한다. 또한 검색 결과와 로컬 후보를 합쳐 판정한다.

use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use std::collections::HashMap;

use subscription_toolkit::music::{
    LibrarySnapshot, QueryHint, QueryHintMap, Service, Track, TrackKey, TrackKind, TrackSearcher,
    load_music_snapshot, load_pairs, match_tracks, match_tracks_with_hints, save_music_snapshot,
};
use subscription_toolkit::paths::Paths;

fn now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 20, 4, 0, 0)
        .single()
        .expect("시각")
}

fn track(service: Service, id: &str, title: &str) -> Track {
    let key = match service {
        Service::Spotify => TrackKey::spotify(id).expect("키"),
        Service::YtMusic => TrackKey::ytmusic(id).expect("키"),
    };
    Track {
        key,
        title: title.into(),
        artists: vec!["Dawn Chorus".into()],
        album: Some("Morning Light".into()),
        duration_ms: Some(215_000),
        isrc: None,
        kind: TrackKind::Song,
        added_at: None,
        play_count: None,
    }
}

struct RecordingSearcher {
    results: Vec<Track>,
    queries: Vec<String>,
}

#[async_trait]
impl TrackSearcher for RecordingSearcher {
    async fn search(
        &mut self,
        query: &str,
    ) -> Result<Vec<Track>, subscription_toolkit::error::AppError> {
        self.queries.push(query.to_string());
        if query.to_lowercase().contains("midnight") {
            Ok(self.results.clone())
        } else {
            Ok(Vec::new())
        }
    }
}

struct LocalizedSearcher {
    result: Track,
    queries: Vec<String>,
}

struct AnyQuerySearcher {
    result: Track,
    queries: Vec<String>,
}

#[async_trait]
impl TrackSearcher for AnyQuerySearcher {
    async fn search(
        &mut self,
        query: &str,
    ) -> Result<Vec<Track>, subscription_toolkit::error::AppError> {
        self.queries.push(query.to_string());
        Ok(vec![self.result.clone()])
    }
}

struct NoisyFirstQuerySearcher {
    noise: Track,
    good: Track,
    queries: Vec<String>,
}

#[async_trait]
impl TrackSearcher for NoisyFirstQuerySearcher {
    async fn search(
        &mut self,
        query: &str,
    ) -> Result<Vec<Track>, subscription_toolkit::error::AppError> {
        self.queries.push(query.to_string());
        if query == "wrong first query" {
            Ok(vec![self.noise.clone()])
        } else if query.to_lowercase().contains("midnight rain") {
            Ok(vec![self.good.clone()])
        } else {
            Ok(Vec::new())
        }
    }
}

#[async_trait]
impl TrackSearcher for LocalizedSearcher {
    async fn search(
        &mut self,
        query: &str,
    ) -> Result<Vec<Track>, subscription_toolkit::error::AppError> {
        self.queries.push(query.to_string());
        if query.contains("예쁘다") {
            Ok(vec![self.result.clone()])
        } else {
            Ok(Vec::new())
        }
    }
}

#[tokio::test]
async fn query_hints_localize_search_and_scoring_aliases() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let now = now();

    let mut source_track = track(Service::Spotify, "spPretty", "Pretty U");
    source_track.artists = vec!["SEVENTEEN".into()];
    source_track.album = Some("FIRST 'LOVE&LETTER'".into());
    let source = LibrarySnapshot {
        service: Service::Spotify,
        fetched_at: now,
        likes: vec![source_track],
        playlists: vec![],
        unsupported_count: 0,
        skipped_playlists: vec![],
    };
    save_music_snapshot(&paths, &source).expect("원본 스냅샷 저장");

    let mut target_track = track(Service::YtMusic, "ytPretty", "예쁘다");
    target_track.artists = vec!["세븐틴".into()];
    target_track.album = Some("FIRST 'LOVE&LETTER'".into());
    let target = LibrarySnapshot {
        service: Service::YtMusic,
        fetched_at: now,
        likes: vec![],
        playlists: vec![],
        unsupported_count: 0,
        skipped_playlists: vec![],
    };
    save_music_snapshot(&paths, &target).expect("대상 스냅샷 저장");

    let mut hints = HashMap::new();
    hints.insert(
        TrackKey::spotify("spPretty").expect("키"),
        QueryHint {
            source: "spotify:spPretty".into(),
            queries: vec!["세븐틴 예쁘다".into()],
            titles: vec!["예쁘다".into()],
            artists: vec!["세븐틴".into()],
        },
    );
    let hints: QueryHintMap = hints;
    let mut searcher = LocalizedSearcher {
        result: target_track,
        queries: vec![],
    };
    let summary = match_tracks_with_hints(
        &paths,
        Service::YtMusic,
        &mut searcher,
        None,
        now,
        Some(&hints),
    )
    .await
    .expect("매칭");

    assert_eq!(summary.auto_matched, 1);
    assert_eq!(searcher.queries, vec!["세븐틴 예쁘다".to_string()]);
    let pairs = load_pairs(&paths).expect("쌍");
    assert!(
        pairs
            .pairs
            .iter()
            .any(|p| p.spotify.id() == "spPretty" && p.ytmusic.id() == "ytPretty")
    );
}

#[tokio::test]
async fn query_hints_merge_next_query_when_first_query_returns_noise_only() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let now = now();

    let source_track = track(Service::Spotify, "spNoise", "Midnight Rain");
    let source = LibrarySnapshot {
        service: Service::Spotify,
        fetched_at: now,
        likes: vec![source_track],
        playlists: vec![],
        unsupported_count: 0,
        skipped_playlists: vec![],
    };
    save_music_snapshot(&paths, &source).expect("원본 스냅샷 저장");
    let target = LibrarySnapshot {
        service: Service::YtMusic,
        fetched_at: now,
        likes: vec![],
        playlists: vec![],
        unsupported_count: 0,
        skipped_playlists: vec![],
    };
    save_music_snapshot(&paths, &target).expect("대상 스냅샷 저장");

    let mut hints = HashMap::new();
    hints.insert(
        TrackKey::spotify("spNoise").expect("키"),
        QueryHint {
            source: "spotify:spNoise".into(),
            queries: vec!["wrong first query".into()],
            titles: vec![],
            artists: vec![],
        },
    );
    let hints: QueryHintMap = hints;
    let mut good = track(Service::YtMusic, "ytGood", "Midnight Rain");
    good.artists = vec!["Dawn Chorus".into()];
    let mut noise = track(Service::YtMusic, "ytNoise", "Noise");
    noise.artists = vec!["Other".into()];
    let mut searcher = NoisyFirstQuerySearcher {
        noise,
        good,
        queries: vec![],
    };
    let summary = match_tracks_with_hints(
        &paths,
        Service::YtMusic,
        &mut searcher,
        None,
        now,
        Some(&hints),
    )
    .await
    .expect("매칭");

    assert_eq!(summary.auto_matched, 1);
    assert_eq!(
        searcher.queries,
        vec![
            "wrong first query".to_string(),
            "dawn chorus midnight rain".to_string()
        ],
        "첫 쿼리 노이즈 뒤 두 번째 쿼리를 실행해 후보를 병합해야 한다"
    );
    let pairs = load_pairs(&paths).expect("쌍");
    assert!(
        pairs
            .pairs
            .iter()
            .any(|p| p.spotify.id() == "spNoise" && p.ytmusic.id() == "ytGood")
    );
}

#[tokio::test]
async fn query_hint_artist_alias_matches_without_deleting_original_artist() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let now = now();

    let mut source_track = track(Service::Spotify, "spAlias", "Merry Christmas");
    source_track.artists = vec!["Ryuichi Sakamoto".into()];
    let source = LibrarySnapshot {
        service: Service::Spotify,
        fetched_at: now,
        likes: vec![source_track],
        playlists: vec![],
        unsupported_count: 0,
        skipped_playlists: vec![],
    };
    save_music_snapshot(&paths, &source).expect("원본 스냅샷 저장");
    let target = LibrarySnapshot {
        service: Service::YtMusic,
        fetched_at: now,
        likes: vec![],
        playlists: vec![],
        unsupported_count: 0,
        skipped_playlists: vec![],
    };
    save_music_snapshot(&paths, &target).expect("대상 스냅샷 저장");

    let mut hints = HashMap::new();
    hints.insert(
        TrackKey::spotify("spAlias").expect("키"),
        QueryHint {
            source: "spotify:spAlias".into(),
            queries: vec!["坂本龍一 メリクリ".into()],
            titles: vec![],
            artists: vec!["坂本龍一".into()],
        },
    );
    let hints: QueryHintMap = hints;
    let mut localized = track(Service::YtMusic, "ytAlias", "Merry Christmas");
    localized.artists = vec!["坂本龍一".into()];
    let mut searcher = AnyQuerySearcher {
        result: localized,
        queries: vec![],
    };
    let summary = match_tracks_with_hints(
        &paths,
        Service::YtMusic,
        &mut searcher,
        None,
        now,
        Some(&hints),
    )
    .await
    .expect("매칭");

    assert_eq!(summary.auto_matched, 1);
    assert_eq!(searcher.queries, vec!["坂本龍一 メリクリ".to_string()]);
    let pairs = load_pairs(&paths).expect("쌍");
    assert!(
        pairs
            .pairs
            .iter()
            .any(|p| p.spotify.id() == "spAlias" && p.ytmusic.id() == "ytAlias")
    );
}

#[tokio::test]
async fn match_prefers_existing_target_library_then_searches_only_missing() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let now = now();

    let source = LibrarySnapshot {
        service: Service::Spotify,
        fetched_at: now,
        likes: vec![
            track(Service::Spotify, "spLocal", "Blue Horizon"),
            track(Service::Spotify, "spRemote", "Midnight Rain"),
            track(Service::Spotify, "spMissing", "Unknown Song"),
        ],
        playlists: vec![],
        unsupported_count: 0,
        skipped_playlists: vec![],
    };
    save_music_snapshot(&paths, &source).expect("원본 스냅샷 저장");

    let target = LibrarySnapshot {
        service: Service::YtMusic,
        fetched_at: now,
        likes: vec![track(Service::YtMusic, "ytLocal", "Blue Horizon")],
        playlists: vec![],
        unsupported_count: 0,
        skipped_playlists: vec![],
    };
    save_music_snapshot(&paths, &target).expect("대상 스냅샷 저장");

    let mut searcher = RecordingSearcher {
        results: vec![track(Service::YtMusic, "ytRemote", "Midnight Rain")],
        queries: vec![],
    };
    let summary = match_tracks(&paths, Service::YtMusic, &mut searcher, None, now)
        .await
        .expect("매칭");

    // Blue Horizon은 대상 라이브러리에서 바로 확정되어 검색하지 않는다.
    assert_eq!(summary.local_matched, 1);
    // 나머지 두 곡은 검색한다(Unknown Song은 결과가 없어 unmatched).
    assert_eq!(summary.searched, 2);
    assert_eq!(summary.auto_matched, 2);
    assert_eq!(summary.unmatched, 1);
    assert_eq!(summary.remaining, 0);
    // 로컬 확정 곡은 검색하지 않고, 매칭 없는 곡은 최대 2회 검색한다.
    assert_eq!(searcher.queries.len(), 3, "로컬 확정 곡은 검색하지 않는다");
    assert!(
        searcher
            .queries
            .iter()
            .all(|q| !q.to_lowercase().contains("blue horizon"))
    );

    let pairs = load_pairs(&paths).expect("쌍");
    assert_eq!(pairs.pairs.len(), 2);
    assert!(
        pairs
            .pairs
            .iter()
            .any(|p| p.spotify.id() == "spLocal" && p.ytmusic.id() == "ytLocal")
    );
    assert!(
        pairs
            .pairs
            .iter()
            .any(|p| p.spotify.id() == "spRemote" && p.ytmusic.id() == "ytRemote")
    );

    // 재실행 시 남은 곡이 없어 검색 0건.
    searcher.queries.clear();
    let second = match_tracks(&paths, Service::YtMusic, &mut searcher, None, now)
        .await
        .expect("재실행");
    assert_eq!(second.searched, 0);
    assert_eq!(second.local_matched, 0);
    assert_eq!(second.already_paired, 2);
    assert!(searcher.queries.is_empty());
    let _ = load_music_snapshot(&paths, Service::Spotify, now).expect("조회");
}

struct AlbumFallbackSearcher {
    album_calls: usize,
    auto_hit_on_search: bool,
}

#[async_trait]
impl TrackSearcher for AlbumFallbackSearcher {
    async fn search(
        &mut self,
        _query: &str,
    ) -> Result<Vec<Track>, subscription_toolkit::error::AppError> {
        if self.auto_hit_on_search {
            Ok(vec![track(Service::YtMusic, "ytDirect", "Direct Song")])
        } else {
            Ok(vec![Track {
                key: TrackKey::ytmusic("ytNoise").expect("키"),
                title: "Completely Different".into(),
                artists: vec!["Other Artist".into()],
                album: Some("Other Album".into()),
                duration_ms: Some(120_000),
                isrc: None,
                kind: TrackKind::Song,
                added_at: None,
                play_count: None,
            }])
        }
    }

    async fn search_albums(
        &mut self,
        _source: &Track,
        _query: &str,
    ) -> Result<Vec<Track>, subscription_toolkit::error::AppError> {
        self.album_calls += 1;
        Ok(vec![track(Service::YtMusic, "ytFromAlbum", "Album Song")])
    }
}

#[tokio::test]
async fn match_uses_album_fallback_only_when_search_does_not_auto_match() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let now = now();

    // Case 1: 검색에서 이미 AutoMatched면 앨범 폴백을 호출하지 않는다.
    save_music_snapshot(
        &paths,
        &LibrarySnapshot {
            service: Service::Spotify,
            fetched_at: now,
            likes: vec![track(Service::Spotify, "spDirect", "Direct Song")],
            playlists: vec![],
            unsupported_count: 0,
            skipped_playlists: vec![],
        },
    )
    .expect("스냅샷");
    let mut direct = AlbumFallbackSearcher {
        album_calls: 0,
        auto_hit_on_search: true,
    };
    let s1 = match_tracks(&paths, Service::YtMusic, &mut direct, None, now)
        .await
        .expect("직접 매칭");
    assert_eq!(s1.auto_matched, 1);
    assert_eq!(direct.album_calls, 0);

    // Case 2: 검색 결과가 노이즈뿐이면 앨범 폴백으로 공식 수록곡을 복구한다.
    let dir2 = tempfile::tempdir().expect("임시 디렉터리2");
    let paths2 = Paths::with_root(dir2.path());
    save_music_snapshot(
        &paths2,
        &LibrarySnapshot {
            service: Service::Spotify,
            fetched_at: now,
            likes: vec![track(Service::Spotify, "spAlbum", "Album Song")],
            playlists: vec![],
            unsupported_count: 0,
            skipped_playlists: vec![],
        },
    )
    .expect("스냅샷2");
    let mut fallback = AlbumFallbackSearcher {
        album_calls: 0,
        auto_hit_on_search: false,
    };
    let s2 = match_tracks(&paths2, Service::YtMusic, &mut fallback, None, now)
        .await
        .expect("앨범 폴백 매칭");
    assert_eq!(s2.auto_matched, 1);
    assert_eq!(fallback.album_calls, 1);
    let pairs = load_pairs(&paths2).expect("쌍2");
    assert_eq!(pairs.pairs[0].ytmusic.id(), "ytFromAlbum");
}
