//! YouTube Music 브라우저(CDP) 읽기·검색 테스트.
//!
//! 실제 Chrome 대신 DevTools WebSocket을 흉내 내는 서버를 띄워, 검색·좋아요·플레이리스트
//! 읽기, 페이지네이션 중복 토큰 방지, 인증 오류(종료 코드 3), 429/5xx 재시도를 검증한다.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use chrono::{TimeZone, Utc};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::{accept_async, tungstenite::Message};

use subscription_toolkit::browser::{
    CdpClient, CdpYtMusicClient, YTMUSIC_LIKED_BROWSE_ID, YTMUSIC_PLAYLISTS_BROWSE_ID,
    YTMUSIC_SONGS_SEARCH_PARAMS, YtMusicReadOptions, YtMusicReader, read_ytmusic_library,
    read_ytmusic_liked, search_ytmusic,
};
use subscription_toolkit::browser::{CdpYtMusicWriter, YtMusicWriteOptions};
use subscription_toolkit::music::model::{Service, TrackKind};
use subscription_toolkit::music::push_ytmusic_browser::{BrowserWriteError, YtMusicBrowserWriter};

fn now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0)
        .single()
        .expect("시각 생성")
}

fn fast_options() -> YtMusicReadOptions {
    YtMusicReadOptions {
        delay_ms: 0,
        jitter_ms: 0,
        seed: 42,
        retry_base_ms: 1,
        max_pages: 10,
    }
}

struct FakeCdp {
    url: String,
    expressions: Arc<Mutex<Vec<String>>>,
    navigations: Arc<Mutex<Vec<String>>>,
}

async fn start_fake(script: Vec<Value>) -> FakeCdp {
    start_fake_with_redirect(script, None).await
}

async fn start_fake_with_redirect(script: Vec<Value>, redirect_url: Option<String>) -> FakeCdp {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("바인드 실패");
    let address = listener.local_addr().expect("주소");
    let expressions = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::clone(&expressions);
    let mut queue: VecDeque<Value> = script.into();
    let navigated: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let navigated_writer = Arc::clone(&navigated);
    let navigations: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let navigations_writer = Arc::clone(&navigations);

    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut ws) = accept_async(stream).await else {
            return;
        };
        while let Some(Ok(message)) = ws.next().await {
            let text = match message {
                Message::Text(text) => text.to_string(),
                Message::Binary(bytes) => String::from_utf8_lossy(&bytes).to_string(),
                Message::Close(_) => break,
                _ => continue,
            };
            let Ok(request) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let Some(id) = request["id"].as_u64() else {
                continue;
            };
            if request["method"] == "Page.navigate" {
                if let Some(url) = request["params"]["url"].as_str() {
                    let effective = redirect_url.clone().unwrap_or_else(|| url.to_string());
                    *navigated_writer.lock().expect("잠금") = Some(effective);
                    navigations_writer
                        .lock()
                        .expect("잠금")
                        .push(url.to_string());
                }
                let reply = json!({"id": id, "result": {"frameId": "F1"}});
                let _ = ws.send(Message::Text(reply.to_string())).await;
                continue;
            }
            if request["method"] != "Runtime.evaluate" {
                let reply = json!({"id": id, "result": {}});
                let _ = ws.send(Message::Text(reply.to_string())).await;
                continue;
            }
            let expression = request["params"]["expression"]
                .as_str()
                .unwrap_or_default()
                .to_string();

            let value = if expression.contains("typeof window.ytcfg.get === 'function'") {
                json!(true)
            } else if expression.contains("location.href")
                && expression.contains("document.readyState")
            {
                json!({
                    "href": navigated.lock().expect("잠금").clone().unwrap_or_default(),
                    "ready": "complete"
                })
            } else if expression == "location.href" {
                json!(navigated.lock().expect("잠금").clone().unwrap_or_default())
            } else {
                recorder.lock().expect("잠금").push(expression);
                queue
                    .pop_front()
                    .unwrap_or_else(|| json!({"ok": true, "status": 200, "body": "{}"}))
            };
            let reply = json!({
                "id": id,
                "result": {"result": {"type": "object", "value": value}}
            });
            if ws.send(Message::Text(reply.to_string())).await.is_err() {
                break;
            }
        }
    });

    FakeCdp {
        url: format!("ws://{address}"),
        expressions,
        navigations,
    }
}

fn page_ok(body: Value) -> Value {
    json!({
        "ok": true,
        "status": 200,
        "body": body.to_string(),
        "error": "",
        "truncated": false
    })
}

