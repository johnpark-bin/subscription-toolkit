//! Spotify OAuth PKCE 인증, 콜백 분류, 토큰 저장소 및 자동 갱신 테스트.
//!
//! 실제 Spotify 대신 wiremock 서버를 토큰 엔드포인트로 사용한다.

use std::sync::Arc;

use chrono::{DateTime, TimeZone, Utc};
use oauth2::PkceCodeChallenge;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use subscription_toolkit::auth::oauth::Callback;
use subscription_toolkit::auth::spotify::{
    OAuthSpotifyTokenSource, SPOTIFY_ACCESS_TOKEN_ENV, SpotifyOAuthConfig, SpotifyStoredToken,
    SpotifyTokenSource, SpotifyTokenStore, classify_spotify_callback,
    exchange_and_save_spotify_code, resolve_spotify_token_source_from, spotify_logout,
    spotify_status, wait_for_spotify_callback,
};
use subscription_toolkit::paths::Paths;

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0)
        .single()
        .expect("시각 생성")
}

fn sample_token(expires_at: Option<DateTime<Utc>>) -> SpotifyStoredToken {
    SpotifyStoredToken {
        client_id: "spotify-client-id".to_string(),
        refresh_token: "old-refresh-secret".to_string(),
        access_token: Some("old-access-secret".to_string()),
        expires_at,
        scope: Some("user-library-read playlist-read-private".to_string()),
    }
}

#[test]
fn callback_classification_validates_path_state_and_error() {
    assert_eq!(
        classify_spotify_callback("/callback?code=abc123&state=st1", "st1"),
        Callback::Code("abc123".to_string())
    );
    assert_eq!(
        classify_spotify_callback("/?code=abc123&state=st1", "st1"),
        Callback::Ignore,
        "루트 경로(/)는 Spotify 콜백에서 무시해야 한다"
    );
    assert_eq!(
        classify_spotify_callback("/favicon.ico", "st1"),
        Callback::Ignore
    );
    assert_eq!(
        classify_spotify_callback("/callback?error=access_denied&state=st1", "st1"),
        Callback::Denied("access_denied".to_string())
    );
    assert_eq!(
        classify_spotify_callback("/callback?code=abc123&state=wrong", "st1"),
        Callback::StateMismatch
    );
    assert_eq!(
        classify_spotify_callback("/callback?code=abc123", "st1"),
        Callback::StateMismatch
    );
}

#[tokio::test]
async fn wait_for_callback_ignores_wrong_path_and_accepts_callback() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("바인드 실패");
    let address = listener.local_addr().expect("주소 조회 실패");
    let server =
        tokio::spawn(async move { wait_for_spotify_callback(listener, "expected-state").await });

    let mut wrong = tokio::net::TcpStream::connect(address)
        .await
        .expect("연결 실패");
    wrong
        .write_all(b"GET /?code=wrong-path&state=expected-state HTTP/1.1\r\n\r\n")
        .await
        .expect("전송 실패");
    drop(wrong);

    let mut valid = tokio::net::TcpStream::connect(address)
        .await
        .expect("연결 실패");
    valid
        .write_all(b"GET /callback?code=good-code&state=expected-state HTTP/1.1\r\n\r\n")
        .await
        .expect("전송 실패");

    let code = server.await.expect("작업 패닉").expect("콜백 수신 실패");
    assert_eq!(code, "good-code");
}

#[tokio::test]
async fn wait_for_callback_rejects_state_mismatch() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("바인드 실패");
    let address = listener.local_addr().expect("주소 조회 실패");
    let server =
        tokio::spawn(async move { wait_for_spotify_callback(listener, "expected-state").await });

    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("연결 실패");
    stream
        .write_all(b"GET /callback?code=abc&state=forged HTTP/1.1\r\n\r\n")
        .await
        .expect("전송 실패");

    let err = server
        .await
        .expect("작업 패닉")
        .expect_err("state 불일치는 실패해야 한다");
    assert_eq!(err.exit_code(), 3);
    assert!(err.to_string().contains("state"), "{err}");
}

