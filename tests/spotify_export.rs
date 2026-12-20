use std::fs::File;
use std::io::Write;
use std::path::Path;

use chrono::{TimeZone, Utc};
use subscription_toolkit::music::Service;
use subscription_toolkit::spotify::{
    load_spotify_export, parse_playlist_export, parse_your_library,
};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

fn fixed_now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 20, 4, 0, 0)
        .single()
        .expect("유효한 시각")
}

#[test]
fn loads_directory_export_and_counts_unsupported() {
    let snapshot =
        load_spotify_export(Path::new("tests/fixtures/spotify"), fixed_now()).expect("파싱 성공");
    assert_eq!(snapshot.service, Service::Spotify);
    assert_eq!(snapshot.fetched_at, fixed_now());

    // 중복 트랙 제거되어 1곡만 남아야 한다.
    assert_eq!(snapshot.likes.len(), 1);
    assert_eq!(snapshot.likes[0].key.to_string(), "spotify:1001exactABC");
    assert_eq!(snapshot.likes[0].title, "Blue Horizon");
    assert_eq!(snapshot.likes[0].artists, vec!["Dawn Chorus"]);
    assert_eq!(snapshot.likes[0].album.as_deref(), Some("Morning Light"));
    assert_eq!(snapshot.likes[0].duration_ms, None);

    // 플레이리스트 1개, 정상 곡 1개
    assert_eq!(snapshot.playlists.len(), 1);
    assert_eq!(snapshot.playlists[0].title, "Commute Mix");
    assert_eq!(snapshot.playlists[0].items.len(), 1);
    assert_eq!(
        snapshot.playlists[0].items[0].key.to_string(),
        "spotify:2001nightDRV"
    );
    assert_eq!(
        snapshot.playlists[0].items[0].added_at.as_deref(),
        Some("2026-09-15")
    );

    // unsupported: 좋아요(URI 누락 + local URI = 2) + 플레이리스트(episode + localTrack + URI 누락 = 3)
    assert_eq!(snapshot.unsupported_count, 5);
}

#[test]
fn zip_export_matches_directory_export() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let zip_path = dir.path().join("my_spotify_data.zip");
    {
        let file = File::create(&zip_path).expect("zip 생성");
        let mut writer = ZipWriter::new(file);
        for name in ["YourLibrary.json", "Playlist1.json"] {
            let content =
                std::fs::read(Path::new("tests/fixtures/spotify").join(name)).expect("픽스처 읽기");
            writer
                .start_file(
                    format!("Spotify Account Data/{name}"),
                    SimpleFileOptions::default(),
                )
                .expect("엔트리 시작");
            writer.write_all(&content).expect("엔트리 쓰기");
        }
        writer.finish().expect("zip 완료");
    }

    let from_dir =
        load_spotify_export(Path::new("tests/fixtures/spotify"), fixed_now()).expect("dir 파싱");
    let from_zip = load_spotify_export(&zip_path, fixed_now()).expect("zip 파싱");
    assert_eq!(from_dir, from_zip);
}

#[test]
fn handles_empty_files_and_missing_paths() {
    let (likes, skipped) = parse_your_library(br#"{}"#).expect("빈 라이브러리");
    assert!(likes.is_empty());
    assert_eq!(skipped, 0);

    let (playlists, skipped) =
        parse_playlist_export(br#"{"playlists":[]}"#, "Playlist1.json").expect("빈 플레이리스트");
    assert!(playlists.is_empty());
    assert_eq!(skipped, 0);

    let dir = tempfile::tempdir().expect("임시 디렉터리");
    assert!(load_spotify_export(&dir.path().join("missing"), fixed_now()).is_err());
    assert!(load_spotify_export(dir.path(), fixed_now()).is_err());
    assert!(parse_your_library(b"not-json").is_err());
}

#[test]
fn playlist_id_is_deterministic() {
    let a = load_spotify_export(Path::new("tests/fixtures/spotify"), fixed_now()).expect("첫 파싱");
    let b =
        load_spotify_export(Path::new("tests/fixtures/spotify"), fixed_now()).expect("둘째 파싱");
    assert_eq!(a.playlists[0].id, b.playlists[0].id);
}
