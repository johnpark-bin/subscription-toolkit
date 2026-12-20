//! Spotify OAuth 2.0 PKCE(S256) 인증, 토큰 저장, 자동 갱신.
//!
//! 공개 클라이언트(PKCE) 흐름만 사용하며 `client_secret`은 저장하거나 전송하지 않는다.
//! YouTube [`Account`](crate::account::Account)와 분리된 파일(`tokens/spotify.json`)과
//! 타입을 사용해 두 서비스의 인증 상태가 섞이지 않게 한다.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use oauth2::basic::{BasicClient, BasicErrorResponseType};
use oauth2::reqwest;
use oauth2::{
    AuthType, AuthUrl, AuthorizationCode, ClientId, CsrfToken, PkceCodeChallenge, PkceCodeVerifier,
    RedirectUrl, RefreshToken, Scope, TokenResponse, TokenUrl,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use url::Url;

use crate::auth::oauth::{Callback, open_browser};
use crate::error::AppError;
use crate::paths::Paths;

/// Spotify 기본 인증 엔드포인트.
pub const SPOTIFY_AUTH_URL: &str = "https://accounts.spotify.com/authorize";
/// Spotify 기본 토큰 엔드포인트.
pub const SPOTIFY_TOKEN_URL: &str = "https://accounts.spotify.com/api/token";
/// Spotify 루프백 리다이렉트 경로. `localhost` 대신 `127.0.0.1`과 함께 사용한다.
pub const SPOTIFY_CALLBACK_PATH: &str = "/callback";
/// 인증 엔드포인트를 덮어쓰는 환경 변수 이름.
pub const SPOTIFY_AUTH_URL_ENV: &str = "STK_SPOTIFY_AUTH_URL";
/// 토큰 엔드포인트를 덮어쓰는 환경 변수 이름.
pub const SPOTIFY_TOKEN_URL_ENV: &str = "STK_SPOTIFY_TOKEN_URL";
/// 테스트/개발용 정적 액세스 토큰 환경 변수 이름.
pub const SPOTIFY_ACCESS_TOKEN_ENV: &str = "STK_SPOTIFY_ACCESS_TOKEN";
/// 액세스 토큰 만료 전 선제 갱신 여유(초).
const REFRESH_MARGIN_SECS: i64 = 60;
/// 콜백 루프백 서버에서 허용할 최대 요청 수.
const MAX_CALLBACK_REQUESTS: usize = 10;

/// Spotify 라이브러리 읽기/쓰기에 필요한 기본 OAuth 스코프.
pub const SPOTIFY_SCOPES: &[&str] = &[
    "user-library-read",
    "user-library-modify",
    "playlist-read-private",
    "playlist-read-collaborative",
    "playlist-modify-private",
];

/// Spotify OAuth 클라이언트 설정.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpotifyOAuthConfig {
    /// Spotify 개발자 앱 클라이언트 ID. 코드에 하드코딩하지 않는다.
    pub client_id: String,
    /// 인증 엔드포인트 URL.
    pub auth_uri: String,
    /// 토큰 엔드포인트 URL.
    pub token_uri: String,
}

impl SpotifyOAuthConfig {
    /// 환경 변수 덮어쓰기를 반영해 설정을 만든다.
    pub fn from_env(client_id: impl Into<String>) -> Result<Self, AppError> {
        Self::from_lookup(client_id, |key| std::env::var(key).ok())
    }

    /// 환경 변수 조회 함수를 주입해 설정을 만든다.
    pub fn from_lookup<F>(client_id: impl Into<String>, lookup: F) -> Result<Self, AppError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let client_id = client_id.into().trim().to_string();
        if client_id.is_empty() {
            return Err(AppError::Usage(
                "Spotify client_id가 비어 있습니다. `--client-id <id>`를 지정하세요.".to_string(),
            ));
        }
        let read = |key: &str| lookup(key).filter(|value| !value.trim().is_empty());
        let auth_uri = read(SPOTIFY_AUTH_URL_ENV).unwrap_or_else(|| SPOTIFY_AUTH_URL.to_string());
        let token_uri =
            read(SPOTIFY_TOKEN_URL_ENV).unwrap_or_else(|| SPOTIFY_TOKEN_URL.to_string());
        Ok(Self {
            client_id,
            auth_uri,
            token_uri,
        })
    }
}

