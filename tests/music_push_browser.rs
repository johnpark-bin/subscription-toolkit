//! YouTube Music 브라우저 백엔드(`--via browser`) 푸시·대상 상태 테스트.

use std::sync::{Arc, Mutex};

use assert_cmd::Command;
use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use serde_json::Value;

use subscription_toolkit::migrate::journal::{Journal, JournalStatus};
use subscription_toolkit::music::{
    BrowserWriteError, DecidedBy, LibrarySnapshot, MusicSyncType, PairsStore, Playlist,
    ReviewStore, Service, Track, TrackKey, TrackKind, YtMusicBrowserPushOptions,
    YtMusicBrowserWriter, build_music_plan, load_pairs, music_like_key, music_playlist_item_key,
    music_playlist_key, push_to_ytmusic_browser, save_music_snapshot, save_pairs,
    target_state_from_snapshot,
};
use subscription_toolkit::paths::Paths;

fn fixed_now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 20, 4, 0, 0)
        .single()
        .expect("시각")
}

fn track(service: Service, id: &str, title: &str, added_at: Option<&str>) -> Track {
    let key = match service {
        Service::Spotify => TrackKey::spotify(id).expect("키"),
        Service::YtMusic => TrackKey::ytmusic(id).expect("키"),
    };
    Track {
        key,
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

struct FakeWriter {
    calls: Arc<Mutex<Vec<String>>>,
    fail_likes: Vec<(String, BrowserWriteError)>,
    playlist_full: bool,
    auth_on: Option<String>,
}

impl FakeWriter {
    fn new() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            fail_likes: vec![],
            playlist_full: false,
            auth_on: None,
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("잠금").clone()
    }
}

#[async_trait]
impl YtMusicBrowserWriter for FakeWriter {
    async fn like(&mut self, video_id: &str) -> Result<(), BrowserWriteError> {
        if self.auth_on.as_deref() == Some(video_id) {
            return Err(BrowserWriteError::Auth("세션 만료".into()));
        }
        self.calls
            .lock()
            .expect("잠금")
            .push(format!("like:{video_id}"));
        if let Some((_, error)) = self
            .fail_likes
            .iter()
            .find(|(id, _)| id == video_id)
            .cloned()
        {
            return Err(error);
        }
        Ok(())
    }

    async fn create_playlist(
        &mut self,
        title: &str,
        _description: &str,
    ) -> Result<String, BrowserWriteError> {
        if self.auth_on.as_deref() == Some(title) {
            return Err(BrowserWriteError::Auth("세션 만료".into()));
        }
        self.calls
            .lock()
            .expect("잠금")
            .push(format!("create:{title}"));
        Ok(format!("PL_{title}"))
    }

    async fn add_playlist_item(
        &mut self,
        playlist_id: &str,
        video_id: &str,
    ) -> Result<(), BrowserWriteError> {
        self.calls
            .lock()
            .expect("잠금")
            .push(format!("add:{playlist_id}:{video_id}"));
        if self.playlist_full {
            return Err(BrowserWriteError::PlaylistFull(
                "maximum playlist size".into(),
            ));
        }
        Ok(())
    }
}

fn setup(
    dir: &std::path::Path,
) -> (
    Paths,
    LibrarySnapshot,
    LibrarySnapshot,
    PairsStore,
    ReviewStore,
) {
    let paths = Paths::with_root(dir);
    let now = fixed_now();
    let source = LibrarySnapshot {
        service: Service::Spotify,
        fetched_at: now,
        likes: vec![
            track(Service::Spotify, "sp1", "Oldest", Some("2026-01-01")),
            track(Service::Spotify, "sp2", "Existing", Some("2026-02-01")),
            track(Service::Spotify, "sp3", "Newest", Some("2026-03-01")),
        ],
        playlists: vec![Playlist {
            id: "plSrc1".into(),
            title: "Roadtrip".into(),
            description: None,
            owner_id: None,
            is_owned: true,
            items: vec![
                track(Service::Spotify, "sp1", "Oldest", None),
                track(Service::Spotify, "sp3", "Newest", None),
            ],
        }],
        unsupported_count: 0,
        skipped_playlists: vec![],
    };
    let target = LibrarySnapshot {
        service: Service::YtMusic,
        fetched_at: now,
        likes: vec![track(Service::YtMusic, "yt2", "Existing", None)],
        playlists: vec![],
        unsupported_count: 0,
        skipped_playlists: vec![],
    };
    let mut pairs = PairsStore::default();
    for (sp, yt) in [("sp1", "yt1"), ("sp2", "yt2"), ("sp3", "yt3")] {
        pairs.upsert_pair(
            &TrackKey::spotify(sp).expect("키"),
            &TrackKey::ytmusic(yt).expect("키"),
            DecidedBy::Heuristic,
            Some(0.95),
            now,
        );
    }
    let review = ReviewStore::empty(now);
    (paths, source, target, pairs, review)
}

#[test]
fn target_state_from_snapshot_builds_likes_playlists_and_items() {
    let target = LibrarySnapshot {
        service: Service::YtMusic,
        fetched_at: fixed_now(),
        likes: vec![track(Service::YtMusic, "ytA", "A", None)],
        playlists: vec![Playlist {
            id: "PL1".into(),
            title: "Mix".into(),
            description: None,
            owner_id: None,
            is_owned: true,
            items: vec![track(Service::YtMusic, "ytB", "B", None)],
        }],
        unsupported_count: 0,
        skipped_playlists: vec![],
    };
    let state = target_state_from_snapshot(&target);
    assert!(state.liked_ids.contains("ytA"));
    assert_eq!(
        state.playlists_by_title.get("Mix"),
        Some(&vec!["PL1".to_string()])
    );
    assert!(state.playlist_items["PL1"].contains("ytB"));
}

#[tokio::test]
async fn browser_push_skips_existing_likes_creates_playlist_and_is_idempotent() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let now = fixed_now();
    let (paths, source, target, pairs, review) = setup(dir.path());
    save_music_snapshot(&paths, &source).expect("원본 저장");
    save_music_snapshot(&paths, &target).expect("대상 저장");
    save_pairs(&paths, &pairs).expect("쌍 저장");

    let journal = Journal::open(&paths, now).expect("journal");
    let state = target_state_from_snapshot(&target);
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
    // yt2는 대상에 이미 좋아요되어 있다.
    assert_eq!(plan.likes_to_add, vec!["yt1", "yt3"]);
    assert_eq!(plan.playlists_to_create(), 1);
    assert_eq!(plan.items_to_add(), 2);

    let mut writer = FakeWriter::new();
    let summary = push_to_ytmusic_browser(
        &paths,
        Some(&mut writer),
        &plan,
        &YtMusicBrowserPushOptions {
            limit: None,
            dry_run: false,
        },
        now,
    )
    .await
    .expect("브라우저 push");
    assert_eq!(summary.likes.success, 2);
    assert_eq!(summary.playlists.success, 1);
    assert_eq!(summary.playlist_items.success, 2);
    assert_eq!(
        writer.calls(),
        vec![
            "like:yt1",
            "like:yt3",
            "create:Roadtrip",
            "add:PL_Roadtrip:yt1",
            "add:PL_Roadtrip:yt3"
        ]
    );

    // journal 키가 API 경로와 같은 규칙으로 기록된다.
    let journal = Journal::open(&paths, now).expect("journal");
    assert!(journal.is_complete(&music_like_key(Service::YtMusic, "yt1")));
    assert!(journal.is_complete(&music_playlist_key(Service::YtMusic, "plSrc1")));
    assert!(journal.is_complete(&music_playlist_item_key(Service::YtMusic, "plSrc1", "yt3")));
    let entry = journal
        .entries()
        .iter()
        .find(|entry| entry.key == music_playlist_key(Service::YtMusic, "plSrc1"))
        .expect("플레이리스트 매핑 항목");
    assert_eq!(
        entry
            .detail
            .as_ref()
            .and_then(|detail| detail["target_playlist_id"].as_str()),
        Some("PL_Roadtrip")
    );

    // 같은 계획을 다시 실행해도 새 쓰기 요청이 없다.
    writer.calls.lock().expect("잠금").clear();
    let second = push_to_ytmusic_browser(
        &paths,
        Some(&mut writer),
        &plan,
        &YtMusicBrowserPushOptions {
            limit: None,
            dry_run: false,
        },
        now,
    )
    .await
    .expect("재실행");
    assert_eq!(second.likes.success, 0);
    assert_eq!(second.playlists.success, 0);
    assert_eq!(second.playlist_items.success, 0);
    assert!(second.likes.skipped >= 2);
    assert!(
        writer.calls().is_empty(),
        "이미 완료된 작업은 다시 쓰지 않는다"
    );
}