fn track_renderer(
    video_id: &str,
    title: &str,
    artist: &str,
    album: Option<&str>,
    duration: &str,
    video_type: &str,
) -> Value {
    let mut meta_runs = vec![json!({
        "text": artist,
        "navigationEndpoint": { "browseEndpoint": { "browseId": "UC_ARTIST" } }
    })];
    if let Some(album_name) = album {
        meta_runs.push(json!({ "text": " • " }));
        meta_runs.push(json!({
            "text": album_name,
            "navigationEndpoint": { "browseEndpoint": { "browseId": "MPREb_ALBUM" } }
        }));
    }
    meta_runs.push(json!({ "text": " • " }));
    meta_runs.push(json!({ "text": duration }));

    json!({
        "musicResponsiveListItemRenderer": {
            "playlistItemData": { "videoId": video_id },
            "navigationEndpoint": {
                "watchEndpoint": {
                    "videoId": video_id,
                    "watchEndpointMusicSupportedConfigs": {
                        "watchEndpointMusicConfig": { "musicVideoType": video_type }
                    }
                }
            },
            "flexColumns": [
                {
                    "musicResponsiveListItemFlexColumnRenderer": {
                        "text": { "runs": [{ "text": title }] }
                    }
                },
                {
                    "musicResponsiveListItemFlexColumnRenderer": {
                        "text": { "runs": meta_runs }
                    }
                }
            ]
        }
    })
}

#[tokio::test]
async fn search_ytmusic_distinguishes_song_and_video() {
    let body = json!({
        "contents": {
            "musicShelfRenderer": {
                "contents": [
                    track_renderer("SONG_1", "Starlight", "Band A", Some("First LP"), "3:20", "MUSIC_VIDEO_TYPE_ATV"),
                    track_renderer("VIDEO_1", "Starlight (Official Video)", "Band A", None, "3:45", "MUSIC_VIDEO_TYPE_OMV")
                ]
            }
        }
    });
    let fake = start_fake(vec![page_ok(body)]).await;
    let mut cdp = CdpClient::connect(&fake.url).await.expect("CDP 연결 실패");

    let tracks = search_ytmusic(&mut cdp, "Band A Starlight", &fast_options())
        .await
        .expect("검색 실패");

    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[0].key.to_string(), "ytmusic:SONG_1");
    assert_eq!(tracks[0].artists, vec!["Band A"]);
    assert_eq!(tracks[0].album.as_deref(), Some("First LP"));
    assert_eq!(tracks[0].duration_ms, Some(200_000));
    assert_eq!(tracks[0].kind, TrackKind::Song);

    assert_eq!(tracks[1].key.to_string(), "ytmusic:VIDEO_1");
    assert_eq!(tracks[1].album, None);
    assert_eq!(tracks[1].duration_ms, Some(225_000));
    assert_eq!(tracks[1].kind, TrackKind::Video);

    let navigations = fake.navigations.lock().expect("잠금").clone();
    assert_eq!(navigations, vec!["https://music.youtube.com/".to_string()]);
    let expressions = fake.expressions.lock().expect("잠금").clone();
    assert_eq!(expressions.len(), 1);
    assert!(expressions[0].contains("/youtubei/v1/search"));
    assert!(expressions[0].contains("SAPISIDHASH"));
    assert!(expressions[0].contains(YTMUSIC_SONGS_SEARCH_PARAMS));
    assert!(expressions[0].contains("Band A Starlight"));
}

#[tokio::test]
async fn search_ytmusic_reads_top_result_card_shelf() {
    let body = json!({
        "contents": {
            "musicCardShelfRenderer": {
                "title": {
                    "runs": [{
                        "text": "봄날",
                        "navigationEndpoint": {
                            "watchEndpoint": {
                                "videoId": "ZO1xdXOXarc",
                                "watchEndpointMusicSupportedConfigs": {
                                    "watchEndpointMusicConfig": {
                                        "musicVideoType": "MUSIC_VIDEO_TYPE_ATV"
                                    }
                                }
                            }
                        }
                    }]
                },
                "subtitle": {
                    "runs": [
                        { "text": "노래" },
                        { "text": " • " },
                        { "text": "BTS (방탄소년단)" },
                        { "text": " • " },
                        { "text": "4:35" }
                    ]
                },
                "onTap": { "watchEndpoint": { "videoId": "ZO1xdXOXarc" } }
            }
        }
    });
    let fake = start_fake(vec![page_ok(body)]).await;
    let mut cdp = CdpClient::connect(&fake.url).await.expect("CDP 연결 실패");

    let tracks = search_ytmusic(&mut cdp, "BTS Spring Day", &fast_options())
        .await
        .expect("검색 실패");

    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].key.to_string(), "ytmusic:ZO1xdXOXarc");
    assert_eq!(tracks[0].title, "봄날");
    assert_eq!(tracks[0].artists, vec!["BTS (방탄소년단)"]);
    assert_eq!(tracks[0].duration_ms, Some(275_000));
    assert_eq!(tracks[0].kind, TrackKind::Song);
}