/// Spotify 로그인 옵션.
#[derive(Debug, Clone, Default)]
pub struct SpotifyLoginOptions {
    /// 브라우저를 열지 않고 인증 주소만 stderr에 출력한다.
    pub no_browser: bool,
}

/// Spotify 로그인 결과 요약. 토큰 원문은 포함하지 않는다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpotifyLoginOutcome {
    /// 저장된 토큰 파일 경로.
    pub token_path: String,
    /// 토큰 응답에 포함된 스코프(공백 구분).
    pub scope: Option<String>,
    /// 액세스 토큰 만료 시각.
    pub expires_at: Option<DateTime<Utc>>,
}

/// 디스크에 저장하는 Spotify OAuth 토큰 정보.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpotifyStoredToken {
    /// Spotify OAuth 클라이언트 ID.
    pub client_id: String,
    /// 갱신 토큰.
    pub refresh_token: String,
    /// 마지막으로 발급받은 액세스 토큰.
    pub access_token: Option<String>,
    /// 액세스 토큰 만료 시각.
    pub expires_at: Option<DateTime<Utc>>,
    /// 승인된 스코프(공백 구분).
    pub scope: Option<String>,
}

impl SpotifyStoredToken {
    /// 만료 60초 전까지 유효한 액세스 토큰을 돌려준다.
    pub fn fresh_access_token(&self, now: DateTime<Utc>) -> Option<&str> {
        let expires_at = self.expires_at?;
        if expires_at > now + chrono::Duration::seconds(REFRESH_MARGIN_SECS) {
            self.access_token
                .as_deref()
                .filter(|token| !token.is_empty())
        } else {
            None
        }
    }
}

/// `<home>/tokens/spotify.json` 파일 저장소.
#[derive(Debug, Clone)]
pub struct SpotifyTokenStore {
    paths: Paths,
}

impl SpotifyTokenStore {
    /// 경로 묶음으로 저장소를 만든다.
    pub fn new(paths: Paths) -> Self {
        Self { paths }
    }

    /// Spotify 토큰 파일 경로.
    pub fn path(&self) -> PathBuf {
        self.paths.spotify_token()
    }

    /// 토큰을 읽는다. 파일이 없으면 `Ok(None)`.
    ///
    /// 기존 파일 권한이 `0600`이 아니면 즉시 바로잡는다.
    pub fn load(&self) -> Result<Option<SpotifyStoredToken>, AppError> {
        let path = self.path();
        let raw = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(AppError::io(
                    format!("Spotify 토큰 파일을 읽을 수 없습니다: {}", path.display()),
                    err,
                ));
            }
        };
        self.paths.restrict_file(&path)?;
        let token = serde_json::from_str(&raw).map_err(|err| {
            AppError::json(
                format!("Spotify 토큰 파일을 해석할 수 없습니다: {}", path.display()),
                err,
            )
        })?;
        Ok(Some(token))
    }

    /// 토큰을 `0600` 권한으로 원자적으로 저장한다. 상위 디렉터리는 `0700`으로 맞춘다.
    pub fn save(&self, token: &SpotifyStoredToken) -> Result<(), AppError> {
        let path = self.path();
        let raw = serde_json::to_vec_pretty(token)
            .map_err(|err| AppError::json("Spotify 토큰을 직렬화할 수 없습니다", err))?;
        self.paths.write_atomic(&path, &raw)
    }

    /// 토큰 파일을 지운다. 파일이 있었으면 `true`.
    pub fn delete(&self) -> Result<bool, AppError> {
        let path = self.path();
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(AppError::io(
                format!("Spotify 토큰 파일을 삭제할 수 없습니다: {}", path.display()),
                err,
            )),
        }
    }
}

/// Spotify 액세스 토큰 공급자.
#[async_trait]
pub trait SpotifyTokenSource: Send + Sync {
    /// 액세스 토큰을 돌려준다. `force_refresh`가 참이면 만료 여부와 관계없이 갱신한다.
    async fn access_token(&self, force_refresh: bool) -> Result<String, AppError>;
}

