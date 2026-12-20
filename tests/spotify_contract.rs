use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use serde_json::json;
use subscription_toolkit::auth::spotify::SpotifyTokenSource;
use subscription_toolkit::error::AppError;
use subscription_toolkit::spotify::{
    HttpSpotifyClient, SpotifyApi, SpotifyApiError, read_spotify_library,
};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

struct RotatingToken {
    calls: AtomicUsize,
}

#[async_trait]
impl SpotifyTokenSource for RotatingToken {
    async fn access_token(&self, force_refresh: bool) -> Result<String, AppError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if force_refresh || n > 0 {
            Ok("fresh-token".into())
        } else {
            Ok("stale-token".into())
        }
    }
}

struct SequenceResponder {
    counter: Arc<AtomicUsize>,
    responses: Vec<ResponseTemplate>,
}

impl Respond for SequenceResponder {
    fn respond(&self, _req: &Request) -> ResponseTemplate {
        let idx = self.counter.fetch_add(1, Ordering::SeqCst);
        self.responses
            .get(idx)
            .cloned()
            .unwrap_or_else(|| self.responses.last().cloned().expect("응답 최소 1개"))
    }
}

fn client(server: &MockServer) -> HttpSpotifyClient {
    HttpSpotifyClient::new(
        server.uri(),
        0,
        Arc::new(RotatingToken {
            calls: AtomicUsize::new(1),
        }),
    )
    .expect("클라이언트 생성")
}

#[tokio::test]
async fn list_saved_tracks_paginates_and_counts_unsupported() {
    let server = MockServer::start().await;
    let next_url = format!("{}/me/tracks?limit=50&offset=1", server.uri());

    Mock::given(method("GET"))
        .and(path("/me/tracks"))
        .and(query_param("offset", "0"))
        .and(header("authorization", "Bearer fresh-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [
                {
                    "added_at": "2026-10-01T00:00:00Z",
                    "track": {
                        "id": "track001",
                        "name": "First Song",
                        "type": "track",
                        "artists": [{"name": "Artist A"}],
                        "album": {"name": "Album A"},
                        "duration_ms": 210000,
                        "external_ids": {"isrc": "USAAA1234567"}
                    }
                },
                {
                    "added_at": "2026-10-02T00:00:00Z",
                    "track": {
                        "id": "ep001",
                        "name": "Podcast Ep",
                        "type": "episode"
                    }
                }
            ],
            "next": next_url
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/me/tracks"))
        .and(query_param("offset", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [
                {
                    "added_at": "2026-10-03T00:00:00Z",
                    "track": {
                        "id": "track002",
                        "name": "Second Song",
                        "type": "track",
                        "artists": [{"name": "Artist B"}],
                        "duration_ms": 180000
                    }
                }
            ],
            "next": null
        })))
        .mount(&server)
        .await;

    let (tracks, unsupported) = client(&server).list_saved_tracks().await.expect("성공");
    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[0].key.to_string(), "spotify:track001");
    assert_eq!(tracks[0].isrc.as_deref(), Some("USAAA1234567"));
    assert_eq!(tracks[1].key.to_string(), "spotify:track002");
    assert_eq!(unsupported, 1);
}

#[tokio::test]
async fn save_tracks_batches_by_40_using_me_library() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/me/library"))
        .respond_with(ResponseTemplate::new(204))
        .expect(2)
        .mount(&server)
        .await;

    let ids: Vec<String> = (0..45).map(|i| format!("t{i:03}")).collect();
    client(&server).save_tracks(&ids).await.expect("저장 성공");

    let reqs = server.received_requests().await.expect("요청 조회");
    assert_eq!(reqs.len(), 2);
    let q0 = reqs[0].url.query().expect("첫 쿼리");
    let q1 = reqs[1].url.query().expect("둘째 쿼리");
    assert!(q0.starts_with("uris="));
    assert_eq!(q0.split("%2C").count(), 40);
    assert_eq!(q1.split("%2C").count(), 5);
}

#[tokio::test]
async fn create_playlist_and_add_items_batch_by_100() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/me/playlists"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": "pl123",
            "name": "My Copy",
            "public": false,
            "items": {"total": 0}
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/playlists/pl123/items"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"snapshot_id": "s1"})))
        .expect(2)
        .mount(&server)
        .await;

    let api = client(&server);
    let created = api
        .create_playlist("My Copy", Some("desc"))
        .await
        .expect("생성 성공");
    assert_eq!(created.id, "pl123");
    assert_eq!(created.public, Some(false));

    let ids: Vec<String> = (0..105).map(|i| format!("id{i:03}")).collect();
    api.add_playlist_items("pl123", &ids)
        .await
        .expect("추가 성공");

    let reqs = server.received_requests().await.expect("요청");
    let create_body: serde_json::Value = reqs[0].body_json().expect("JSON");
    assert_eq!(create_body["public"], false);
    assert_eq!(create_body["name"], "My Copy");
    let add1: serde_json::Value = reqs[1].body_json().expect("JSON");
    let add2: serde_json::Value = reqs[2].body_json().expect("JSON");
    assert_eq!(add1["uris"].as_array().expect("배열").len(), 100);
    assert_eq!(add2["uris"].as_array().expect("배열").len(), 5);
}