#[test]
fn token_store_roundtrip_permissions_and_logout_idempotency() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let store = SpotifyTokenStore::new(paths.clone());
    let token = sample_token(Some(fixed_now() + chrono::Duration::hours(1)));

    assert_eq!(store.path(), dir.path().join("tokens").join("spotify.json"));
    assert!(store.load().expect("빈 로드").is_none());
    assert!(!spotify_status(&paths).expect("상태 조회").logged_in);

    store.save(&token).expect("토큰 저장 실패");
    assert_eq!(store.load().expect("토큰 로드 실패"), Some(token.clone()));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = std::fs::metadata(paths.tokens_dir())
            .expect("디렉터리 메타데이터")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "토큰 디렉터리는 0700이어야 한다");

        let file_mode = std::fs::metadata(store.path())
            .expect("파일 메타데이터")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600, "토큰 파일은 0600이어야 한다");

        std::fs::set_permissions(store.path(), std::fs::Permissions::from_mode(0o644))
            .expect("권한 변경 실패");
        let loaded = store.load().expect("재로드 실패");
        assert_eq!(loaded, Some(token));
        let fixed_mode = std::fs::metadata(store.path())
            .expect("파일 메타데이터")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            fixed_mode, 0o600,
            "느슨한 권한은 로드 시 0600으로 복구해야 한다"
        );
    }

    assert!(spotify_logout(&paths).expect("첫 로그아웃"));
    assert!(!spotify_logout(&paths).expect("두 번째 로그아웃(멱등)"));
    assert!(store.load().expect("삭제 후 로드").is_none());
}

#[test]
fn missing_token_returns_auth_error_with_login_guidance() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let err = resolve_spotify_token_source_from(&paths, |_| None)
        .err()
        .expect("토큰 없음은 오류여야 한다");
    assert_eq!(err.exit_code(), 3);
    assert!(
        err.to_string().contains("stk music auth login --client-id"),
        "{err}"
    );
}

#[tokio::test]
async fn env_override_returns_static_token_without_touching_disk() {
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let root = dir.path().join("nonexistent-stk-home");
    let paths = Paths::with_root(&root);

    let source = resolve_spotify_token_source_from(&paths, |key| {
        (key == SPOTIFY_ACCESS_TOKEN_ENV).then(|| "env-spotify-token".to_string())
    })
    .expect("환경 변수 토큰 소스 생성 실패");

    let token = source.access_token(false).await.expect("토큰 조회 실패");
    assert_eq!(token, "env-spotify-token");
    assert_eq!(
        source.access_token(true).await.expect("강제 조회도 동일"),
        "env-spotify-token"
    );
    assert!(!root.exists(), "환경 변수 사용 시 디스크에 접근하지 않는다");
}

#[tokio::test]
async fn cached_token_avoids_refresh_when_margin_remains() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let store = SpotifyTokenStore::new(paths);
    // 정확히 61초 남아 있으면 선제 갱신하지 않는다.
    store
        .save(&sample_token(Some(
            fixed_now() + chrono::Duration::seconds(61),
        )))
        .expect("저장 실패");

    let now = fixed_now();
    let source = OAuthSpotifyTokenSource::new(store)
        .expect("소스 생성 실패")
        .with_clock(Arc::new(move || now))
        .with_token_uri(format!("{}/api/token", server.uri()));

    let token = source.access_token(false).await.expect("토큰 조회 실패");
    assert_eq!(token, "old-access-secret");
    assert!(
        server
            .received_requests()
            .await
            .expect("요청 기록")
            .is_empty(),
        "유효 기간이 60초 초과로 남으면 HTTP 요청이 0건이어야 한다"
    );
}