/// 환경 변수(`STK_SPOTIFY_ACCESS_TOKEN`)로 주입한 고정 토큰 소스.
pub struct StaticSpotifyTokenSource {
    token: String,
}

impl StaticSpotifyTokenSource {
    /// 고정 토큰으로 소스를 만든다.
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
        }
    }
}

#[async_trait]
impl SpotifyTokenSource for StaticSpotifyTokenSource {
    async fn access_token(&self, _force_refresh: bool) -> Result<String, AppError> {
        Ok(self.token.clone())
    }
}

/// Spotify 인증 상태 요약.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpotifyAuthStatus {
    /// 토큰 파일이 저장되어 있는지 여부.
    pub logged_in: bool,
    /// 갱신 토큰 보유 여부.
    pub has_refresh_token: bool,
    /// 액세스 토큰 만료 시각.
    pub access_token_expires_at: Option<DateTime<Utc>>,
    /// 토큰 파일 경로.
    pub token_path: String,
}

impl SpotifyAuthStatus {
    fn missing(token_path: String) -> Self {
        Self {
            logged_in: false,
            has_refresh_token: false,
            access_token_expires_at: None,
            token_path,
        }
    }

    fn from_token(token_path: String, token: &SpotifyStoredToken) -> Self {
        Self {
            logged_in: true,
            has_refresh_token: !token.refresh_token.is_empty(),
            access_token_expires_at: token.expires_at,
            token_path,
        }
    }

    /// `stk music auth status --json` 출력.
    ///
    /// 토큰 원문, 이메일, `client_id` 같은 민감·불필요 필드는 포함하지 않는다.
    pub fn to_json(&self) -> Value {
        json!({
            "schema_version": 1,
            "logged_in": self.logged_in,
            "has_refresh_token": self.has_refresh_token,
            "access_token_expires_at": self.access_token_expires_at,
            "token_path": self.token_path,
        })
    }
}

/// 토큰 파일을 읽어 Spotify 인증 상태를 반환한다. 네트워크를 쓰지 않는다.
pub fn spotify_status(paths: &Paths) -> Result<SpotifyAuthStatus, AppError> {
    let store = SpotifyTokenStore::new(paths.clone());
    let path = store.path().display().to_string();
    match store.load()? {
        Some(token) => Ok(SpotifyAuthStatus::from_token(path, &token)),
        None => Ok(SpotifyAuthStatus::missing(path)),
    }
}

/// Spotify 토큰 파일을 삭제한다. 파일이 있었으면 `true`.
pub fn spotify_logout(paths: &Paths) -> Result<bool, AppError> {
    SpotifyTokenStore::new(paths.clone()).delete()
}

/// Spotify 액세스 토큰 소스를 결정한다.
pub fn resolve_spotify_token_source(
    paths: &Paths,
) -> Result<Box<dyn SpotifyTokenSource>, AppError> {
    resolve_spotify_token_source_from(paths, |key| std::env::var(key).ok())
}

/// 환경 변수 조회 함수를 주입해 Spotify 토큰 소스를 결정한다.
///
/// `STK_SPOTIFY_ACCESS_TOKEN`이 비어 있지 않으면 디스크를 읽지 않고 정적 소스를 돌려준다.
pub fn resolve_spotify_token_source_from<F>(
    paths: &Paths,
    lookup: F,
) -> Result<Box<dyn SpotifyTokenSource>, AppError>
where
    F: Fn(&str) -> Option<String>,
{
    let read = |key: &str| lookup(key).filter(|value| !value.trim().is_empty());
    if let Some(token) = read(SPOTIFY_ACCESS_TOKEN_ENV) {
        return Ok(Box::new(StaticSpotifyTokenSource::new(token)));
    }

    let store = SpotifyTokenStore::new(paths.clone());
    if store.load()?.is_none() {
        return Err(missing_token_error());
    }
    let token_uri = read(SPOTIFY_TOKEN_URL_ENV).unwrap_or_else(|| SPOTIFY_TOKEN_URL.to_string());
    Ok(Box::new(
        OAuthSpotifyTokenSource::new(store)?.with_token_uri(token_uri),
    ))
}

fn missing_token_error() -> AppError {
    AppError::Auth(
        "Spotify 토큰이 없습니다. `stk music auth login --client-id <id>`를 실행하세요."
            .to_string(),
    )
}

