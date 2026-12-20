use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::{TimeZone, Utc};
use serde_json::json;
use subscription_toolkit::auth::spotify::StaticSpotifyTokenSource;
use subscription_toolkit::migrate::journal::Journal;
use subscription_toolkit::music::{
    DecidedBy, LibrarySnapshot, MusicSyncType, PairsStore, Playlist, ReviewStore, Service,
    SpotifyPushOptions, Track, TrackKey, TrackKind, build_music_plan, fetch_spotify_target_state,
    music_like_key, music_playlist_item_key, push_to_spotify,
};
use subscription_toolkit::paths::Paths;
use subscription_toolkit::spotify::HttpSpotifyClient;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

fn fixed_now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 20, 4, 0, 0)
        .single()
        .expect("시각")
}

fn yt_track(id: &str, title: &str) -> Track {
    Track {
        key: TrackKey::ytmusic(id).expect("키"),
        title: title.into(),
        artists: vec!["Artist".into()],
        album: None,
        duration_ms: Some(200_000),
        isrc: None,
        kind: TrackKind::Song,
        added_at: None,
        play_count: None,
    }
}

struct FailSecondBatch {
    calls: Arc<AtomicUsize>,
}

impl Respond for FailSecondBatch {
    fn respond(&self, _req: &Request) -> ResponseTemplate {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        if idx == 0 {
            ResponseTemplate::new(204)
        } else {
            ResponseTemplate::new(500).set_body_string("boom")
        }
    }
}

#[tokio::test]
async fn push_spotify_batches_40_and_100_and_is_idempotent() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let now = fixed_now();
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/me/tracks"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": [], "next": null})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/me/playlists"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": [], "next": null})))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/me/library"))
        .respond_with(ResponseTemplate::new(204))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/me/playlists"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": "spPlNew",
            "name": "Big Mix",
            "public": false
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/playlists/spPlNew/items"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"snapshot_id": "s1"})))
        .expect(2)
        .mount(&server)
        .await;

    let mut likes = Vec::new();
    let mut pl_items = Vec::new();
    let mut pairs = PairsStore::default();
    for i in 0..45 {
        let yt_id = format!("ytL{i:03}");
        let sp_id = format!("spL{i:03}");
        likes.push(yt_track(&yt_id, "Like"));
        pairs.upsert_pair(
            &TrackKey::ytmusic(&yt_id).expect("키"),
            &TrackKey::spotify(&sp_id).expect("키"),
            DecidedBy::Heuristic,
            Some(0.95),
            now,
        );
    }
    for i in 0..105 {
        let yt_id = format!("ytP{i:03}");
        let sp_id = format!("spP{i:03}");
        pl_items.push(yt_track(&yt_id, "Item"));
        pairs.upsert_pair(
            &TrackKey::ytmusic(&yt_id).expect("키"),
            &TrackKey::spotify(&sp_id).expect("키"),
            DecidedBy::Heuristic,
            Some(0.95),
            now,
        );
    }
    let source = LibrarySnapshot {
        service: Service::YtMusic,
        fetched_at: now,
        likes,
        playlists: vec![Playlist {
            id: "ytPl1".into(),
            title: "Big Mix".into(),
            description: None,
            owner_id: None,
            is_owned: true,
            items: pl_items,
        }],
        unsupported_count: 0,
        skipped_playlists: vec![],
    };

    let api = HttpSpotifyClient::new(
        server.uri(),
        0,
        Arc::new(StaticSpotifyTokenSource::new("tok")),
    )
    .expect("클라이언트");
    let state = fetch_spotify_target_state(&api).await.expect("상태");
    let journal = Journal::open(&paths, now).expect("journal");
    let review = ReviewStore::empty(now);
    let plan = build_music_plan(
        &source,
        Service::Spotify,
        &state,
        &pairs,
        &review,
        &journal,
        &[MusicSyncType::Likes, MusicSyncType::Playlists],
        &[],
    );
    assert_eq!(plan.likes_to_add.len(), 45);
    assert_eq!(plan.playlists_to_create(), 1);
    assert_eq!(plan.items_to_add(), 105);

    let summary = push_to_spotify(
        &paths,
        &api,
        &plan,
        &SpotifyPushOptions {
            limit: None,
            dry_run: false,
        },
        now,
    )
    .await
    .expect("push 성공");
    assert_eq!(summary.likes.success, 45);
    assert_eq!(summary.playlists.success, 1);
    assert_eq!(summary.playlist_items.success, 105);

    // 2회차 실행: 쓰기 0건 (journal 기준)
    let journal2 = Journal::open(&paths, now).expect("journal2");
    let plan2 = build_music_plan(
        &source,
        Service::Spotify,
        &state,
        &pairs,
        &review,
        &journal2,
        &[MusicSyncType::Likes, MusicSyncType::Playlists],
        &[],
    );
    assert_eq!(plan2.total_writes(), 0);
    assert!(journal2.is_complete(&music_playlist_item_key(
        Service::Spotify,
        "ytPl1",
        "spP104"
    )));

    // 어떤 요청에도 DELETE 없음
    let reqs = server.received_requests().await.expect("요청");
    assert!(
        reqs.iter()
            .all(|r| r.method != wiremock::http::Method::DELETE)
    );
}

#[tokio::test]
async fn partial_batch_failure_records_first_batch_success_and_second_failed() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let now = fixed_now();
    let server = MockServer::start().await;

    Mock::given(method("PUT"))
        .and(path("/me/library"))
        .respond_with(FailSecondBatch {
            calls: Arc::new(AtomicUsize::new(0)),
        })
        .mount(&server)
        .await;

    let mut likes = Vec::new();
    let mut pairs = PairsStore::default();
    for i in 0..42 {
        let yt_id = format!("ytF{i:03}");
        let sp_id = format!("spF{i:03}");
        likes.push(yt_track(&yt_id, "Like"));
        pairs.upsert_pair(
            &TrackKey::ytmusic(&yt_id).expect("키"),
            &TrackKey::spotify(&sp_id).expect("키"),
            DecidedBy::Heuristic,
            Some(0.95),
            now,
        );
    }
    let source = LibrarySnapshot {
        service: Service::YtMusic,
        fetched_at: now,
        likes,
        playlists: vec![],
        unsupported_count: 0,
        skipped_playlists: vec![],
    };

    let api = HttpSpotifyClient::new(
        server.uri(),
        0,
        Arc::new(StaticSpotifyTokenSource::new("tok")),
    )
    .expect("클라이언트");
    let journal = Journal::open(&paths, now).expect("journal");
    let plan = build_music_plan(
        &source,
        Service::Spotify,
        &Default::default(),
        &pairs,
        &ReviewStore::empty(now),
        &journal,
        &[MusicSyncType::Likes],
        &[],
    );

    let summary = push_to_spotify(
        &paths,
        &api,
        &plan,
        &SpotifyPushOptions {
            limit: None,
            dry_run: false,
        },
        now,
    )
    .await
    .expect("부분 실패 요약 반환");
    assert_eq!(summary.likes.success, 40);
    assert_eq!(summary.likes.failed, 2);

    let reloaded = Journal::open(&paths, now).expect("재로드");
    assert!(reloaded.is_complete(&music_like_key(Service::Spotify, "spF039")));
    assert!(!reloaded.is_complete(&music_like_key(Service::Spotify, "spF040")));
    assert!(!reloaded.is_complete(&music_like_key(Service::Spotify, "spF041")));
}