#[tokio::test]
async fn refresh_within_60s_sends_public_client_form_and_preserves_refresh_token() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "new-access-token",
            "token_type": "Bearer",
            "expires_in": 3600
        })))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let store = SpotifyTokenStore::new(paths);
    // 정확히 60초 남으면 선제 갱신해야 한다.
    store
        .save(&sample_token(Some(
            fixed_now() + chrono::Duration::seconds(60),
        )))
        .expect("저장 실패");

    let now = fixed_now();
    let source = OAuthSpotifyTokenSource::new(store.clone())
        .expect("소스 생성 실패")
        .with_clock(Arc::new(move || now))
        .with_token_uri(format!("{}/api/token", server.uri()));

    let token = source.access_token(false).await.expect("갱신 실패");
    assert_eq!(token, "new-access-token");

    let requests = server.received_requests().await.expect("요청 기록");
    assert_eq!(requests.len(), 1);
    let body = String::from_utf8_lossy(&requests[0].body);
    assert!(body.contains("grant_type=refresh_token"), "{body}");
    assert!(body.contains("client_id=spotify-client-id"), "{body}");
    assert!(body.contains("refresh_token=old-refresh-secret"), "{body}");
    assert!(
        !body.contains("client_secret"),
        "PKCE 공개 클라이언트는 client_secret을 보내면 안 된다: {body}"
    );
    assert!(
        !requests[0].headers.contains_key("authorization"),
        "공개 클라이언트는 Basic Authorization 헤더를 보내면 안 된다"
    );

    let saved = store
        .load()
        .expect("재로드 실패")
        .expect("저장된 토큰이 있어야 한다");
    assert_eq!(saved.access_token.as_deref(), Some("new-access-token"));
    assert_eq!(saved.refresh_token, "old-refresh-secret");
    assert_eq!(
        saved.expires_at,
        Some(now + chrono::Duration::seconds(3600))
    );
}

#[tokio::test]
async fn refresh_updates_refresh_token_when_server_rotates_it() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "rotated-access",
            "refresh_token": "rotated-refresh",
            "token_type": "Bearer",
            "expires_in": 1800,
            "scope": "user-library-read"
        })))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let store = SpotifyTokenStore::new(paths);
    store
        .save(&sample_token(Some(
            fixed_now() - chrono::Duration::seconds(10),
        )))
        .expect("저장 실패");

    let now = fixed_now();
    let source = OAuthSpotifyTokenSource::new(store.clone())
        .expect("소스 생성 실패")
        .with_clock(Arc::new(move || now))
        .with_token_uri(format!("{}/api/token", server.uri()));

    let token = source.access_token(false).await.expect("갱신 실패");
    assert_eq!(token, "rotated-access");

    let saved = store.load().expect("재로드").expect("토큰 존재");
    assert_eq!(saved.refresh_token, "rotated-refresh");
    assert_eq!(saved.access_token.as_deref(), Some("rotated-access"));
    assert_eq!(
        saved.expires_at,
        Some(now + chrono::Duration::seconds(1800))
    );
    assert_eq!(saved.scope.as_deref(), Some("user-library-read"));
}

#[tokio::test]
async fn force_refresh_refreshes_even_when_cached_token_is_fresh() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "forced-access",
            "token_type": "Bearer",
            "expires_in": 3600
        })))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let store = SpotifyTokenStore::new(paths);
    store
        .save(&sample_token(Some(
            fixed_now() + chrono::Duration::hours(1),
        )))
        .expect("저장 실패");

    let now = fixed_now();
    let source = OAuthSpotifyTokenSource::new(store)
        .expect("소스 생성 실패")
        .with_clock(Arc::new(move || now))
        .with_token_uri(format!("{}/api/token", server.uri()));

    let token = source.access_token(true).await.expect("강제 갱신 실패");
    assert_eq!(token, "forced-access");
    assert_eq!(
        server.received_requests().await.expect("요청 기록").len(),
        1
    );
}