/// Spotify 루프백 콜백 요청 라인의 경로와 쿼리를 분류한다.
///
/// YouTube 경로(`/`)와 달리 `/callback` 경로만 수락한다.
pub fn classify_spotify_callback(target: &str, expected_state: &str) -> Callback {
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
        return Callback::Ignore;
    };
    if url.path() != SPOTIFY_CALLBACK_PATH {
        return Callback::Ignore;
    }
    let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
    if let Some(error) = params.get("error") {
        return Callback::Denied(error.clone());
    }
    match (params.get("code"), params.get("state")) {
        (Some(code), Some(state)) if state == expected_state => Callback::Code(code.clone()),
        (Some(_), _) => Callback::StateMismatch,
        _ => Callback::Ignore,
    }
}

fn build_http() -> Result<reqwest::Client, AppError> {
    reqwest::ClientBuilder::new()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| {
            AppError::Config(format!(
                "Spotify OAuth HTTP 클라이언트를 만들 수 없습니다: {err}"
            ))
        })
}

fn scopes_string(scopes: Option<&Vec<Scope>>) -> Option<String> {
    let scopes = scopes?;
    if scopes.is_empty() {
        None
    } else {
        Some(
            scopes
                .iter()
                .map(|scope| scope.as_str())
                .collect::<Vec<_>>()
                .join(" "),
        )
    }
}

fn expires_at_from(
    now: DateTime<Utc>,
    expires_in: Option<std::time::Duration>,
) -> Option<DateTime<Utc>> {
    expires_in
        .and_then(|duration| chrono::Duration::from_std(duration).ok())
        .map(|duration| now + duration)
}

/// PKCE 인증 URL과 CSRF state, PKCE verifier를 생성한다.
///
/// `redirect_uri`는 `http://127.0.0.1:<포트>/callback` 형식이어야 한다.
pub fn build_spotify_authorize_url(
    config: &SpotifyOAuthConfig,
    redirect_uri: &str,
) -> Result<(Url, CsrfToken, PkceCodeVerifier), AppError> {
    let auth_url = AuthUrl::new(config.auth_uri.clone()).map_err(|err| {
        AppError::Config(format!(
            "Spotify 인증 엔드포인트가 올바르지 않습니다: {err}"
        ))
    })?;
    let redirect_url = RedirectUrl::new(redirect_uri.to_string()).map_err(|err| {
        AppError::Config(format!("Spotify 리다이렉트 URL이 올바르지 않습니다: {err}"))
    })?;
    let client = BasicClient::new(ClientId::new(config.client_id.clone()))
        .set_auth_type(AuthType::RequestBody)
        .set_auth_uri(auth_url)
        .set_redirect_uri(redirect_url);

    let (pkce_challenge, pkce_verifier) = PkceCodeChallenge::new_random_sha256();
    let mut request = client
        .authorize_url(CsrfToken::new_random)
        .set_pkce_challenge(pkce_challenge);
    for scope in SPOTIFY_SCOPES {
        request = request.add_scope(Scope::new((*scope).to_string()));
    }
    let (authorize_url, csrf_state) = request.url();
    Ok((authorize_url, csrf_state, pkce_verifier))
}

