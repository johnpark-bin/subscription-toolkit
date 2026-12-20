//! Spotify Web API 오류 매핑.

use thiserror::Error;

use crate::error::AppError;

/// 오류 본문 표시 최대 길이(로그/메시지에 전체 응답을 남기지 않는다).
const MAX_BODY_SNIPPET: usize = 300;

/// Spotify Web API 호출 오류.
#[derive(Debug, Error)]
pub enum SpotifyApiError {
    /// 인증/토큰 만료/갱신 실패(HTTP 401 등). 종료 코드 3.
    #[error("Spotify 인증 오류({status}): {message}")]
    Auth {
        /// HTTP 상태 코드(토큰 발급 실패 등에서는 0 가능).
        status: u16,
        /// 요약 메시지.
        message: String,
    },
    /// 권한 부족 또는 접근 제한(HTTP 403).
    #[error("Spotify 접근 거부(HTTP 403): {message}")]
    Forbidden {
        /// 요약 메시지.
        message: String,
    },
    /// 대상 없음(HTTP 404 — 삭제된 곡 또는 개발 모드 비공개 에디토리얼 플레이리스트).
    #[error("Spotify 리소스를 찾을 수 없습니다(HTTP 404): {message}")]
    NotFound {
        /// 요약 메시지.
        message: String,
    },
    /// 속도 제한 초과(HTTP 429)가 재시도 후에도 지속됨. 종료 코드 5.
    #[error("Spotify 요청 제한(HTTP 429, Retry-After={retry_after_secs:?}): {message}")]
    RateLimited {
        /// 서버가 제시한 대기 시간(초).
        retry_after_secs: Option<u64>,
        /// 요약 메시지.
        message: String,
    },
    /// 그 밖의 HTTP 오류(4xx/5xx). 종료 코드 1.
    #[error("Spotify API 오류(HTTP {status}): {message}")]
    Http {
        /// HTTP 상태 코드.
        status: u16,
        /// 요약 메시지.
        message: String,
    },
    /// 전송 계층 오류. 종료 코드 1.
    #[error("Spotify 네트워크 오류: {0}")]
    Transport(String),
    /// 응답 JSON 파싱 오류. 종료 코드 1.
    #[error("Spotify 응답 해석 오류: {0}")]
    Decode(String),
}

impl SpotifyApiError {
    /// 인증 오류인지 여부.
    pub fn is_auth(&self) -> bool {
        matches!(self, Self::Auth { .. })
    }

    /// 리소스 없음(404)인지 여부.
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound { .. })
    }

    /// 접근 거부(403)인지 여부.
    pub fn is_forbidden(&self) -> bool {
        matches!(self, Self::Forbidden { .. })
    }

    /// 속도 제한(429)인지 여부.
    pub fn is_rate_limited(&self) -> bool {
        matches!(self, Self::RateLimited { .. })
    }

    /// 프로세스 종료 코드 매핑.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Auth { .. } => 3,
            Self::RateLimited { .. } => 5,
            Self::Forbidden { .. }
            | Self::NotFound { .. }
            | Self::Http { .. }
            | Self::Transport(_)
            | Self::Decode(_) => 1,
        }
    }
}

impl From<SpotifyApiError> for AppError {
    fn from(err: SpotifyApiError) -> Self {
        match err {
            SpotifyApiError::Auth { .. } => AppError::Auth(err.to_string()),
            SpotifyApiError::RateLimited { .. } => AppError::Partial(err.to_string()),
            other => AppError::Config(other.to_string()),
        }
    }
}

/// 오류 본문을 안전하게 잘라 표시한다.
pub fn truncate_body(body: &str) -> String {
    let trimmed = body.trim();
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed)
        && let Some(msg) = value
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(serde_json::Value::as_str)
    {
        return clip(msg);
    }
    clip(trimmed)
}

fn clip(text: &str) -> String {
    let mut chars = text.chars();
    let snippet: String = chars.by_ref().take(MAX_BODY_SNIPPET).collect();
    if chars.next().is_some() {
        format!("{snippet}...")
    } else {
        snippet
    }
}
