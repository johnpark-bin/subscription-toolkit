mod support;

use chrono::{TimeZone, Utc};
use subscription_toolkit::migrate::journal::{Journal, JournalStatus};
use subscription_toolkit::migrate::model::DataType;
use subscription_toolkit::music::{
    DecidedBy, LibrarySnapshot, MusicSyncType, PairsStore, Playlist, ReviewItem, ReviewState,
    ReviewStore, Service, Track, TrackKey, TrackKind, YtMusicPushOptions, build_music_plan,
    fetch_ytmusic_target_state, music_like_key, music_playlist_item_key, music_playlist_key,
    push_to_ytmusic,
};
use subscription_toolkit::paths::Paths;
use support::FakeApi;

fn fixed_now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 20, 4, 0, 0)
        .single()
        .expect("시각")
}

fn sp_track(id: &str, title: &str, added_at: Option<&str>) -> Track {
    Track {
        key: TrackKey::spotify(id).expect("키"),
        title: title.into(),
        artists: vec!["Artist".into()],
        album: None,
        duration_ms: Some(200_000),
        isrc: None,
        kind: TrackKind::Song,
        added_at: added_at.map(ToString::to_string),
        play_count: None,
    }
}

fn setup_fixtures() -> (LibrarySnapshot, PairsStore, ReviewStore) {
    let now = fixed_now();
    let source = LibrarySnapshot {
        service: Service::Spotify,
        fetched_at: now,
        likes: vec![
            sp_track("sp1", "Oldest", Some("2026-01-01")),
            sp_track("sp2", "Already Liked", Some("2026-02-01")),
            sp_track("sp3", "Newest", Some("2026-03-01")),
            sp_track("sp4", "In Review", Some("2026-04-01")),
            sp_track("sp5", "No Pair", Some("2026-05-01")),
        ],
        playlists: vec![Playlist {
            id: "plSrc1".into(),
            title: "Roadtrip".into(),
            description: None,
            owner_id: None,
            is_owned: true,
            items: vec![
                sp_track("sp1", "Oldest", None),
                sp_track("sp3", "Newest", None),
            ],
        }],
        unsupported_count: 0,
        skipped_playlists: vec![],
    };

    let mut pairs = PairsStore::default();
    pairs.upsert_pair(
        &TrackKey::spotify("sp1").expect("키"),
        &TrackKey::ytmusic("yt1").expect("키"),
        DecidedBy::Heuristic,
        Some(0.95),
        now,
    );
    pairs.upsert_pair(
        &TrackKey::spotify("sp2").expect("키"),
        &TrackKey::ytmusic("yt2").expect("키"),
        DecidedBy::Heuristic,
        Some(0.95),
        now,
    );
    pairs.upsert_pair(
        &TrackKey::spotify("sp3").expect("키"),
        &TrackKey::ytmusic("yt3").expect("키"),
        DecidedBy::Review,
        None,
        now,
    );

    let mut review = ReviewStore::empty(now);
    review.upsert_item(
        ReviewItem {
            source: sp_track("sp4", "In Review", None),
            target_service: Service::YtMusic,
            state: ReviewState::Review,
            candidates: vec![],
            updated_at: now,
        },
        now,
    );

    (source, pairs, review)
}