/// 인증 코드를 토큰으로 교환해 `tokens/spotify.json`에 저장한다.
///
/// 응답에 `refresh_token`이 없으면 토큰 파일을 쓰지 않고 인증 오류(`exit_code() == 3`)를 반환한다.
pub async fn exchange_and_save_spotify_code(
    config: &SpotifyOAuthConfig,
    store: &SpotifyTokenStore,
    redirect_uri: &str,
    code: String,
    pkce_verifier: PkceCodeVerifier,
    now: DateTime<Utc>,
) -> Result<SpotifyLoginOutcome, AppError> {
    let token_url = TokenUrl::new(config.token_uri.clone()).map_err(|err| {
        AppError::Config(format!(
            "Spotify 토큰 엔드포인트가 올바르지 않습니다: {err}"
        ))
    })?;
    let redirect_url = RedirectUrl::new(redirect_uri.to_string()).map_err(|err| {
        AppError::Config(format!("Spotify 리다이렉트 URL이 올바르지 않습니다: {err}"))
    })?;
    let client = BasicClient::new(ClientId::new(config.client_id.clone()))
        .set_auth_type(AuthType::RequestBody)
        .set_token_uri(token_url)
        .set_redirect_uri(redirect_url);

    let http = build_http()?;
    let response = client
        .exchange_code(AuthorizationCode::new(code))
        .set_pkce_verifier(pkce_verifier)
        .request_async(&http)
        .await
        .map_err(map_spotify_token_error)?;

    let refresh_token = response.refresh_token().ok_or_else(|| {
        AppError::Auth(
            "Spotify 갱신 토큰을 받지 못했습니다. 앱 권한을 확인한 뒤 `stk music auth login --client-id <id>`를 다시 실행하세요."
                .to_string(),
        )
    })?;

    let access_token = response.access_token().secret().clone();
    let expires_at = expires_at_from(now, response.expires_in());
    let scope = scopes_string(response.scopes());

    let stored = SpotifyStoredToken {
        client_id: config.client_id.clone(),
        refresh_token: refresh_token.secret().clone(),
        access_token: Some(access_token),
        expires_at,
        scope: scope.clone(),
    };
    store.save(&stored)?;

    Ok(SpotifyLoginOutcome {
        token_path: store.path().display().to_string(),
        scope,
        expires_at,
    })
}

/// 루프백 PKCE 로그인을 수행하고 토큰을 `tokens/spotify.json`에 저장한다.
pub async fn login_spotify(
    options: &SpotifyLoginOptions,
    config: &SpotifyOAuthConfig,
    store: &SpotifyTokenStore,
) -> Result<SpotifyLoginOutcome, AppError> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|err| AppError::io("Spotify 로컬 콜백 서버를 열 수 없습니다", err))?;
    let port = listener
        .local_addr()
        .map_err(|err| AppError::io("Spotify 로컬 콜백 서버 주소를 확인할 수 없습니다", err))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}{SPOTIFY_CALLBACK_PATH}");

    let (authorize_url, csrf_state, pkce_verifier) =
        build_spotify_authorize_url(config, &redirect_uri)?;

    if options.no_browser || !open_browser(authorize_url.as_str()) {
        eprintln!("브라우저에서 다음 주소를 열어 Spotify 로그인을 완료하세요:\n{authorize_url}\n");
    } else {
        eprintln!(
            "브라우저에서 Spotify 로그인을 완료하세요. 자동으로 열리지 않으면 다음 주소를 사용하세요:\n{authorize_url}\n"
        );
    }

    let code = wait_for_spotify_callback(listener, csrf_state.secret()).await?;
    exchange_and_save_spotify_code(
        config,
        store,
        &redirect_uri,
        code,
        pkce_verifier,
        Utc::now(),
    )
    .await
}

async fn respond<W>(stream: &mut W, status: &str, message: &str)
where
    W: AsyncWriteExt + Unpin,
{
    let body = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>subscription-toolkit</title><p>{message}</p>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.flush().await;
}

/// 루프백 `/callback` 요청에서 인증 코드를 기다린다.
pub async fn wait_for_spotify_callback(
    listener: TcpListener,
    expected_state: &str,
) -> Result<String, AppError> {
    for _ in 0..MAX_CALLBACK_REQUESTS {
        let (stream, _) = listener
            .accept()
            .await
            .map_err(|err| AppError::io("Spotify 콜백 연결을 받을 수 없습니다", err))?;

        let (read_half, mut stream) = stream.into_split();
        let mut reader = BufReader::new(read_half);
        let mut line = String::new();
        let _ = reader.read_line(&mut line).await;
        drop(reader);

        let target = line.split_whitespace().nth(1).unwrap_or("/").to_string();
        match classify_spotify_callback(&target, expected_state) {
            Callback::Code(code) => {
                respond(
                    &mut stream,
                    "200 OK",
                    "Spotify 인증이 완료되었습니다. 터미널 창으로 돌아가세요.",
                )
                .await;
                return Ok(code);
            }
            Callback::Ignore => {
                respond(&mut stream, "404 Not Found", "잘못된 요청입니다.").await;
            }
            Callback::Denied(reason) => {
                respond(&mut stream, "400 Bad Request", "동의가 취소되었습니다.").await;
                return Err(AppError::Auth(format!(
                    "Spotify 인증이 취소되었습니다({reason}). 다시 실행해 주세요."
                )));
            }
            Callback::StateMismatch => {
                respond(
                    &mut stream,
                    "400 Bad Request",
                    "state 값이 일치하지 않습니다.",
                )
                .await;
                return Err(AppError::Auth(
                    "Spotify OAuth state 값이 일치하지 않습니다. 보안을 위해 로그인을 중단합니다."
                        .to_string(),
                ));
            }
        }
    }
    Err(AppError::Auth(
        "Spotify 인증 콜백을 받지 못했습니다. `stk music auth login --client-id <id>`를 다시 실행하세요."
            .to_string(),
    ))
}

