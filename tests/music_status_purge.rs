use assert_cmd::Command;
use chrono::{Duration, TimeZone, Utc};
use serde_json::Value;
use subscription_toolkit::auth::spotify::{SpotifyStoredToken, SpotifyTokenStore};
use subscription_toolkit::migrate::journal::{Journal, JournalStatus};
use subscription_toolkit::music::{
    DecidedBy, LibrarySnapshot, PairsStore, ReviewItem, ReviewState, ReviewStore, Service, Track,
    TrackKey, TrackKind, build_music_status, music_like_key, save_music_snapshot, save_pairs,
    save_review,
};
use subscription_toolkit::paths::Paths;

fn base_time() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0)
        .single()
        .expect("시각")
}

fn sp_track(id: &str) -> Track {
    Track {
        key: TrackKey::spotify(id).expect("키"),
        title: id.into(),
        artists: vec!["Artist".into()],
        album: None,
        duration_ms: Some(180_000),
        isrc: None,
        kind: TrackKind::Song,
        added_at: None,
        play_count: None,
    }
}

#[test]
fn status_reports_counts_and_enforces_30_day_retention_boundary() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let saved_at = base_time();

    let snapshot = LibrarySnapshot {
        service: Service::Spotify,
        fetched_at: saved_at,
        likes: vec![
            sp_track("tPairedDone"),
            sp_track("tPairedTodo"),
            sp_track("tReview"),
            sp_track("tUnmatched"),
            sp_track("tRejected"),
            sp_track("tUnsearched"),
        ],
        playlists: vec![],
        unsupported_count: 0,
        skipped_playlists: vec![],
    };
    save_music_snapshot(&paths, &snapshot).expect("스냅샷");

    let mut pairs = PairsStore::default();
    pairs.upsert_pair(
        &TrackKey::spotify("tPairedDone").expect("키"),
        &TrackKey::ytmusic("ytDone").expect("키"),
        DecidedBy::Heuristic,
        Some(0.95),
        saved_at,
    );
    pairs.upsert_pair(
        &TrackKey::spotify("tPairedTodo").expect("키"),
        &TrackKey::ytmusic("ytTodo").expect("키"),
        DecidedBy::Review,
        None,
        saved_at,
    );
    pairs.upsert_rejected(
        &TrackKey::spotify("tRejected").expect("키"),
        Service::YtMusic,
        saved_at,
    );
    save_pairs(&paths, &pairs).expect("쌍");

    let mut review = ReviewStore::empty(saved_at);
    review.upsert_item(
        ReviewItem {
            source: sp_track("tReview"),
            target_service: Service::YtMusic,
            state: ReviewState::Review,
            candidates: vec![],
            updated_at: saved_at,
        },
        saved_at,
    );
    review.upsert_item(
        ReviewItem {
            source: sp_track("tUnmatched"),
            target_service: Service::YtMusic,
            state: ReviewState::Unmatched,
            candidates: vec![],
            updated_at: saved_at,
        },
        saved_at,
    );
    save_review(&paths, &review).expect("검토");

    let mut journal = Journal::open(&paths, saved_at).expect("journal");
    journal
        .record(
            &music_like_key(Service::YtMusic, "ytDone"),
            JournalStatus::Success,
            None,
            saved_at,
        )
        .expect("기록");

    // 30일 정각: 유지되어야 한다.
    let at_30d = saved_at + Duration::days(30);
    let report = build_music_status(&paths, at_30d).expect("상태 조회");
    assert_eq!(report.pruned_expired, 0);
    assert_eq!(report.total_pairs, 2);
    assert!(report.to_ytmusic.has_snapshot);
    assert_eq!(report.to_ytmusic.total, 6);
    assert_eq!(report.to_ytmusic.paired, 2);
    assert_eq!(report.to_ytmusic.review, 1);
    assert_eq!(report.to_ytmusic.unmatched, 1);
    assert_eq!(report.to_ytmusic.rejected, 1);
    assert_eq!(report.to_ytmusic.unsearched, 1);
    assert_eq!(report.to_ytmusic.remaining_writes, 1);
    assert!(!report.to_spotify.has_snapshot);

    // 30일 + 1초: 스냅샷과 검토 파일은 삭제되고, 확정 쌍은 유지된다.
    let after_30d = saved_at + Duration::days(30) + Duration::seconds(1);
    let report_after = build_music_status(&paths, after_30d).expect("만료 후 상태");
    assert_eq!(report_after.pruned_expired, 2);
    assert!(!report_after.to_ytmusic.has_snapshot);
    assert!(!paths.music_snapshot("spotify").exists());
    assert!(!paths.music_review().exists());
    assert!(paths.music_pairs().exists());
    assert_eq!(report_after.total_pairs, 2);
}

