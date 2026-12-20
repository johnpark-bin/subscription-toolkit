use assert_cmd::Command;
use chrono::{TimeZone, Utc};
use predicates::prelude::*;
use serde_json::{Value, json};
use subscription_toolkit::music::{
    LibrarySnapshot, Service, Track, TrackKey, TrackKind, load_pairs, load_review,
    save_music_snapshot,
};
use subscription_toolkit::paths::Paths;
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn stk(home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("stk").expect("바이너리");
    cmd.env("STK_HOME", home.path());
    cmd
}

#[test]
fn music_auth_status_and_missing_token_exit_3() {
    let home = tempfile::tempdir().expect("임시 디렉터리");

    let out = stk(&home)
        .args(["music", "auth", "status", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v: Value = serde_json::from_slice(&out).expect("JSON");
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["logged_in"], false);

    // 토큰 없이 API pull 실행 시 종료 코드 3
    stk(&home)
        .args(["music", "pull", "--from", "spotify"])
        .env_remove("STK_SPOTIFY_ACCESS_TOKEN")
        .assert()
        .code(3)
        .stderr(predicate::str::contains("stk music auth login"));
}

#[test]
fn music_pull_export_and_review_apply_flow() {
    let home = tempfile::tempdir().expect("임시 디렉터리");

    // 1. 내보내기 디렉터리 pull
    let out = stk(&home)
        .args([
            "music",
            "pull",
            "--from",
            "spotify",
            "--export",
            "tests/fixtures/spotify",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let summary: Value = serde_json::from_slice(&out).expect("JSON");
    assert_eq!(summary["schema_version"], 1);
    assert_eq!(summary["from"], "spotify");
    assert_eq!(summary["likes"], 1);
    assert_eq!(summary["playlists"], 1);
    assert_eq!(summary["unsupported"], 5);

    // 2. 잘못된 항목이 섞인 판정 파일 반영 → 종료 코드 5, 유효 항목은 반영됨
    let decision_file = home.path().join("decisions.json");
    std::fs::write(
        &decision_file,
        serde_json::to_vec_pretty(&json!({
            "schema_version": 1,
            "decisions": [
                { "source": "spotify:1001exactABC", "action": "accept", "target": "ytmusic:dQw4w9WgXcQ" },
                { "source": "spotify:2001nightDRV", "action": "reject" },
                { "source": "spotify:3001badDir", "action": "accept", "target": "spotify:wrongDir" },
                { "source": "bad-key", "action": "reject" }
            ]
        }))
        .expect("직렬화"),
    )
    .expect("파일 쓰기");

    let apply_out = stk(&home)
        .args([
            "music",
            "review",
            "apply",
            "--file",
            decision_file.to_str().expect("경로"),
            "--json",
        ])
        .assert()
        .code(5)
        .get_output()
        .stdout
        .clone();
    let applied: Value = serde_json::from_slice(&apply_out).expect("JSON");
    assert_eq!(applied["accepted"], 1);
    assert_eq!(applied["rejected_count"], 1);
    assert_eq!(applied["invalid"].as_array().expect("배열").len(), 2);

    // 3. 같은 유효 판정 파일 재적용 → 멱등 (종료 코드 0)
    let idempotent_file = home.path().join("valid.json");
    std::fs::write(
        &idempotent_file,
        serde_json::to_vec_pretty(&json!({
            "schema_version": 1,
            "decisions": [
                { "source": "spotify:1001exactABC", "action": "accept", "target": "ytmusic:dQw4w9WgXcQ" },
                { "source": "spotify:2001nightDRV", "action": "reject" }
            ]
        }))
        .expect("직렬화"),
    )
    .expect("파일 쓰기");
    stk(&home)
        .args([
            "music",
            "review",
            "apply",
            "--file",
            idempotent_file.to_str().expect("경로"),
        ])
        .assert()
        .success();

    let paths = Paths::with_root(home.path());
    let pairs = load_pairs(&paths).expect("쌍 로드");
    assert_eq!(pairs.pairs.len(), 1);
    assert_eq!(pairs.rejected.len(), 1);
}

#[tokio::test]
async fn music_match_twice_makes_zero_requests_on_second_run() {
    let home = tempfile::tempdir().expect("임시 디렉터리");
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tracks": {
                "items": [
                    {
                        "id": "matchedSp01",
                        "name": "Blue Horizon",
                        "type": "track",
                        "artists": [{"name": "Dawn Chorus"}],
                        "album": {"name": "Morning Light"},
                        "duration_ms": 215000
                    }
                ],
                "next": null
            }
        })))
        .mount(&server)
        .await;

    let paths = Paths::with_root(home.path());
    let now = Utc
        .with_ymd_and_hms(2026, 12, 20, 4, 0, 0)
        .single()
        .expect("시각");
    let snapshot = LibrarySnapshot {
        service: Service::YtMusic,
        fetched_at: now,
        likes: vec![Track {
            key: TrackKey::ytmusic("ytVid001").expect("키"),
            title: "Blue Horizon".into(),
            artists: vec!["Dawn Chorus".into()],
            album: Some("Morning Light".into()),
            duration_ms: Some(215_000),
            isrc: None,
            kind: TrackKind::Song,
            added_at: None,
            play_count: None,
        }],
        playlists: vec![],
        unsupported_count: 0,
        skipped_playlists: vec![],
    };
    save_music_snapshot(&paths, &snapshot).expect("스냅샷 저장");

    // 1회 실행: 검색 1건, 자동 확정 1건
    let out1 = stk(&home)
        .args(["music", "match", "--to", "spotify", "--json"])
        .env("STK_SPOTIFY_API_BASE", server.uri())
        .env("STK_SPOTIFY_ACCESS_TOKEN", "test-token")
        .env("STK_SPOTIFY_RETRY_BASE_MS", "0")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v1: Value = serde_json::from_slice(&out1).expect("JSON");
    assert_eq!(v1["searched"], 1);
    assert_eq!(v1["auto_matched"], 1);
    let reqs_after_first = server.received_requests().await.expect("요청").len();
    assert_eq!(reqs_after_first, 1);

    // 2회 실행: 검색 0건
    let out2 = stk(&home)
        .args(["music", "match", "--to", "spotify", "--json"])
        .env("STK_SPOTIFY_API_BASE", server.uri())
        .env("STK_SPOTIFY_ACCESS_TOKEN", "test-token")
        .env("STK_SPOTIFY_RETRY_BASE_MS", "0")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v2: Value = serde_json::from_slice(&out2).expect("JSON");
    assert_eq!(v2["searched"], 0);
    assert_eq!(v2["already_paired"], 1);
    assert_eq!(
        server.received_requests().await.expect("요청").len(),
        reqs_after_first
    );

    let pairs = load_pairs(&paths).expect("쌍");
    assert_eq!(pairs.pairs.len(), 1);
    let review = load_review(&paths, now).expect("검토");
    assert!(review.items.is_empty());
}