/// 토큰 응답 오류를 민감 정보 없이 한국어 인증 오류(`exit_code() == 3`)로 변환한다.
fn map_spotify_token_error<E>(
    error: oauth2::RequestTokenError<E, oauth2::basic::BasicErrorResponse>,
) -> AppError
where
    E: std::error::Error + 'static,
{
    match error {
        oauth2::RequestTokenError::ServerResponse(response)
            if matches!(response.error(), BasicErrorResponseType::InvalidGrant) =>
        {
            AppError::Auth(
                "Spotify 갱신 토큰이 만료되었거나 취소되었습니다(invalid_grant). `stk music auth login --client-id <id>`를 다시 실행하세요."
                    .to_string(),
            )
        }
        oauth2::RequestTokenError::ServerResponse(response) => AppError::Auth(format!(
            "Spotify 토큰 서버가 오류를 반환했습니다({}). `stk music auth login --client-id <id>`를 다시 실행하세요.",
            response.error()
        )),
        oauth2::RequestTokenError::Parse(_, _) => AppError::Auth(
            "Spotify 토큰 응답을 해석할 수 없습니다. `stk music auth login --client-id <id>`를 다시 실행하세요."
                .to_string(),
        ),
        oauth2::RequestTokenError::Request(_) => AppError::Auth(
            "Spotify 토큰 서버 요청에 실패했습니다. 네트워크 상태를 확인하고 다시 시도하세요."
                .to_string(),
        ),
        oauth2::RequestTokenError::Other(_) => AppError::Auth(
            "Spotify 토큰 처리 중 오류가 발생했습니다. `stk music auth login --client-id <id>`를 다시 실행하세요."
                .to_string(),
        ),
    }
}

/// 저장된 갱신 토큰으로 Spotify 액세스 토큰을 발급·갱신하는 소스.
pub struct OAuthSpotifyTokenSource {
    store: SpotifyTokenStore,
    http: reqwest::Client,
    token_uri: String,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    refresh_lock: Mutex<()>,
}

impl OAuthSpotifyTokenSource {
    /// 저장소로 토큰 소스를 만든다. `STK_SPOTIFY_TOKEN_URL`이 있으면 엔드포인트를 덮어쓴다.
    pub fn new(store: SpotifyTokenStore) -> Result<Self, AppError> {
        let token_uri = std::env::var(SPOTIFY_TOKEN_URL_ENV)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| SPOTIFY_TOKEN_URL.to_string());
        Ok(Self {
            store,
            http: build_http()?,
            token_uri,
            clock: Arc::new(Utc::now),
            refresh_lock: Mutex::new(()),
        })
    }

    /// 갱신에 사용할 토큰 엔드포인트를 지정한다(테스트용 목 서버 진입점).
    pub fn with_token_uri(mut self, token_uri: impl Into<String>) -> Self {
        self.token_uri = token_uri.into();
        self
    }

    /// 테스트용 시계 주입.
    pub fn with_clock(mut self, clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }

    async fn refresh(
        &self,
        stored: &SpotifyStoredToken,
        now: DateTime<Utc>,
    ) -> Result<String, AppError> {
        let token_url = TokenUrl::new(self.token_uri.clone()).map_err(|err| {
            AppError::Config(format!(
                "Spotify 토큰 엔드포인트가 올바르지 않습니다: {err}"
            ))
        })?;
        let client = BasicClient::new(ClientId::new(stored.client_id.clone()))
            .set_auth_type(AuthType::RequestBody)
            .set_token_uri(token_url);

        let response = client
            .exchange_refresh_token(&RefreshToken::new(stored.refresh_token.clone()))
            .request_async(&self.http)
            .await
            .map_err(map_spotify_token_error)?;

        let access_token = response.access_token().secret().clone();
        let expires_at = expires_at_from(now, response.expires_in());
        let refresh_token = response
            .refresh_token()
            .map(|token| token.secret().clone())
            .unwrap_or_else(|| stored.refresh_token.clone());
        let scope = scopes_string(response.scopes()).or_else(|| stored.scope.clone());

        let updated = SpotifyStoredToken {
            client_id: stored.client_id.clone(),
            refresh_token,
            access_token: Some(access_token.clone()),
            expires_at,
            scope,
        };
        self.store.save(&updated)?;
        Ok(access_token)
    }
}