#[test]
fn album_card_extraction_selection_and_browse_fallback_work() {
    use subscription_toolkit::browser::music::{
        parse_album_cards, parse_album_tracks_response, select_matching_album_cards,
    };

    let search_json = json!({
        "__stk_dual_search": {
            "unfiltered": {
                "contents": {
                    "musicCardShelfRenderer": {
                        "title": { "runs": [{ "text": "Praise You" }] },
                        "subtitle": { "runs": [{ "text": "EP • Fatboy Slim • 2023년" }] },
                        "onTap": { "browseEndpoint": { "browseId": "MPREb_PRAISE" } }
                    }
                }
            },
            "songs": {
                "contents": {
                    "musicShelfRenderer": {
                        "contents": [
                            {
                                "musicResponsiveListItemRenderer": {
                                    "navigationEndpoint": { "browseEndpoint": { "browseId": "MPREb_PRAISE" } },
                                    "flexColumns": [
                                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Praise You" }] } } },
                                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "EP • Fatboy Slim • 2023년" }] } } }
                                    ]
                                }
                            },
                            {
                                "musicResponsiveListItemRenderer": {
                                    "navigationEndpoint": { "browseEndpoint": { "browseId": "MPREb_KARAOKE" } },
                                    "flexColumns": [
                                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Praise You (Karaoke Version)" }] } } },
                                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "싱글 • Ameritz Karaoke • 2020년" }] } } }
                                    ]
                                }
                            }
                        ]
                    }
                }
            }
        }
    });

    let cards = parse_album_cards(&search_json);
    assert_eq!(cards.len(), 2, "중복 앨범 browseId는 하나로 합쳐져야 한다");

    let source = subscription_toolkit::music::Track {
        key: subscription_toolkit::music::TrackKey::spotify("spPraise").expect("키"),
        title: "Praise You - Radio Edit".into(),
        artists: vec!["Fatboy Slim".into()],
        album: Some("Praise You EP".into()),
        duration_ms: Some(228_000),
        isrc: None,
        kind: TrackKind::Song,
        added_at: None,
        play_count: None,
    };
    let selected = select_matching_album_cards(&source, &cards, 2);
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].browse_id, "MPREb_PRAISE");

    let browse_json = json!({
        "header": {
            "musicResponsiveHeaderRenderer": {
                "straplineTextOne": { "runs": [{ "text": "Fatboy Slim" }] }
            }
        },
        "contents": {
            "musicShelfRenderer": {
                "contents": [
                    {
                        "musicResponsiveListItemRenderer": {
                            "playlistItemData": { "videoId": "CbL3BymHF68" },
                            "flexColumns": [
                                { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Praise You (Radio Edit)" }] } } }
                            ],
                            "fixedColumns": [
                                { "musicResponsiveListItemFixedColumnRenderer": { "text": { "runs": [{ "text": "3:48" }] } } }
                            ]
                        }
                    }
                ]
            }
        }
    });
    let tracks = parse_album_tracks_response(&browse_json, "Praise You", &[]);
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].key.id(), "CbL3BymHF68");
    assert_eq!(tracks[0].artists, vec!["Fatboy Slim"]);
    assert_eq!(tracks[0].album.as_deref(), Some("Praise You"));
    assert_eq!(tracks[0].duration_ms, Some(228_000));
    assert_eq!(tracks[0].kind, TrackKind::Song);
}