#[tokio::test]
async fn search_clamps_limit_to_10() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("type", "track"))
        .and(query_param("limit", "10"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tracks": {
                "items": [
                    {"id": "srch1", "name": "Hit", "type": "track", "artists": [{"name": "A"}]}
                ],
                "next": null
            }
        })))
        .mount(&server)
        .await;

    let found = client(&server)
        .search_tracks("isrc:USAAA1234567", 50)
        .await
        .expect("검색 성공");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].key.to_string(), "spotify:srch1");
}

#[tokio::test]
async fn read_library_skips_404_editorial_playlist_and_parses_item_field() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/me/tracks"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": [], "next": null})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/me/playlists"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [
                {"id": "own1", "name": "Owned", "items": {"total": 1}},
                {"id": "37i9dQZF1DXcBWIGoYBM5M", "name": "Editorial", "items": {"total": 50}}
            ],
            "next": null
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/playlists/own1/items"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [
                {
                    "added_at": "2026-11-01T00:00:00Z",
                    "item": {"id": "trk1", "name": "Feb2026 Item", "type": "track", "artists": [{"name": "X"}]}
                }
            ],
            "next": null
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/playlists/37i9dQZF1DXcBWIGoYBM5M/items"))
        .respond_with(
            ResponseTemplate::new(404).set_body_json(json!({"error": {"message": "Not found"}})),
        )
        .mount(&server)
        .await;

    let now = Utc
        .with_ymd_and_hms(2026, 12, 20, 4, 0, 0)
        .single()
        .expect("시각");
    let snap = read_spotify_library(&client(&server), now)
        .await
        .expect("라이브러리 읽기 성공");
    assert_eq!(snap.playlists.len(), 1);
    assert_eq!(snap.playlists[0].items[0].title, "Feb2026 Item");
    assert_eq!(snap.skipped_playlists.len(), 1);
    assert_eq!(snap.skipped_playlists[0].id, "37i9dQZF1DXcBWIGoYBM5M");
}

#[tokio::test]
async fn unauthorized_refreshes_once_and_429_exhaustion_returns_exit_5() {
    let server = MockServer::start().await;
    let counter = Arc::new(AtomicUsize::new(0));
    Mock::given(method("GET"))
        .and(path("/me/playlists"))
        .respond_with(SequenceResponder {
            counter,
            responses: vec![
                ResponseTemplate::new(401).set_body_json(json!({"error": {"message": "expired"}})),
                ResponseTemplate::new(200).set_body_json(json!({"items": [], "next": null})),
            ],
        })
        .mount(&server)
        .await;

    let rotating = Arc::new(RotatingToken {
        calls: AtomicUsize::new(0),
    });
    let api = HttpSpotifyClient::new(server.uri(), 0, rotating).expect("클라이언트");
    assert!(api.list_playlists().await.is_ok());

    let server_429 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/me/playlists"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "0")
                .set_body_json(json!({"error": {"message": "rate limited"}})),
        )
        .expect(4)
        .mount(&server_429)
        .await;

    let err = client(&server_429)
        .list_playlists()
        .await
        .expect_err("429 지속 시 오류");
    assert!(matches!(err, SpotifyApiError::RateLimited { .. }));
    assert_eq!(err.exit_code(), 5);
    assert_eq!(AppError::from(err).exit_code(), 5);

    // 어떤 요청에서도 DELETE를 보내지 않는다.
    let reqs = server.received_requests().await.expect("요청");
    assert!(
        reqs.iter()
            .all(|r| r.method != wiremock::http::Method::DELETE)
    );
}

#[tokio::test]
async fn server_5xx_retries_and_eventually_fails_with_exit_1() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/me/playlists"))
        .respond_with(ResponseTemplate::new(503).set_body_string("unavailable"))
        .expect(4)
        .mount(&server)
        .await;

    let err = client(&server)
        .list_playlists()
        .await
        .expect_err("5xx 지속 시 오류");
    assert_eq!(err.exit_code(), 1);
}