#[test]
fn purge_removes_music_data_and_tokens_flag_removes_spotify_token() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let now = base_time();

    save_music_snapshot(
        &paths,
        &LibrarySnapshot {
            service: Service::Spotify,
            fetched_at: now,
            likes: vec![sp_track("abc")],
            playlists: vec![],
            unsupported_count: 0,
            skipped_playlists: vec![],
        },
    )
    .expect("스냅샷");
    save_pairs(&paths, &PairsStore::default()).expect("쌍");
    SpotifyTokenStore::new(paths.clone())
        .save(&SpotifyStoredToken {
            client_id: "cid".into(),
            refresh_token: "rt".into(),
            access_token: Some("at".into()),
            expires_at: None,
            scope: None,
        })
        .expect("토큰");

    // 1. stk music status --json
    let out = Command::cargo_bin("stk")
        .expect("바이너리")
        .env("STK_HOME", dir.path())
        .args(["music", "status", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v: Value = serde_json::from_slice(&out).expect("JSON");
    assert_eq!(v["schema_version"], 1);

    // 2. stk purge --yes → data/music/ 삭제, Spotify 토큰 유지
    Command::cargo_bin("stk")
        .expect("바이너리")
        .env("STK_HOME", dir.path())
        .args(["purge", "--yes"])
        .assert()
        .success();
    assert!(!paths.music_dir().exists());
    assert!(paths.spotify_token().exists());

    // 3. 다시 data/music/ 생성 후 stk purge --tokens --yes → 둘 다 삭제
    save_pairs(&paths, &PairsStore::default()).expect("쌍 재저장");
    Command::cargo_bin("stk")
        .expect("바이너리")
        .env("STK_HOME", dir.path())
        .args(["purge", "--tokens", "--yes"])
        .assert()
        .success();
    assert!(!paths.music_dir().exists());
    assert!(!paths.spotify_token().exists());
}

#[test]
fn status_remaining_writes_excludes_tracks_already_in_target_snapshot() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let now = base_time();

    let source = LibrarySnapshot {
        service: Service::Spotify,
        fetched_at: now,
        likes: vec![sp_track("sExisting"), sp_track("sTodo")],
        playlists: vec![],
        unsupported_count: 0,
        skipped_playlists: vec![],
    };
    save_music_snapshot(&paths, &source).expect("원본 스냅샷");

    let target = LibrarySnapshot {
        service: Service::YtMusic,
        fetched_at: now,
        likes: vec![Track {
            key: TrackKey::ytmusic("ytExisting").expect("키"),
            title: "Existing".into(),
            artists: vec!["Artist".into()],
            album: None,
            duration_ms: Some(180_000),
            isrc: None,
            kind: TrackKind::Song,
            added_at: None,
            play_count: None,
        }],
        playlists: vec![],
        unsupported_count: 0,
        skipped_playlists: vec![],
    };
    save_music_snapshot(&paths, &target).expect("대상 스냅샷");

    let mut pairs = PairsStore::default();
    pairs.upsert_pair(
        &TrackKey::spotify("sExisting").expect("키"),
        &TrackKey::ytmusic("ytExisting").expect("키"),
        DecidedBy::Heuristic,
        Some(1.0),
        now,
    );
    pairs.upsert_pair(
        &TrackKey::spotify("sTodo").expect("키"),
        &TrackKey::ytmusic("ytTodo").expect("키"),
        DecidedBy::Heuristic,
        Some(1.0),
        now,
    );
    save_pairs(&paths, &pairs).expect("쌍");

    let report = build_music_status(&paths, now).expect("상태");
    assert_eq!(report.to_ytmusic.paired, 2);
    assert_eq!(
        report.to_ytmusic.remaining_writes, 1,
        "대상 스냅샷에 이미 있는 곡은 remaining_writes에서 제외되어야 한다"
    );
}