#[test]
fn greyed_out_unplayable_tracks_are_skipped_in_album_and_search_parsing() {
    use subscription_toolkit::browser::music::{
        parse_album_tracks_response, parse_search_response,
    };

    let album_json = json!({
        "contents": {
            "musicShelfRenderer": {
                "contents": [
                    {
                        "musicResponsiveListItemRenderer": {
                            "playlistItemData": { "videoId": "OK_TRACK" },
                            "flexColumns": [
                                { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Playable Song" }] } } }
                            ],
                            "fixedColumns": [
                                { "musicResponsiveListItemFixedColumnRenderer": { "text": { "runs": [{ "text": "3:30" }] } } }
                            ]
                        }
                    },
                    {
                        "musicResponsiveListItemRenderer": {
                            "playlistItemData": { "videoId": "GREY_TRACK" },
                            "musicItemRendererDisplayPolicy": "MUSIC_ITEM_RENDERER_DISPLAY_POLICY_GREY_OUT",
                            "flexColumns": [
                                { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Unavailable Song" }] } } }
                            ],
                            "fixedColumns": [
                                { "musicResponsiveListItemFixedColumnRenderer": { "text": { "runs": [{ "text": "4:12" }] } } }
                            ]
                        }
                    }
                ]
            }
        }
    });

    let album_tracks = parse_album_tracks_response(&album_json, "Album X", &["Artist X".into()]);
    assert_eq!(album_tracks.len(), 1);
    assert_eq!(album_tracks[0].key.id(), "OK_TRACK");

    let search_tracks = parse_search_response(&album_json);
    assert_eq!(search_tracks.len(), 1);
    assert_eq!(search_tracks[0].key.id(), "OK_TRACK");
}

#[tokio::test]
async fn read_ytmusic_liked_merges_pages_and_stops_on_repeated_token() {
    let page1 = json!({
        "contents": {
            "musicShelfRenderer": {
                "contents": [
                    track_renderer("LIKE_1", "Song One", "Artist A", Some("Album 1"), "2:30", "MUSIC_VIDEO_TYPE_ATV")
                ],
                "continuations": [{ "nextContinuationData": { "continuation": "TOK_2" } }]
            }
        }
    });
    let page2 = json!({
        "continuationContents": {
            "musicPlaylistShelfContinuation": {
                "contents": [
                    track_renderer("LIKE_1", "Song One", "Artist A", Some("Album 1"), "2:30", "MUSIC_VIDEO_TYPE_ATV"),
                    track_renderer("LIKE_2", "Song Two", "Artist B", Some("Album 2"), "4:00", "MUSIC_VIDEO_TYPE_ATV")
                ],
                "continuations": [{ "nextContinuationData": { "continuation": "TOK_2" } }]
            }
        }
    });

    let fake = start_fake(vec![page_ok(page1), page_ok(page2)]).await;
    let mut cdp = CdpClient::connect(&fake.url).await.expect("CDP 연결 실패");

    let tracks = read_ytmusic_liked(&mut cdp, &fast_options())
        .await
        .expect("좋아요 곡 읽기 실패");

    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[0].key.to_string(), "ytmusic:LIKE_1");
    assert_eq!(tracks[1].key.to_string(), "ytmusic:LIKE_2");

    let expressions = fake.expressions.lock().expect("잠금").clone();
    assert_eq!(
        expressions.len(),
        2,
        "반복 토큰이 나오면 즉시 중단해야 한다"
    );
    assert!(expressions[0].contains(YTMUSIC_LIKED_BROWSE_ID));
    assert!(expressions[1].contains("TOK_2"));
}

#[tokio::test]
async fn read_ytmusic_library_builds_snapshot_and_handles_skipped_playlist() {
    let liked = json!({
        "contents": {
            "musicShelfRenderer": {
                "contents": [
                    track_renderer("L1", "Liked Track", "Artist L", Some("Album L"), "3:00", "MUSIC_VIDEO_TYPE_ATV"),
                    track_renderer("EP1", "Podcast Ep", "Host", None, "45:00", "MUSIC_VIDEO_TYPE_PODCAST_EPISODE")
                ]
            }
        }
    });
    let playlist_list = json!({
        "contents": {
            "gridRenderer": {
                "items": [
                    {
                        "musicTwoRowItemRenderer": {
                            "title": { "runs": [{ "text": "Liked Music" }] },
                            "navigationEndpoint": { "browseEndpoint": { "browseId": "VLLM" } }
                        }
                    },
                    {
                        "musicTwoRowItemRenderer": {
                            "title": { "runs": [{ "text": "Focus" }] },
                            "navigationEndpoint": { "browseEndpoint": { "browseId": "VLPL_FOCUS" } }
                        }
                    },
                    {
                        "musicTwoRowItemRenderer": {
                            "title": { "runs": [{ "text": "Gone" }] },
                            "navigationEndpoint": { "browseEndpoint": { "browseId": "VLPL_GONE" } }
                        }
                    }
                ]
            }
        }
    });
    let focus_tracks = json!({
        "contents": {
            "musicPlaylistShelfRenderer": {
                "contents": [
                    track_renderer("P1", "Focus Song", "Artist F", Some("Focus Album"), "2:55", "MUSIC_VIDEO_TYPE_ATV")
                ]
            }
        }
    });

    let fake = start_fake(vec![
        page_ok(liked),
        page_ok(playlist_list),
        page_ok(focus_tracks),
        json!({"ok": false, "status": 404, "body": "playlist not found", "error": ""}),
    ])
    .await;
    let mut cdp = CdpClient::connect(&fake.url).await.expect("CDP 연결 실패");

    let snapshot = read_ytmusic_library(&mut cdp, &fast_options(), now())
        .await
        .expect("라이브러리 읽기 실패");

    assert_eq!(snapshot.service, Service::YtMusic);
    assert_eq!(snapshot.fetched_at, now());
    assert_eq!(snapshot.likes.len(), 1);
    assert_eq!(snapshot.likes[0].key.to_string(), "ytmusic:L1");
    assert_eq!(snapshot.unsupported_count, 1);
    assert_eq!(snapshot.playlists.len(), 1);
    assert_eq!(snapshot.playlists[0].id, "PL_FOCUS");
    assert_eq!(snapshot.playlists[0].title, "Focus");
    assert_eq!(snapshot.playlists[0].items.len(), 1);
    assert_eq!(snapshot.playlists[0].items[0].key.to_string(), "ytmusic:P1");
    assert_eq!(snapshot.skipped_playlists.len(), 1);
    assert_eq!(snapshot.skipped_playlists[0].id, "PL_GONE");

    let expressions = fake.expressions.lock().expect("잠금").clone();
    assert_eq!(expressions.len(), 4);
    assert!(expressions[1].contains(YTMUSIC_PLAYLISTS_BROWSE_ID));
    assert!(expressions[2].contains("VLPL_FOCUS"));
    assert!(expressions[3].contains("VLPL_GONE"));
}

#[tokio::test]
async fn unauthenticated_401_and_redirect_return_exit_code_3() {
    let fake_401 = start_fake(vec![json!({
        "ok": false,
        "status": 401,
        "body": "UNAUTHENTICATED",
        "error": ""
    })])
    .await;
    let mut cdp = CdpClient::connect(&fake_401.url)
        .await
        .expect("CDP 연결 실패");
    let err = search_ytmusic(&mut cdp, "query", &fast_options())
        .await
        .expect_err("401은 인증 오류여야 한다");
    assert_eq!(err.exit_code(), 3);

    let fake_embedded = start_fake(vec![page_ok(json!({
        "error": { "code": 401, "status": "UNAUTHENTICATED", "message": "Request is missing required authentication credential." }
    }))])
    .await;
    let mut cdp = CdpClient::connect(&fake_embedded.url)
        .await
        .expect("CDP 연결 실패");
    let err = read_ytmusic_liked(&mut cdp, &fast_options())
        .await
        .expect_err("본문 내 UNAUTHENTICATED는 인증 오류여야 한다");
    assert_eq!(err.exit_code(), 3);

    let fake_redirect = start_fake_with_redirect(
        vec![],
        Some("https://accounts.google.com/ServiceLogin".to_string()),
    )
    .await;
    let mut cdp = CdpClient::connect(&fake_redirect.url)
        .await
        .expect("CDP 연결 실패");
    let err = search_ytmusic(&mut cdp, "query", &fast_options())
        .await
        .expect_err("로그인 리다이렉트는 인증 오류여야 한다");
    assert_eq!(err.exit_code(), 3);
}

#[tokio::test]
async fn retries_on_429_and_5xx_then_succeeds() {
    let body = json!({
        "contents": {
            "musicShelfRenderer": {
                "contents": [
                    track_renderer("RETRY_OK", "Recovered", "Artist R", Some("Album R"), "3:10", "MUSIC_VIDEO_TYPE_ATV")
                ]
            }
        }
    });
    let fake = start_fake(vec![
        json!({"ok": false, "status": 429, "body": "rate limit", "error": ""}),
        json!({"ok": false, "status": 503, "body": "service unavailable", "error": ""}),
        page_ok(body),
    ])
    .await;
    let cdp = CdpClient::connect(&fake.url).await.expect("CDP 연결 실패");
    let mut reader = CdpYtMusicClient::new(cdp, fast_options());

    let tracks = reader.search("Recovered").await.expect("재시도 후 성공");
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].key.to_string(), "ytmusic:RETRY_OK");
    assert_eq!(fake.expressions.lock().expect("잠금").len(), 3);
}