#[async_trait]
impl SpotifyTokenSource for OAuthSpotifyTokenSource {
    async fn access_token(&self, force_refresh: bool) -> Result<String, AppError> {
        let _guard = self.refresh_lock.lock().await;
        let stored = self.store.load()?.ok_or_else(missing_token_error)?;
        let now = (self.clock)();
        if !force_refresh && let Some(token) = stored.fresh_access_token(now) {
            return Ok(token.to_string());
        }
        self.refresh(&stored, now).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorize_url_uses_loopback_ip_callback_and_pkce() {
        let config =
            SpotifyOAuthConfig::from_lookup("test-client-id", |_| None).expect("설정 생성 실패");
        let (url, state, _verifier) =
            build_spotify_authorize_url(&config, "http://127.0.0.1:43210/callback")
                .expect("URL 생성 실패");
        assert!(!state.secret().is_empty());
        assert_eq!(
            url.origin().ascii_serialization(),
            "https://accounts.spotify.com"
        );

        let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert_eq!(
            params.get("redirect_uri").map(String::as_str),
            Some("http://127.0.0.1:43210/callback")
        );
        assert_eq!(
            params.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        assert!(params.get("code_challenge").is_some_and(|v| !v.is_empty()));
        assert!(!params.contains_key("client_secret"));

        let scope = params.get("scope").map(String::as_str).unwrap_or("");
        for required in SPOTIFY_SCOPES {
            assert!(scope.split_whitespace().any(|s| s == *required), "{scope}");
        }
    }

    #[test]
    fn config_respects_env_overrides_and_rejects_empty_client_id() {
        let err = SpotifyOAuthConfig::from_lookup("   ", |_| None).expect_err("빈 client_id");
        assert_eq!(err.exit_code(), 2);

        let config = SpotifyOAuthConfig::from_lookup("cid", |key| match key {
            SPOTIFY_AUTH_URL_ENV => Some("http://127.0.0.1:9999/auth".to_string()),
            SPOTIFY_TOKEN_URL_ENV => Some("http://127.0.0.1:9999/token".to_string()),
            _ => None,
        })
        .expect("설정 생성 실패");
        assert_eq!(config.auth_uri, "http://127.0.0.1:9999/auth");
        assert_eq!(config.token_uri, "http://127.0.0.1:9999/token");
    }

    #[test]
    fn status_json_excludes_secret_values() {
        let dir = tempfile::tempdir().expect("임시 디렉터리");
        let paths = Paths::with_root(dir.path());
        let store = SpotifyTokenStore::new(paths.clone());
        store
            .save(&SpotifyStoredToken {
                client_id: "my-cid".to_string(),
                refresh_token: "super-secret-refresh".to_string(),
                access_token: Some("super-secret-access".to_string()),
                expires_at: None,
                scope: Some("user-library-read".to_string()),
            })
            .expect("저장 실패");

        let status = spotify_status(&paths).expect("상태 조회 실패");
        assert!(status.logged_in);
        assert!(status.has_refresh_token);

        let json = status.to_json();
        let text = json.to_string();
        assert_eq!(json["schema_version"], 1);
        assert_eq!(json["logged_in"], true);
        assert_eq!(json["has_refresh_token"], true);
        assert!(!text.contains("super-secret-refresh"));
        assert!(!text.contains("super-secret-access"));
    }
}