#[tokio::test]
async fn plan_and_push_ytmusic_is_idempotent_and_respects_existing_state() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let now = fixed_now();
    let (source, pairs, review) = setup_fixtures();

    let yt = FakeApi::new();
    yt.add_like("yt2");

    let journal = Journal::open(&paths, now).expect("journal");
    let state = fetch_ytmusic_target_state(&yt).await.expect("상태");
    let plan = build_music_plan(
        &source,
        Service::YtMusic,
        &state,
        &pairs,
        &review,
        &journal,
        &[MusicSyncType::Likes, MusicSyncType::Playlists],
        &[],
    );

    // 추가 시각 오름차순: yt1 먼저, yt3 다음 (yt2는 이미 좋아요됨)
    assert_eq!(plan.likes_to_add, vec!["yt1", "yt3"]);
    assert_eq!(plan.playlists_to_create(), 1);
    assert_eq!(plan.items_to_add(), 2);
    assert_eq!(plan.skipped_review, 1);
    assert_eq!(plan.skipped_no_pair, 1);

    // plan 계산은 쓰기를 하지 않는다.
    assert_eq!(yt.count_calls("like:"), 0);
    assert_eq!(yt.count_calls("create_playlist:"), 0);

    let summary = push_to_ytmusic(
        &paths,
        &yt,
        &plan,
        &YtMusicPushOptions {
            limit: None,
            budget: 9_500,
            write_cost: None,
            dry_run: false,
        },
        now,
    )
    .await
    .expect("push 성공");
    assert_eq!(summary.likes.success, 2);
    assert_eq!(summary.playlists.success, 1);
    assert_eq!(summary.playlist_items.success, 2);
    assert_eq!(yt.count_calls("like:"), 2);
    assert_eq!(yt.count_calls("create_playlist:"), 1);
    assert_eq!(yt.count_calls("add_playlist_item:"), 2);

    // 2회차 실행: 쓰기 0건 (멱등)
    let journal2 = Journal::open(&paths, now).expect("journal2");
    let state2 = fetch_ytmusic_target_state(&yt).await.expect("상태2");
    let plan2 = build_music_plan(
        &source,
        Service::YtMusic,
        &state2,
        &pairs,
        &review,
        &journal2,
        &[MusicSyncType::Likes, MusicSyncType::Playlists],
        &[],
    );
    assert_eq!(plan2.total_writes(), 0);
    let summary2 = push_to_ytmusic(
        &paths,
        &yt,
        &plan2,
        &YtMusicPushOptions {
            limit: None,
            budget: 9_500,
            write_cost: None,
            dry_run: false,
        },
        now,
    )
    .await
    .expect("push 2회차");
    assert_eq!(summary2.likes.success, 0);
    assert_eq!(yt.count_calls("like:"), 2);
    assert_eq!(yt.count_calls("create_playlist:"), 1);
    assert_eq!(yt.count_calls("add_playlist_item:"), 2);
}

#[tokio::test]
async fn budget_50_stops_second_write_with_exit_4_and_keeps_first_in_journal() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let now = fixed_now();
    let (source, pairs, review) = setup_fixtures();
    let yt = FakeApi::new();
    yt.add_playlist("existingPl", "Roadtrip", &[]);

    let journal = Journal::open(&paths, now).expect("journal");
    let state = fetch_ytmusic_target_state(&yt).await.expect("상태");
    let plan = build_music_plan(
        &source,
        Service::YtMusic,
        &state,
        &pairs,
        &review,
        &journal,
        &[MusicSyncType::Likes],
        &[],
    );

    let err = push_to_ytmusic(
        &paths,
        &yt,
        &plan,
        &YtMusicPushOptions {
            limit: None,
            budget: 50,
            write_cost: Some(50),
            dry_run: false,
        },
        now,
    )
    .await
    .expect_err("예산 소진으로 중단");
    assert_eq!(err.exit_code(), 4);

    let reloaded = Journal::open(&paths, now).expect("journal 재로드");
    assert!(reloaded.is_complete(&music_like_key(Service::YtMusic, "yt1")));
    assert!(!reloaded.is_complete(&music_like_key(Service::YtMusic, "yt3")));
    assert_eq!(yt.count_calls("like:"), 1);
}

#[test]
fn music_journal_keys_do_not_affect_youtube_counts_or_created_map() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let now = fixed_now();

    let mut journal = Journal::open(&paths, now).expect("journal");
    journal
        .record("subscription:UC1", JournalStatus::Success, None, now)
        .expect("기록");
    journal
        .record(
            &music_like_key(Service::YtMusic, "vid1"),
            JournalStatus::Success,
            None,
            now,
        )
        .expect("기록");
    journal
        .record(
            &music_playlist_key(Service::YtMusic, "plSrc"),
            JournalStatus::Success,
            Some(serde_json::json!({ "target_playlist_id": "PLtarget" })),
            now,
        )
        .expect("기록");
    journal
        .record(
            &music_playlist_item_key(Service::YtMusic, "plSrc", "vid1"),
            JournalStatus::Success,
            None,
            now,
        )
        .expect("기록");

    let counts = journal.complete_counts();
    assert_eq!(counts.get(&DataType::Subscriptions).copied(), Some(1));
    assert_eq!(counts.get(&DataType::Playlists).copied(), None);
    assert_eq!(counts.get(&DataType::Likes).copied(), None);
    assert!(journal.created_playlists().is_empty());
}