#[tokio::test]
async fn refresh_http_400_and_401_return_auth_error_without_leaking_secrets() {
    for (status, body) in [
        (
            400,
            json!({
                "error": "invalid_grant",
                "error_description": "old-refresh-secret expired"
            }),
        ),
        (
            401,
            json!({
                "error": "invalid_client",
                "error_description": "old-access-secret rejected"
            }),
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/token"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().expect("임시 디렉터리");
        let paths = Paths::with_root(dir.path());
        let store = SpotifyTokenStore::new(paths);
        store
            .save(&sample_token(Some(
                fixed_now() - chrono::Duration::minutes(5),
            )))
            .expect("저장 실패");

        let source = OAuthSpotifyTokenSource::new(store)
            .expect("소스 생성 실패")
            .with_clock(Arc::new(fixed_now))
            .with_token_uri(format!("{}/api/token", server.uri()));

        let err = source
            .access_token(false)
            .await
            .expect_err("갱신 실패는 오류여야 한다");
        assert_eq!(
            err.exit_code(),
            3,
            "HTTP {status} 오류는 종료 코드 3: {err}"
        );
        let message = err.to_string();
        assert!(!message.contains("old-refresh-secret"), "{message}");
        assert!(!message.contains("old-access-secret"), "{message}");
    }
}

#[tokio::test]
async fn exchange_without_refresh_token_fails_without_saving_file() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "only-access",
            "token_type": "Bearer",
            "expires_in": 3600
        })))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let store = SpotifyTokenStore::new(paths);
    let config = SpotifyOAuthConfig {
        client_id: "spotify-client-id".to_string(),
        auth_uri: format!("{}/authorize", server.uri()),
        token_uri: format!("{}/api/token", server.uri()),
    };
    let (_challenge, verifier) = PkceCodeChallenge::new_random_sha256();

    let err = exchange_and_save_spotify_code(
        &config,
        &store,
        "http://127.0.0.1:43210/callback",
        "auth-code".to_string(),
        verifier,
        fixed_now(),
    )
    .await
    .expect_err("refresh_token 누락은 실패해야 한다");

    assert_eq!(err.exit_code(), 3);
    assert!(err.to_string().contains("갱신 토큰"), "{err}");
    assert!(!store.path().exists(), "토큰 파일이 생성되면 안 된다");
}

#[tokio::test]
async fn exchange_with_refresh_token_saves_pkce_public_client_token() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "initial-access",
            "refresh_token": "initial-refresh",
            "token_type": "Bearer",
            "expires_in": 3600,
            "scope": "user-library-read playlist-modify-private"
        })))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().expect("임시 디렉터리");
    let paths = Paths::with_root(dir.path());
    let store = SpotifyTokenStore::new(paths);
    let config = SpotifyOAuthConfig {
        client_id: "spotify-client-id".to_string(),
        auth_uri: format!("{}/authorize", server.uri()),
        token_uri: format!("{}/api/token", server.uri()),
    };
    let (_challenge, verifier) = PkceCodeChallenge::new_random_sha256();

    let outcome = exchange_and_save_spotify_code(
        &config,
        &store,
        "http://127.0.0.1:43210/callback",
        "auth-code".to_string(),
        verifier,
        fixed_now(),
    )
    .await
    .expect("토큰 교환 실패");

    assert_eq!(outcome.token_path, store.path().display().to_string());
    assert_eq!(
        outcome.scope.as_deref(),
        Some("user-library-read playlist-modify-private")
    );
    assert_eq!(
        outcome.expires_at,
        Some(fixed_now() + chrono::Duration::seconds(3600))
    );

    let requests = server.received_requests().await.expect("요청 기록");
    assert_eq!(requests.len(), 1);
    let body = String::from_utf8_lossy(&requests[0].body);
    assert!(body.contains("grant_type=authorization_code"), "{body}");
    assert!(body.contains("client_id=spotify-client-id"), "{body}");
    assert!(body.contains("code_verifier="), "{body}");
    assert!(!body.contains("client_secret"), "{body}");

    let saved = store.load().expect("로드").expect("저장됨");
    assert_eq!(saved.refresh_token, "initial-refresh");
    assert_eq!(saved.access_token.as_deref(), Some("initial-access"));
}