#[tokio::test]
async fn browser_push_handles_limit_skippable_failure_and_playlist_full() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let now = fixed_now();
    let (paths, source, target, pairs, review) = setup(dir.path());
    let journal = Journal::open(&paths, now).expect("journal");
    let state = target_state_from_snapshot(&target);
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

    // --limit 1: 좋아요 1건만 시도하고 limit_reached 표시.
    let mut writer = FakeWriter::new();
    let limited = push_to_ytmusic_browser(
        &paths,
        Some(&mut writer),
        &plan,
        &YtMusicBrowserPushOptions {
            limit: Some(1),
            dry_run: false,
        },
        now,
    )
    .await
    .expect("제한 push");
    assert_eq!(limited.likes.success, 1);
    assert!(limited.likes.limit_reached);
    assert_eq!(
        writer
            .calls()
            .iter()
            .filter(|c| c.starts_with("like:"))
            .count(),
        1
    );

    // 새 경로에서 건너뜀/실패/플레이리스트 상한 처리.
    let dir2 = tempfile::tempdir().expect("임시 디렉터리");
    let (paths2, source2, target2, pairs2, review2) = setup(dir2.path());
    let journal2 = Journal::open(&paths2, now).expect("journal");
    let state2 = target_state_from_snapshot(&target2);
    let plan2 = build_music_plan(
        &source2,
        Service::YtMusic,
        &state2,
        &pairs2,
        &review2,
        &journal2,
        &[MusicSyncType::Likes],
        &[],
    );
    let mut fail_writer = FakeWriter::new();
    fail_writer.fail_likes = vec![
        (
            "yt1".into(),
            BrowserWriteError::Skippable("videoNotFound".into()),
        ),
        ("yt3".into(), BrowserWriteError::Failed("HTTP 500".into())),
    ];
    let summary = push_to_ytmusic_browser(
        &paths2,
        Some(&mut fail_writer),
        &plan2,
        &YtMusicBrowserPushOptions {
            limit: None,
            dry_run: false,
        },
        now,
    )
    .await
    .expect("오류 처리 push");
    assert_eq!(summary.likes.skipped, 1);
    assert_eq!(summary.likes.failed, 1);
    let journal2 = Journal::open(&paths2, now).expect("journal");
    assert!(
        journal2
            .entries()
            .iter()
            .any(|entry| entry.key == music_like_key(Service::YtMusic, "yt1")
                && entry.status == JournalStatus::Skipped)
    );
    assert!(
        journal2
            .entries()
            .iter()
            .any(|entry| entry.key == music_like_key(Service::YtMusic, "yt3")
                && entry.status == JournalStatus::Failed)
    );

    // 플레이리스트 상한: 첫 항목에서 PlaylistFull이면 나머지 항목도 건너뛴다.
    let dir3 = tempfile::tempdir().expect("임시 디렉터리");
    let (paths3, source3, target3, pairs3, review3) = setup(dir3.path());
    let journal3 = Journal::open(&paths3, now).expect("journal");
    let state3 = target_state_from_snapshot(&target3);
    let plan3 = build_music_plan(
        &source3,
        Service::YtMusic,
        &state3,
        &pairs3,
        &review3,
        &journal3,
        &[MusicSyncType::Playlists],
        &[],
    );
    let mut full_writer = FakeWriter::new();
    full_writer.playlist_full = true;
    let summary = push_to_ytmusic_browser(
        &paths3,
        Some(&mut full_writer),
        &plan3,
        &YtMusicBrowserPushOptions {
            limit: None,
            dry_run: false,
        },
        now,
    )
    .await
    .expect("상한 push");
    assert_eq!(summary.playlists.success, 1);
    assert_eq!(summary.playlist_items.skipped, 2);
    assert_eq!(summary.playlist_items.failed, 0);
}