#[tokio::test]
async fn retry_exhaustion_returns_exit_code_5() {
    let fake = start_fake(vec![
        json!({"ok": false, "status": 429, "body": "rate limit", "error": ""}),
        json!({"ok": false, "status": 429, "body": "rate limit", "error": ""}),
        json!({"ok": false, "status": 429, "body": "rate limit", "error": ""}),
        json!({"ok": false, "status": 429, "body": "rate limit", "error": ""}),
    ])
    .await;
    let mut cdp = CdpClient::connect(&fake.url).await.expect("CDP 연결 실패");

    let err = search_ytmusic(&mut cdp, "limited", &fast_options())
        .await
        .expect_err("재시도 소진은 부분 실패여야 한다");
    assert_eq!(err.exit_code(), 5);
    assert_eq!(fake.expressions.lock().expect("잠금").len(), 4);
}

fn fast_write_options() -> YtMusicWriteOptions {
    YtMusicWriteOptions {
        delay_ms: 0,
        jitter_ms: 0,
        seed: 1,
        retry_base_ms: 1,
    }
}

async fn writer_for(fake: &FakeCdp) -> CdpYtMusicWriter {
    let cdp = CdpClient::connect(&fake.url).await.expect("CDP 연결");
    CdpYtMusicWriter::new(cdp, fast_write_options())
}