#[tokio::test]
async fn browser_push_auth_error_maps_to_exit_code_3() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let now = fixed_now();
    let (paths, source, target, pairs, review) = setup(dir.path());
    let journal = Journal::open(&paths, now).expect("journal");
    let state = target_state_from_snapshot(&target);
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
    let mut writer = FakeWriter::new();
    writer.auth_on = Some("yt1".into());
    let error = push_to_ytmusic_browser(
        &paths,
        Some(&mut writer),
        &plan,
        &YtMusicBrowserPushOptions {
            limit: None,
            dry_run: false,
        },
        now,
    )
    .await
    .expect_err("인증 오류");
    assert_eq!(error.exit_code(), 3);
}

#[test]
fn cli_plan_and_dry_run_push_use_browser_snapshot_without_cdp_or_quota() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let (paths, source, target, pairs, _review) = setup(dir.path());
    save_music_snapshot(&paths, &source).expect("원본 저장");
    save_music_snapshot(&paths, &target).expect("대상 저장");
    save_pairs(&paths, &pairs).expect("쌍 저장");

    let mut plan_cmd = Command::cargo_bin("stk").expect("바이너리");
    plan_cmd.env("STK_HOME", dir.path());
    let out = plan_cmd
        .args([
            "music", "plan", "--to", "ytmusic", "--via", "browser", "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let plan_json: Value = serde_json::from_slice(&out).expect("JSON");
    assert_eq!(plan_json["likes_to_add"], 2);
    assert_eq!(plan_json["playlists_to_create"], 1);
    assert_eq!(plan_json["items_to_add"], 2);
    assert!(
        plan_json.get("quota").is_none(),
        "브라우저 계획에는 쿼터 추정이 없다"
    );

    let mut push_cmd = Command::cargo_bin("stk").expect("바이너리");
    push_cmd.env("STK_HOME", dir.path());
    let out = push_cmd
        .args([
            "music",
            "push",
            "--to",
            "ytmusic",
            "--via",
            "browser",
            "--dry-run",
            "--yes",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let push_json: Value = serde_json::from_slice(&out).expect("JSON");
    assert_eq!(push_json["dry_run"], true);
    assert_eq!(push_json["likes"]["success"], 2);
    assert_eq!(push_json["playlists"]["success"], 1);
    assert_eq!(push_json["playlist_items"]["success"], 2);
    // dry-run은 쿼터 장부를 만들지 않는다.
    assert!(!paths.data_dir().join("quota.json").exists());
    let _ = load_pairs(&paths).expect("쌍");

    // 브라우저 백엔드는 YouTube Music 대상에서만 지원한다.
    let mut bad = Command::cargo_bin("stk").expect("바이너리");
    bad.env("STK_HOME", dir.path());
    bad.args(["music", "plan", "--to", "spotify", "--via", "browser"])
        .assert()
        .code(2);
}