#[tokio::test]
async fn browser_writer_likes_creates_playlist_and_adds_item_with_authuser_header() {
    let fake = start_fake(vec![
        page_ok(json!({})),
        page_ok(json!({"playlistId": "PL_NEW_1"})),
        page_ok(json!({})),
    ])
    .await;
    let mut writer = writer_for(&fake).await;

    writer.like("vid1").await.expect("좋아요");
    let created = writer
        .create_playlist("Mix", "")
        .await
        .expect("플레이리스트");
    assert_eq!(created, "PL_NEW_1");
    writer
        .add_playlist_item(&created, "vid1")
        .await
        .expect("항목 추가");
    writer.close().await;

    let expressions = fake.expressions.lock().expect("잠금").clone();
    assert_eq!(expressions.len(), 3);
    assert!(expressions[0].contains("/youtubei/v1/like/like"));
    assert!(expressions[0].contains("vid1"));
    assert!(expressions[1].contains("/youtubei/v1/playlist/create"));
    assert!(expressions[1].contains("Mix"));
    assert!(expressions[2].contains("/youtubei/v1/browse/edit_playlist"));
    assert!(expressions[2].contains("PL_NEW_1"));
    assert!(expressions[2].contains("ACTION_ADD_VIDEO"));
    for expression in &expressions {
        assert!(
            expression.contains("x-goog-authuser") && expression.contains("SESSION_INDEX"),
            "여러 계정 프로필에서도 현재 세션 계정으로 요청해야 한다"
        );
    }
}

#[tokio::test]
async fn browser_writer_retries_rate_limit_then_succeeds() {
    let fake = start_fake(vec![
        json!({"ok": false, "status": 429, "body": "rate limit"}),
        page_ok(json!({})),
    ])
    .await;
    let mut writer = writer_for(&fake).await;
    writer.like("vid1").await.expect("재시도 후 성공");
    writer.close().await;
    assert_eq!(fake.expressions.lock().expect("잠금").len(), 2);
}

#[tokio::test]
async fn browser_writer_classifies_auth_and_playlist_full_errors() {
    let fake = start_fake(vec![
        json!({"ok": false, "status": 401, "body": "로그인이 필요"}),
        page_ok(json!({})),
    ])
    .await;
    let mut writer = writer_for(&fake).await;
    let error = writer.like("vid1").await.expect_err("인증 오류");
    assert!(matches!(error, BrowserWriteError::Auth(_)));

    // 항목 추가: 최대 크기 오류는 PlaylistFull로 분류한다.
    let fake2 = start_fake(vec![json!({
        "ok": false,
        "status": 400,
        "body": "{\"error\":{\"status\":\"FAILED_PRECONDITION\",\"message\":\"Maximum playlist size exceeded\"}}"
    })])
    .await;
    let mut writer2 = writer_for(&fake2).await;
    let error = writer2
        .add_playlist_item("PL1", "vid1")
        .await
        .expect_err("상한 오류");
    assert!(matches!(error, BrowserWriteError::PlaylistFull(_)));
    writer.close().await;
    writer2.close().await;
}
