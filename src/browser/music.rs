//! YouTube Music(`music.youtube.com`) 브라우저 읽기·검색 백엔드.
//!
//! 사용자가 로그인한 Chrome 세션에서 `window.ytcfg`와 `SAPISIDHASH`로
//! YouTube Music 내부 엔드포인트(`/youtubei/v1/search`, `/youtubei/v1/browse`)를 호출한다.
//! 지문 위장이나 자동화 탐지 우회는 넣지 않으며, 페이싱과 재시도만 다룬다.

use std::collections::HashSet;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::browser::cdp::{CdpClient, CdpError, PageResponse};
use crate::browser::jitter::Jitter;
use crate::browser::page;
use crate::error::AppError;
use crate::music::model::{
    LibrarySnapshot, Playlist, Service, SkippedPlaylist, Track, TrackKey, TrackKind,
    merge_search_tracks,
};
use crate::music::normalize::normalize_track;
use crate::music::score::text_similarity;

/// YouTube Music 웹 오리진.
pub const YOUTUBE_MUSIC_URL: &str = "https://music.youtube.com/";
/// YouTube Music 요청의 `origin`/`x-origin` 값(후행 슬래시 없음).
const YOUTUBE_MUSIC_ORIGIN: &str = "https://music.youtube.com";
/// YouTube Music 좋아요 곡 목록 browse ID.
pub const YTMUSIC_LIKED_BROWSE_ID: &str = "FEmusic_liked_videos";
/// YouTube Music 플레이리스트 목록 browse ID.
pub const YTMUSIC_PLAYLISTS_BROWSE_ID: &str = "FEmusic_liked_playlists";
/// YouTube Music 검색에서 곡(Songs) 필터를 적용하는 `params` 값.
///
/// T0 외부 문서 조사 기준값이며, 실제 로그인 세션(T11)에서 응답과 함께 재확인한다.
pub const YTMUSIC_SONGS_SEARCH_PARAMS: &str = "EgWKAQIIAWoMEBAQBBADEBUQCRAK";

/// 최대 재시도 횟수(429 / 5xx).
const MAX_RETRIES: u32 = 3;
/// 페이지 스크립트에서 반환할 최대 응답 본문 길이(문자 수).
///
/// 검색은 필터 없는 응답과 노래 필터 응답을 함께 묶어 반환하므로 여유 있게 둔다.
const MAX_BODY_CHARS: usize = 4_000_000;
/// 오류 메시지에 포함할 응답 본문 최대 길이(문자 수).
const ERROR_CLIP_CHARS: usize = 300;

/// YouTube Music 브라우저 읽기·검색 옵션.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YtMusicReadOptions {
    /// 페이지네이션·목록 요청 사이 최소 대기 시간(밀리초).
    pub delay_ms: u64,
    /// 최소 대기에 더할 무작위 폭 상한(밀리초).
    pub jitter_ms: u64,
    /// 결정적 지터용 난수 시드.
    pub seed: u64,
    /// 429·5xx 재시도 기본 대기 시간(밀리초, 2배씩 증가).
    pub retry_base_ms: u64,
    /// 페이지네이션 최대 페이지 수.
    pub max_pages: usize,
}

impl Default for YtMusicReadOptions {
    fn default() -> Self {
        Self {
            delay_ms: 1_500,
            jitter_ms: 500,
            seed: 0,
            retry_base_ms: 2_000,
            max_pages: 50,
        }
    }
}

/// YouTube Music 검색 응답에서 추출한 앨범 카드(`MPREb...`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumCard {
    /// 앨범 browse ID(`MPREb...`).
    pub browse_id: String,
    /// 앨범 제목.
    pub title: String,
    /// 부제목(종류·아티스트·발매연도 등).
    pub subtitle: String,
}

/// YouTube Music 브라우저 읽기·검색 인터페이스.
///
/// `pull`·`match` 단계를 가짜 WebSocket 서버 없이 테스트할 수 있도록 CDP 호출을 추상화한다.
#[async_trait]
pub trait YtMusicReader: Send {
    /// 검색어로 YouTube Music 곡 후보를 조회한다.
    async fn search(&mut self, query: &str) -> Result<Vec<Track>, AppError>;
    /// 직전 검색 응답의 앨범 카드(`MPREb...`) 중 원본과 맞는 앨범의 수록곡을 조회한다.
    async fn search_albums(
        &mut self,
        _source: &Track,
        _query: &str,
    ) -> Result<Vec<Track>, AppError> {
        Ok(Vec::new())
    }
    /// 좋아요 곡과 플레이리스트 스냅샷을 읽는다.
    async fn read_library(&mut self, now: DateTime<Utc>) -> Result<LibrarySnapshot, AppError>;
}

/// [`CdpClient`]를 감싸 [`YtMusicReader`]를 구현하는 클라이언트.
pub struct CdpYtMusicClient {
    cdp: CdpClient,
    options: YtMusicReadOptions,
    last_search_albums: Option<(String, Vec<AlbumCard>)>,
}

impl CdpYtMusicClient {
    /// 새 YouTube Music CDP 클라이언트를 만든다.
    pub fn new(cdp: CdpClient, options: YtMusicReadOptions) -> Self {
        Self {
            cdp,
            options,
            last_search_albums: None,
        }
    }

    /// 내부 [`CdpClient`]를 꺼낸다.
    pub fn into_inner(self) -> CdpClient {
        self.cdp
    }
}

#[async_trait]
impl YtMusicReader for CdpYtMusicClient {
    async fn search(&mut self, query: &str) -> Result<Vec<Track>, AppError> {
        let (tracks, cards) =
            search_ytmusic_with_albums(&mut self.cdp, query, &self.options).await?;
        self.last_search_albums = Some((query.to_string(), cards));
        Ok(tracks)
    }

    async fn search_albums(&mut self, source: &Track, query: &str) -> Result<Vec<Track>, AppError> {
        let cards = match &self.last_search_albums {
            Some((cached_query, cards)) if cached_query == query => cards.clone(),
            _ => {
                let (_, cards) =
                    search_ytmusic_with_albums(&mut self.cdp, query, &self.options).await?;
                cards
            }
        };
        let selected = select_matching_album_cards(source, &cards, 2);
        let mut tracks = Vec::new();
        for card in selected {
            let album_tracks = browse_ytmusic_album(&mut self.cdp, &card, &self.options).await?;
            tracks = merge_search_tracks(tracks, album_tracks);
        }
        Ok(tracks)
    }

    async fn read_library(&mut self, now: DateTime<Utc>) -> Result<LibrarySnapshot, AppError> {
        read_ytmusic_library(&mut self.cdp, &self.options, now).await
    }
}

fn js_literal(text: &str) -> String {
    Value::String(text.to_string()).to_string()
}

fn cdp_error(error: CdpError) -> AppError {
    AppError::Config(format!("{error} — {}", error.hint()))
}

fn clip(text: &str) -> String {
    if text.chars().count() <= ERROR_CLIP_CHARS {
        return text.to_string();
    }
    let mut out: String = text.chars().take(ERROR_CLIP_CHARS).collect();
    out.push('…');
    out
}

fn ytmusic_request_js(
    endpoint: &str,
    body_expr: &str,
    discover_songs_filter: Option<(&str, &str)>,
) -> String {
    let mut js = String::new();
    js.push_str(
        r#"(async () => {
  const cfg = window.ytcfg;
  if (!cfg || typeof cfg.get !== 'function') {
    return { ok: false, status: 0, body: '', error: 'music.youtube.com 페이지가 아닙니다', truncated: false };
  }
  const key = cfg.get('INNERTUBE_API_KEY');
  const rawContext = cfg.get('INNERTUBE_CONTEXT');
  const context = rawContext ? JSON.parse(JSON.stringify(rawContext)) : rawContext;
  if (!key || !context) {
    return { ok: false, status: 0, body: '', error: 'INNERTUBE 설정을 읽을 수 없습니다', truncated: false };
  }
  // UI 요청과 같은 화면·시간대 정보를 context에 채운다. 이 값이 없으면 검색 결과 순위가 달라진다.
  if (context.client) {
    const c = context.client;
    if (c.screenWidthPoints === undefined) c.screenWidthPoints = window.innerWidth || 1200;
    if (c.screenHeightPoints === undefined) c.screenHeightPoints = window.innerHeight || 900;
    if (c.screenPixelDensity === undefined) c.screenPixelDensity = window.devicePixelRatio || 1;
    if (c.screenDensityFloat === undefined) c.screenDensityFloat = window.devicePixelRatio || 1;
    if (c.utcOffsetMinutes === undefined) c.utcOffsetMinutes = -new Date().getTimezoneOffset();
    if (c.applicationState === undefined) c.applicationState = 'ACTIVE';
    if (c.musicAppInfo === undefined) c.musicAppInfo = {
      pwaInstallabilityStatus: 'PWA_INSTALLABILITY_STATUS_CAN_BE_INSTALLED',
      webDisplayMode: 'WEB_DISPLAY_MODE_BROWSER',
      storeDigitalGoodsApiSupportStatus: {
        playStoreDigitalGoodsApiSupportStatus: 'DIGITAL_GOODS_API_SUPPORT_STATUS_UNSUPPORTED'
      }
    };
  }
  const origin = "#,
    );
    js.push_str(&js_literal(YOUTUBE_MUSIC_ORIGIN));
    js.push_str(
        r#";
  const client = context.client || {};
  const clientName = cfg.get('INNERTUBE_CONTEXT_CLIENT_NAME') || client.clientName || 67;
  const sapisidMatch = document.cookie.match(/(?:^|; )SAPISID=([^;]+)/);
  const sapisid = sapisidMatch ? sapisidMatch[1] : '';
  const sha1 = async (text) => Array.from(
    new Uint8Array(await crypto.subtle.digest('SHA-1', new TextEncoder().encode(text)))
  ).map((byte) => byte.toString(16).padStart(2, '0')).join('');
  const headers = {
    'content-type': 'application/json',
    'x-origin': origin,
    'x-youtube-client-name': String(clientName),
    'x-youtube-client-version': String(client.clientVersion || ''),
  };
  const sessionIndex = cfg.get('SESSION_INDEX');
  if (sessionIndex !== undefined && sessionIndex !== null) {
    headers['x-goog-authuser'] = String(sessionIndex);
  }
  if (sapisid) {
    const ts = Math.floor(Date.now() / 1000);
    headers.authorization = 'SAPISIDHASH ' + ts + '_' + await sha1(ts + ' ' + sapisid + ' ' + origin);
  }
  const url = origin + "#,
    );
    js.push_str(&js_literal(endpoint));
    js.push_str(
        r#" + '?key=' + encodeURIComponent(key) + '&prettyPrint=false';
  let unfilteredBody = '';
"#,
    );
    if let Some((query, fallback)) = discover_songs_filter {
        js.push_str(&format!(
            r#"  let songsParams = {};
  try {{
    const preResponse = await fetch(url, {{
      method: 'POST',
      credentials: 'include',
      headers: headers,
      body: JSON.stringify({{ context: context, query: {} }}),
    }});
    unfilteredBody = await preResponse.text();
    const preJson = JSON.parse(unfilteredBody);
    const chipText = (x) => x && Array.isArray(x.runs)
      ? x.runs.map((r) => r.text || '').join('')
      : (x && x.simpleText ? x.simpleText : '');
    const findSongsParams = (node) => {{
      if (!node || typeof node !== 'object') return null;
      if (Array.isArray(node)) {{
        for (const item of node) {{
          const found = findSongsParams(item);
          if (found) return found;
        }}
        return null;
      }}
      const chip = node.chipCloudChipRenderer;
      if (chip) {{
        const label = chipText(chip.text).trim().toLowerCase();
        const candidate = chip.navigationEndpoint
          && chip.navigationEndpoint.searchEndpoint
          && chip.navigationEndpoint.searchEndpoint.params;
        if ((label === '노래' || label === 'songs') && candidate) return candidate;
      }}
      for (const value of Object.values(node)) {{
        const found = findSongsParams(value);
        if (found) return found;
      }}
      return null;
    }};
    const found = findSongsParams(preJson);
    if (found) songsParams = found;
  }} catch (error) {{}}
"#,
            js_literal(fallback),
            js_literal(query)
        ));
    }
    js.push_str(
        r#"  try {
    const body = Object.assign({ context: context }, "#,
    );
    js.push_str(body_expr);
    js.push_str(
        r#");
    const response = await fetch(url, {
      method: 'POST',
      credentials: 'include',
      headers: headers,
      body: JSON.stringify(body),
    });
    const text = await response.text();
    let returnedBody = text;
    if (unfilteredBody) {
      try {
        returnedBody = JSON.stringify({
          __stk_dual_search: {
            unfiltered: JSON.parse(unfilteredBody),
            songs: JSON.parse(text),
          },
        });
      } catch (error) {}
    }
    return {
      ok: response.ok,
      status: response.status,
      body: returnedBody.slice(0, "#,
    );
    js.push_str(&MAX_BODY_CHARS.to_string());
    js.push_str(
        r#"),
      error: '',
      truncated: returnedBody.length > "#,
    );
    js.push_str(&MAX_BODY_CHARS.to_string());
    js.push_str(
        r#",
    };
  } catch (error) {
    return { ok: false, status: 0, body: '', error: String(error), truncated: false };
  }
})()"#,
    );
    js
}

/// YouTube Music 곡 검색(`/youtubei/v1/search`) 스크립트를 만든다.
///
/// 첫 요청으로 현재 UI의 필터 칩에서 `노래`(Songs) 파라미터를 얻은 뒤 그 파라미터로
/// 다시 검색한다. `params`는 칩을 찾지 못했을 때의 대체값이다.
pub fn ytmusic_search_js(query: &str, params: Option<&str>) -> String {
    let fallback = params
        .filter(|p| !p.is_empty())
        .unwrap_or(YTMUSIC_SONGS_SEARCH_PARAMS);
    let body_expr = format!(
        "{{ query: {}, params: songsParams, inlineSettingStatus: 'INLINE_SETTING_STATUS_ON' }}",
        js_literal(query)
    );
    ytmusic_request_js("/youtubei/v1/search", &body_expr, Some((query, fallback)))
}

/// YouTube Music 목록 조회(`/youtubei/v1/browse`) 스크립트를 만든다.
pub fn ytmusic_browse_js(browse_id: &str, continuation: Option<&str>) -> String {
    let body_expr = match continuation.filter(|token| !token.is_empty()) {
        Some(token) => format!(
            "{{ browseId: {}, continuation: {} }}",
            js_literal(browse_id),
            js_literal(token)
        ),
        None => format!("{{ browseId: {} }}", js_literal(browse_id)),
    };
    ytmusic_request_js("/youtubei/v1/browse", &body_expr, None)
}

/// `PageResponse`가 인증/로그아웃 오류를 나타내면 종료 코드 3 오류를 돌려준다.
pub fn ensure_auth_error(resp: &PageResponse) -> Result<(), AppError> {
    let body_unauth =
        !resp.ok && (resp.body.contains("UNAUTHENTICATED") || resp.body.contains("LOGIN_REQUIRED"));
    let error_unauth = resp.error.contains("UNAUTHENTICATED")
        || resp.error.contains("LOGIN_REQUIRED")
        || resp.error.contains("로그인이 필요");

    if resp.is_auth_problem() || body_unauth || error_unauth {
        let detail = if resp.status > 0 {
            format!("HTTP {}", resp.status)
        } else {
            "UNAUTHENTICATED".to_string()
        };
        return Err(AppError::Auth(format!(
            "YouTube Music 브라우저 세션이 로그인되어 있지 않거나 만료되었습니다({detail}). Chrome에서 music.youtube.com에 로그인한 뒤 다시 실행하세요."
        )));
    }
    Ok(())
}

/// `"3:45"`, `"1:02:30"`, `"0:59"` 형식의 재생 길이 문자열을 밀리초로 바꾼다.
pub fn parse_duration_ms(text: &str) -> Option<u64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return None;
    }
    let mut values = Vec::with_capacity(parts.len());
    for part in parts {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        values.push(part.parse::<u64>().ok()?);
    }

    let total_secs = match values.as_slice() {
        [minutes, seconds] if *seconds < 60 => minutes.checked_mul(60)?.checked_add(*seconds)?,
        [hours, minutes, seconds] if *minutes < 60 && *seconds < 60 => hours
            .checked_mul(3_600)?
            .checked_add(minutes.checked_mul(60)?)?
            .checked_add(*seconds)?,
        _ => return None,
    };
    total_secs.checked_mul(1_000)
}

/// YouTube Music 검색 응답 JSON에서 곡 목록을 추출한다.
///
/// `videoId` 기준으로 중복을 제거하고 응답 순서를 유지한다.
pub fn parse_search_response(json: &Value) -> Vec<Track> {
    // 검색 스크립트는 필터 없는 응답과 노래 필터 응답을 함께 돌려준다. 두 응답을
    // videoId 기준으로 병합해 한쪽에만 있는 공식 곡도 놓치지 않는다.
    if let Some(dual) = json.get("__stk_dual_search") {
        let mut tracks = Vec::new();
        for part_name in ["unfiltered", "songs"] {
            if let Some(part) = dual.get(part_name) {
                let mut part_tracks = Vec::new();
                let mut seen = HashSet::new();
                collect_tracks(part, &mut part_tracks, &mut seen);
                tracks = merge_search_tracks(tracks, part_tracks);
            }
        }
        return tracks;
    }
    let mut tracks = Vec::new();
    let mut seen = HashSet::new();
    collect_tracks(json, &mut tracks, &mut seen);
    tracks
}

/// YouTube Music 좋아요/플레이리스트 트랙 목록 응답 JSON에서 곡과 다음 페이지 토큰을 추출한다.
pub fn parse_track_list_response(json: &Value) -> (Vec<Track>, Option<String>) {
    let mut tracks = Vec::new();
    let mut seen = HashSet::new();
    collect_tracks(json, &mut tracks, &mut seen);
    let continuation = find_continuation(json);
    (tracks, continuation)
}

/// YouTube Music 플레이리스트 목록 응답 JSON에서 `(playlist_id, title)` 목록과 다음 토큰을 추출한다.
///
/// `VL` 접두사는 제거하고, 좋아요 목록(`LM`)과 시스템 카드(`FEmusic_*`, `FE*`, `SE`)는 제외한다.
pub fn parse_playlist_list_response(json: &Value) -> (Vec<(String, String)>, Option<String>) {
    let mut playlists = Vec::new();
    let mut seen = HashSet::new();
    collect_playlists(json, &mut playlists, &mut seen);
    let continuation = find_continuation(json);
    (playlists, continuation)
}

fn find_continuation(node: &Value) -> Option<String> {
    match node {
        Value::Object(map) => {
            if let Some(token) = map
                .get("continuationEndpoint")
                .and_then(|v| v.get("continuationCommand"))
                .and_then(|v| v.get("token"))
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
            {
                return Some(token.to_string());
            }
            if let Some(token) = map
                .get("continuationCommand")
                .and_then(|v| v.get("token"))
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
            {
                return Some(token.to_string());
            }
            if let Some(token) = map
                .get("nextContinuationData")
                .and_then(|v| v.get("continuation"))
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
            {
                return Some(token.to_string());
            }
            for value in map.values() {
                if let Some(token) = find_continuation(value) {
                    return Some(token);
                }
            }
            None
        }
        Value::Array(items) => items.iter().find_map(find_continuation),
        _ => None,
    }
}

fn collect_tracks(node: &Value, out: &mut Vec<Track>, seen: &mut HashSet<String>) {
    match node {
        Value::Object(map) => {
            if let Some(renderer) = map.get("musicCardShelfRenderer")
                && let Some(track) = parse_card_shelf_track(renderer)
                && seen.insert(track.key.id().to_string())
            {
                out.push(track);
            }
            if let Some(renderer) = map.get("musicResponsiveListItemRenderer") {
                if let Some(track) = parse_track_renderer(renderer)
                    && seen.insert(track.key.id().to_string())
                {
                    out.push(track);
                }
                return;
            }
            for value in map.values() {
                collect_tracks(value, out, seen);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_tracks(item, out, seen);
            }
        }
        _ => {}
    }
}

fn parse_card_shelf_track(renderer: &Value) -> Option<Track> {
    let title_runs = renderer
        .get("title")
        .and_then(|t| t.get("runs"))
        .and_then(Value::as_array)?;
    let subtitle_runs = renderer
        .get("subtitle")
        .and_then(|s| s.get("runs"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut synthetic = json!({
        "flexColumns": [
            {
                "musicResponsiveListItemFlexColumnRenderer": {
                    "text": { "runs": title_runs }
                }
            },
            {
                "musicResponsiveListItemFlexColumnRenderer": {
                    "text": { "runs": subtitle_runs }
                }
            }
        ]
    });
    for key in ["onTap", "navigationEndpoint", "overlay"] {
        if let Some(value) = renderer.get(key) {
            synthetic[key] = value.clone();
        }
    }
    parse_track_renderer(&synthetic)
}

/// 재생 불가(지역 제한·라이선스 만료)로 회색 처리된 항목인지 확인한다.
fn is_greyed_out_track(renderer: &Value) -> bool {
    renderer
        .get("musicItemRendererDisplayPolicy")
        .and_then(Value::as_str)
        == Some("MUSIC_ITEM_RENDERER_DISPLAY_POLICY_GREY_OUT")
}

fn parse_track_renderer(renderer: &Value) -> Option<Track> {
    if is_greyed_out_track(renderer) {
        return None;
    }
    let flex_columns = renderer.get("flexColumns").and_then(Value::as_array)?;
    let title_runs = flex_column_runs(flex_columns.first()?)?;

    let video_id = extract_video_id(renderer, title_runs)?;
    let key = TrackKey::ytmusic(video_id).ok()?;

    let title = join_runs_text(title_runs).trim().to_string();
    if title.is_empty() {
        return None;
    }

    let mut artists: Vec<String> = Vec::new();
    let mut album: Option<String> = None;
    let mut duration_ms: Option<u64> = None;
    let mut type_hint: Option<TrackKind> = None;

    if let Some(meta_runs) = flex_columns.get(1).and_then(flex_column_runs) {
        let mut unknown_groups: Vec<Vec<String>> = Vec::new();
        for group in split_bullet_runs(meta_runs) {
            let group_text = join_runs_text(&group).trim().to_string();
            if group_text.is_empty() {
                continue;
            }

            if let Some(kind) = classify_type_label(&group_text) {
                if type_hint.is_none() {
                    type_hint = Some(kind);
                }
                continue;
            }
            if is_ignored_label(&group_text) || is_stats_token(&group_text) {
                continue;
            }

            let mut classified = false;
            let mut has_artist_browse = false;
            let mut unclassified_runs: Vec<String> = Vec::new();
            for run in &group {
                let text = run
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim();
                if text.is_empty() || is_artist_separator(text) {
                    continue;
                }
                if let Some(browse_id) = run_browse_id(run) {
                    if browse_id.starts_with("UC") {
                        push_unique(&mut artists, text);
                        has_artist_browse = true;
                        classified = true;
                    } else if browse_id.starts_with("MPREb") {
                        if album.is_none() {
                            album = Some(text.to_string());
                        }
                        classified = true;
                    } else if browse_id.starts_with("FEmusic_") {
                        classified = true;
                    } else {
                        unclassified_runs.push(text.to_string());
                    }
                } else {
                    unclassified_runs.push(text.to_string());
                }
            }
            if classified {
                if has_artist_browse {
                    for name in unclassified_runs {
                        push_unique(&mut artists, &name);
                    }
                }
                continue;
            }

            if let Some(ms) = parse_duration_ms(&group_text) {
                duration_ms = Some(ms);
                continue;
            }

            let parts = split_artist_texts(&group);
            if !parts.is_empty() {
                unknown_groups.push(parts);
            }
        }

        // browseId가 없는 항목은 위치 기반으로 아티스트·앨범을 채운다.
        for parts in unknown_groups {
            if artists.is_empty() {
                for name in parts {
                    push_unique(&mut artists, &name);
                }
            } else if album.is_none() {
                let joined = parts.join(" ");
                if !joined.is_empty() {
                    album = Some(joined);
                }
            }
        }
    }

    // 플레이리스트·좋아요 목록은 앨범이 flexColumns[2], 재생 길이가 fixedColumns[0]에 올 수 있다.
    if album.is_none()
        && let Some(col2_runs) = flex_columns.get(2).and_then(flex_column_runs)
    {
        let text = join_runs_text(col2_runs).trim().to_string();
        if !text.is_empty() && !is_stats_token(&text) && parse_duration_ms(&text).is_none() {
            let is_system = col2_runs
                .iter()
                .filter_map(run_browse_id)
                .any(|id| id.starts_with("FEmusic_"));
            if !is_system {
                album = Some(text);
            }
        }
    }

    if duration_ms.is_none()
        && let Some(fixed_runs) = renderer
            .get("fixedColumns")
            .and_then(Value::as_array)
            .and_then(|cols| cols.first())
            .and_then(|col| col.get("musicResponsiveListItemFixedColumnRenderer"))
            .and_then(|inner| inner.get("text"))
            .and_then(|text| text.get("runs"))
            .and_then(Value::as_array)
    {
        let text = join_runs_text(fixed_runs);
        duration_ms = parse_duration_ms(&text);
    }

    let play_count = flex_columns
        .iter()
        .skip(1)
        .filter_map(flex_column_runs)
        .map(|runs| join_runs_text(runs))
        .find_map(|text| parse_play_count(&text));

    let video_type = extract_music_video_type(renderer, title_runs);
    let kind = match video_type.as_deref() {
        Some("MUSIC_VIDEO_TYPE_ATV") => TrackKind::Song,
        Some("MUSIC_VIDEO_TYPE_OMV") | Some("MUSIC_VIDEO_TYPE_UGC") => TrackKind::Video,
        Some("MUSIC_VIDEO_TYPE_PODCAST_EPISODE") => TrackKind::Episode,
        _ => match type_hint {
            Some(kind) => kind,
            None if album.is_some() => TrackKind::Song,
            None => TrackKind::Unknown,
        },
    };

    Some(Track {
        key,
        title,
        artists,
        album,
        duration_ms,
        isrc: None,
        kind,
        added_at: None,
        play_count,
    })
}

/// YouTube Music 검색 응답의 재생수 문자열(예: `26억회 재생`, `1.4천회 재생`, `691회 재생`)을 수치로 바꾼다.
pub fn parse_play_count(text: &str) -> Option<u64> {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.' || chars[i] == ',') {
            i += 1;
        }
        let number_text: String = chars[start..i].iter().filter(|c| **c != ',').collect();
        let Ok(number) = number_text.parse::<f64>() else {
            continue;
        };
        let mut j = i;
        while j < chars.len() && chars[j].is_whitespace() {
            j += 1;
        }
        let unit = chars.get(j).copied();
        let mult = match unit {
            Some('억') => Some(100_000_000.0),
            Some('만') => Some(10_000.0),
            Some('천') => Some(1_000.0),
            Some('회') => Some(1.0),
            _ => None,
        };
        if let Some(mult) = mult {
            // 접미사가 바로 붙어 있는 경우(예: 억회/만회/천회)만 재생수로 간주한다.
            let after = chars.get(j + 1).copied();
            if unit == Some('회') || after == Some('회') {
                return Some((number * mult).round() as u64);
            }
        }
        if unit == Some(':') || chars.get(i).copied() == Some(':') {
            continue;
        }
    }
    None
}

fn flex_column_runs(column: &Value) -> Option<&Vec<Value>> {
    column
        .get("musicResponsiveListItemFlexColumnRenderer")
        .and_then(|inner| inner.get("text"))
        .and_then(|text| text.get("runs"))
        .and_then(Value::as_array)
}

fn extract_video_id<'a>(renderer: &'a Value, title_runs: &'a [Value]) -> Option<&'a str> {
    renderer
        .get("playlistItemData")
        .and_then(|v| v.get("videoId"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .or_else(|| {
            watch_endpoint(renderer.get("navigationEndpoint"))
                .and_then(|ep| ep.get("videoId"))
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
        })
        .or_else(|| {
            overlay_watch_endpoint(renderer)
                .and_then(|ep| ep.get("videoId"))
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
        })
        .or_else(|| {
            on_tap_watch_endpoint(renderer)
                .and_then(|ep| ep.get("videoId"))
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
        })
        .or_else(|| {
            title_runs.iter().find_map(|run| {
                watch_endpoint(run.get("navigationEndpoint"))
                    .and_then(|ep| ep.get("videoId"))
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
            })
        })
}

fn extract_music_video_type(renderer: &Value, title_runs: &[Value]) -> Option<String> {
    let from_endpoint = |ep: Option<&Value>| -> Option<String> {
        ep?.get("watchEndpointMusicSupportedConfigs")
            .and_then(|v| v.get("watchEndpointMusicConfig"))
            .and_then(|v| v.get("musicVideoType"))
            .and_then(Value::as_str)
            .map(str::to_string)
    };

    from_endpoint(watch_endpoint(renderer.get("navigationEndpoint")))
        .or_else(|| from_endpoint(overlay_watch_endpoint(renderer)))
        .or_else(|| from_endpoint(on_tap_watch_endpoint(renderer)))
        .or_else(|| {
            title_runs
                .iter()
                .find_map(|run| from_endpoint(watch_endpoint(run.get("navigationEndpoint"))))
        })
}

fn watch_endpoint(navigation: Option<&Value>) -> Option<&Value> {
    navigation?.get("watchEndpoint")
}

fn on_tap_watch_endpoint(renderer: &Value) -> Option<&Value> {
    let on_tap = renderer.get("onTap")?;
    watch_endpoint(Some(on_tap)).or_else(|| watch_endpoint(on_tap.get("navigationEndpoint")))
}

fn overlay_watch_endpoint(renderer: &Value) -> Option<&Value> {
    renderer
        .get("overlay")
        .and_then(|v| v.get("musicItemThumbnailOverlayRenderer"))
        .and_then(|v| v.get("content"))
        .and_then(|v| v.get("musicPlayButtonRenderer"))
        .and_then(|v| v.get("playNavigationEndpoint"))
        .and_then(|v| v.get("watchEndpoint"))
}

fn run_browse_id(run: &Value) -> Option<&str> {
    run.get("navigationEndpoint")
        .and_then(|v| v.get("browseEndpoint"))
        .and_then(|v| v.get("browseId"))
        .and_then(Value::as_str)
}

fn join_runs_text(runs: &[Value]) -> String {
    let mut out = String::new();
    for run in runs {
        if let Some(text) = run.get("text").and_then(Value::as_str) {
            out.push_str(text);
        }
    }
    out
}

fn split_bullet_runs(runs: &[Value]) -> Vec<Vec<Value>> {
    let mut groups = Vec::new();
    let mut current = Vec::new();
    for run in runs {
        let text = run.get("text").and_then(Value::as_str).unwrap_or_default();
        if text.trim() == "•" {
            if !current.is_empty() {
                groups.push(current);
                current = Vec::new();
            }
        } else {
            current.push(run.clone());
        }
    }
    if !current.is_empty() {
        groups.push(current);
    }
    groups
}

fn is_artist_separator(text: &str) -> bool {
    matches!(
        text.trim().to_ascii_lowercase().as_str(),
        "&" | "," | "and" | "x" | "feat." | "ft." | "및"
    )
}

fn split_artist_texts(runs: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for run in runs {
        let text = run
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        if text.is_empty() || is_artist_separator(text) {
            continue;
        }
        out.push(text.to_string());
    }
    out
}

fn push_unique(target: &mut Vec<String>, value: &str) {
    if !target.iter().any(|existing| existing == value) {
        target.push(value.to_string());
    }
}

fn classify_type_label(text: &str) -> Option<TrackKind> {
    match text.trim().to_ascii_lowercase().as_str() {
        "song" | "노래" => Some(TrackKind::Song),
        "video" | "동영상" => Some(TrackKind::Video),
        "episode" | "에피소드" => Some(TrackKind::Episode),
        _ => None,
    }
}

fn is_ignored_label(text: &str) -> bool {
    matches!(
        text.trim().to_ascii_lowercase().as_str(),
        "single"
            | "ep"
            | "album"
            | "playlist"
            | "artist"
            | "podcast"
            | "싱글"
            | "앨범"
            | "재생목록"
    )
}

fn is_stats_token(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    lower.ends_with(" views")
        || lower.ends_with(" view")
        || lower.ends_with(" plays")
        || lower.ends_with(" play")
        || lower.contains("조회수")
        || lower.contains("재생 ")
        || lower.contains("회 재생")
        || lower.ends_with("재생")
}

fn collect_playlists(node: &Value, out: &mut Vec<(String, String)>, seen: &mut HashSet<String>) {
    match node {
        Value::Object(map) => {
            if let Some(renderer) = map.get("musicTwoRowItemRenderer") {
                if let Some((id, title)) = parse_two_row_playlist(renderer)
                    && seen.insert(id.clone())
                {
                    out.push((id, title));
                }
                return;
            }
            if let Some(renderer) = map.get("musicResponsiveListItemRenderer") {
                if let Some((id, title)) = parse_list_playlist(renderer)
                    && seen.insert(id.clone())
                {
                    out.push((id, title));
                }
                return;
            }
            for value in map.values() {
                collect_playlists(value, out, seen);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_playlists(item, out, seen);
            }
        }
        _ => {}
    }
}

fn normalize_playlist_id(raw_browse_id: &str) -> Option<String> {
    let stripped = raw_browse_id
        .strip_prefix("VL")
        .unwrap_or(raw_browse_id)
        .trim();
    if stripped.is_empty()
        || stripped == "LM"
        || stripped == "SE"
        || stripped.starts_with("FEmusic_")
        || stripped.starts_with("FE")
    {
        return None;
    }
    Some(stripped.to_string())
}

fn parse_two_row_playlist(renderer: &Value) -> Option<(String, String)> {
    let browse_id = renderer
        .get("navigationEndpoint")
        .and_then(|v| v.get("browseEndpoint"))
        .and_then(|v| v.get("browseId"))
        .and_then(Value::as_str)
        .or_else(|| {
            renderer
                .get("title")
                .and_then(|v| v.get("runs"))
                .and_then(Value::as_array)
                .and_then(|runs| runs.first())
                .and_then(run_browse_id)
        })?;
    let id = normalize_playlist_id(browse_id)?;
    let title = renderer
        .get("title")
        .and_then(|t| {
            t.get("simpleText")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    t.get("runs")
                        .and_then(Value::as_array)
                        .map(|runs| join_runs_text(runs))
                })
        })
        .unwrap_or_default()
        .trim()
        .to_string();
    if title.is_empty() {
        return None;
    }
    Some((id, title))
}

fn parse_list_playlist(renderer: &Value) -> Option<(String, String)> {
    let browse_id = renderer
        .get("navigationEndpoint")
        .and_then(|v| v.get("browseEndpoint"))
        .and_then(|v| v.get("browseId"))
        .and_then(Value::as_str)?;
    let id = normalize_playlist_id(browse_id)?;
    let title = renderer
        .get("flexColumns")
        .and_then(Value::as_array)
        .and_then(|cols| cols.first())
        .and_then(flex_column_runs)
        .map(|runs| join_runs_text(runs))
        .unwrap_or_default()
        .trim()
        .to_string();
    if title.is_empty() {
        return None;
    }
    Some((id, title))
}

async fn ensure_ytmusic_page(cdp: &mut CdpClient) -> Result<(), AppError> {
    let href = cdp
        .evaluate("location.href")
        .await
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default();
    if !href.starts_with(YOUTUBE_MUSIC_ORIGIN) {
        cdp.navigate(YOUTUBE_MUSIC_URL).await.map_err(cdp_error)?;
        let after = cdp
            .evaluate("location.href")
            .await
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default();
        if after.contains("accounts.google.com") {
            return Err(AppError::Auth(
                "YouTube Music에 로그인이 필요합니다. Chrome에서 music.youtube.com에 로그인한 뒤 다시 실행하세요."
                    .to_string(),
            ));
        }
    }
    cdp.wait_for_ytcfg().await.map_err(cdp_error)?;
    Ok(())
}

async fn send_ytmusic_js(
    cdp: &mut CdpClient,
    script: &str,
    options: &YtMusicReadOptions,
    label: &str,
) -> Result<Value, AppError> {
    let mut attempt = 0u32;
    let response = loop {
        let value = cdp.evaluate(script).await.map_err(cdp_error)?;
        let resp = page::response_from(value).map_err(cdp_error)?;
        ensure_auth_error(&resp)?;
        let retryable = resp.is_rate_limited() || resp.is_server_error();
        if !retryable || attempt >= MAX_RETRIES {
            break resp;
        }
        let backoff_ms = options
            .retry_base_ms
            .saturating_mul(2u64.saturating_pow(attempt));
        if backoff_ms > 0 {
            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
        }
        attempt += 1;
    };

    if response.is_rate_limited() || response.is_server_error() {
        return Err(AppError::Partial(format!(
            "{label}: 요청이 제한되었거나 일시적 서버 오류입니다(HTTP {}). 잠시 후 다시 실행하세요.",
            response.status
        )));
    }
    if !response.ok {
        let detail = if !response.error.is_empty() {
            clip(&response.error)
        } else {
            clip(&response.body)
        };
        return Err(AppError::Config(format!(
            "{label}: 요청 실패(HTTP {}) — {detail}",
            response.status
        )));
    }

    let parsed = response.json().ok_or_else(|| {
        AppError::Config(format!(
            "{label}: JSON 응답을 해석할 수 없습니다 — {}",
            clip(&response.body)
        ))
    })?;

    if let Some(error) = parsed.get("error").filter(|v| v.is_object()) {
        let status = error
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let code = error.get("code").and_then(Value::as_u64).unwrap_or(0);
        if status == "UNAUTHENTICATED" || matches!(code, 401 | 403) {
            return Err(AppError::Auth(format!(
                "{label}: YouTube Music 브라우저 세션이 만료되었거나 권한이 없습니다({status} {code}). Chrome에서 다시 로그인하세요."
            )));
        }
    }

    Ok(parsed)
}

async fn pace(options: &YtMusicReadOptions, jitter: &mut Jitter) {
    let wait_ms = options.delay_ms.saturating_add(
        jitter
            .duration(Duration::from_millis(options.jitter_ms))
            .as_millis() as u64,
    );
    if wait_ms > 0 {
        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
    }
}

async fn browse_track_list(
    cdp: &mut CdpClient,
    browse_id: &str,
    options: &YtMusicReadOptions,
    jitter: &mut Jitter,
    label: &str,
) -> Result<Vec<Track>, AppError> {
    let mut tracks = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut seen_tokens = HashSet::new();
    let mut continuation: Option<String> = None;

    for page_index in 0..options.max_pages.max(1) {
        if page_index > 0 {
            pace(options, jitter).await;
        }
        let script = ytmusic_browse_js(browse_id, continuation.as_deref());
        let json = send_ytmusic_js(cdp, &script, options, label).await?;
        let (page_tracks, next) = parse_track_list_response(&json);
        for track in page_tracks {
            if seen_ids.insert(track.key.id().to_string()) {
                tracks.push(track);
            }
        }
        match next {
            Some(token) if seen_tokens.insert(token.clone()) => continuation = Some(token),
            _ => break,
        }
    }
    Ok(tracks)
}

/// YouTube Music 검색 응답 JSON에서 앨범 카드(`MPREb...`)를 추출한다.
///
/// `__stk_dual_search` 형식이면 필터 없는 응답과 노래 필터 응답을 모두 훑어 중복 제거한다.
pub fn parse_album_cards(json: &Value) -> Vec<AlbumCard> {
    let mut cards = Vec::new();
    let mut seen = HashSet::new();
    if let Some(dual) = json.get("__stk_dual_search") {
        for part_name in ["unfiltered", "songs"] {
            if let Some(part) = dual.get(part_name) {
                collect_album_cards(part, &mut cards, &mut seen);
            }
        }
        return cards;
    }
    collect_album_cards(json, &mut cards, &mut seen);
    cards
}

fn collect_album_cards(node: &Value, out: &mut Vec<AlbumCard>, seen: &mut HashSet<String>) {
    match node {
        Value::Object(map) => {
            if let Some(renderer) = map.get("musicCardShelfRenderer")
                && let Some(card) = parse_album_card_shelf(renderer)
                && seen.insert(card.browse_id.clone())
            {
                out.push(card);
            }
            if let Some(renderer) = map.get("musicResponsiveListItemRenderer") {
                if let Some(card) = parse_album_list_item(renderer)
                    && seen.insert(card.browse_id.clone())
                {
                    out.push(card);
                }
                return;
            }
            for value in map.values() {
                collect_album_cards(value, out, seen);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_album_cards(item, out, seen);
            }
        }
        _ => {}
    }
}

fn parse_album_card_shelf(renderer: &Value) -> Option<AlbumCard> {
    let title_runs = renderer
        .get("title")
        .and_then(|v| v.get("runs"))
        .and_then(Value::as_array)?;
    let browse_id = renderer
        .get("onTap")
        .and_then(|v| v.get("browseEndpoint"))
        .and_then(|v| v.get("browseId"))
        .and_then(Value::as_str)
        .or_else(|| title_runs.iter().find_map(run_browse_id))?;
    if !browse_id.starts_with("MPREb") {
        return None;
    }
    let title = join_runs_text(title_runs).trim().to_string();
    if title.is_empty() {
        return None;
    }
    let subtitle = renderer
        .get("subtitle")
        .and_then(|v| v.get("runs"))
        .and_then(Value::as_array)
        .map(|runs| join_runs_text(runs).trim().to_string())
        .unwrap_or_default();
    Some(AlbumCard {
        browse_id: browse_id.to_string(),
        title,
        subtitle,
    })
}

fn parse_album_list_item(renderer: &Value) -> Option<AlbumCard> {
    let flex_columns = renderer.get("flexColumns").and_then(Value::as_array)?;
    let title_runs = flex_column_runs(flex_columns.first()?)?;
    let browse_id = renderer
        .get("navigationEndpoint")
        .and_then(|v| v.get("browseEndpoint"))
        .and_then(|v| v.get("browseId"))
        .and_then(Value::as_str)
        .or_else(|| title_runs.iter().find_map(run_browse_id))?;
    if !browse_id.starts_with("MPREb") {
        return None;
    }
    let title = join_runs_text(title_runs).trim().to_string();
    if title.is_empty() {
        return None;
    }
    let subtitle = flex_columns
        .get(1)
        .and_then(flex_column_runs)
        .map(|runs| join_runs_text(runs).trim().to_string())
        .unwrap_or_default();
    Some(AlbumCard {
        browse_id: browse_id.to_string(),
        title,
        subtitle,
    })
}

fn parse_album_subtitle_artists(subtitle: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in subtitle.split('•') {
        let trimmed = part.trim();
        if trimmed.is_empty()
            || is_ignored_label(trimmed)
            || is_stats_token(trimmed)
            || trimmed.ends_with('년')
            || trimmed.chars().all(|c| c.is_ascii_digit())
        {
            continue;
        }
        for name in trimmed.split([',', '&']) {
            let cleaned = name.trim();
            if !cleaned.is_empty() && !is_artist_separator(cleaned) {
                push_unique(&mut out, cleaned);
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

fn is_karaoke_or_tribute_album(card: &AlbumCard) -> bool {
    let text = format!("{} {}", card.title, card.subtitle).to_lowercase();
    [
        "karaoke",
        "노래방",
        "in the style of",
        "originally performed by",
        "tribute",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

/// 원본 곡의 앨범·아티스트 메타데이터와 잘 맞는 앨범 카드를 최대 `limit`개 고른다.
pub fn select_matching_album_cards(
    source: &Track,
    cards: &[AlbumCard],
    limit: usize,
) -> Vec<AlbumCard> {
    if limit == 0 {
        return Vec::new();
    }
    let norm = normalize_track(source);
    let src_album = norm.album.as_deref().unwrap_or_default();
    let src_title = norm.main_title.as_str();
    let src_artists = &norm.artists;

    let mut ranked: Vec<(f64, usize, &AlbumCard)> = Vec::new();
    for (idx, card) in cards.iter().enumerate() {
        if is_karaoke_or_tribute_album(card) {
            continue;
        }
        let card_title = normalize_text_simple(&card.title);
        let card_sub = normalize_text_simple(&card.subtitle);
        let album_sim = if src_album.is_empty() {
            0.0
        } else {
            let exact = text_similarity(src_album, &card_title);
            let contains = if card_title.len() >= 3
                && (card_title.contains(src_album) || src_album.contains(&card_title))
            {
                0.85
            } else {
                0.0
            };
            exact.max(contains)
        };
        let title_sim = if src_title.is_empty() {
            0.0
        } else {
            text_similarity(src_title, &card_title)
        };
        let artist_hit = src_artists
            .iter()
            .any(|a| a.len() >= 2 && card_sub.contains(a.as_str()));
        let score = (album_sim * 0.70) + (title_sim * 0.15) + if artist_hit { 0.30 } else { 0.0 };
        let keep = album_sim >= 0.70 || (artist_hit && (album_sim >= 0.35 || title_sim >= 0.70));
        if keep {
            ranked.push((score, idx, card));
        }
    }
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    ranked
        .into_iter()
        .take(limit)
        .map(|(_, _, card)| card.clone())
        .collect()
}

fn normalize_text_simple(input: &str) -> String {
    crate::music::normalize::normalize_text(&input.to_lowercase())
}

/// 앨범 `browse` 응답에서 곡 목록을 추출하고, 비어 있는 앨범·아티스트 정보를 보완한다.
pub fn parse_album_tracks_response(
    json: &Value,
    fallback_album: &str,
    fallback_artists: &[String],
) -> Vec<Track> {
    let header_artists = extract_album_header_artists(json);
    let default_artists = if header_artists.is_empty() {
        fallback_artists
    } else {
        &header_artists
    };
    let (mut tracks, _) = parse_track_list_response(json);
    for track in &mut tracks {
        if track.album.is_none() && !fallback_album.trim().is_empty() {
            track.album = Some(fallback_album.trim().to_string());
        }
        if track.artists.is_empty() && !default_artists.is_empty() {
            track.artists = default_artists.to_vec();
        }
        if track.kind == TrackKind::Unknown {
            track.kind = TrackKind::Song;
        }
    }
    tracks
}

fn extract_album_header_artists(json: &Value) -> Vec<String> {
    let mut out = Vec::new();
    collect_header_artists(json, &mut out);
    out
}

fn collect_header_artists(node: &Value, out: &mut Vec<String>) {
    if !out.is_empty() {
        return;
    }
    match node {
        Value::Object(map) => {
            if let Some(header) = map.get("musicResponsiveHeaderRenderer")
                && let Some(runs) = header
                    .get("straplineTextOne")
                    .and_then(|v| v.get("runs"))
                    .and_then(Value::as_array)
            {
                for run in runs {
                    let text = run
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim();
                    if !text.is_empty() && !is_artist_separator(text) {
                        push_unique(out, text);
                    }
                }
                if !out.is_empty() {
                    return;
                }
            }
            for value in map.values() {
                collect_header_artists(value, out);
                if !out.is_empty() {
                    return;
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_header_artists(item, out);
                if !out.is_empty() {
                    return;
                }
            }
        }
        _ => {}
    }
}

/// YouTube Music에서 곡을 검색한다.
pub async fn search_ytmusic(
    cdp: &mut CdpClient,
    query: &str,
    options: &YtMusicReadOptions,
) -> Result<Vec<Track>, AppError> {
    let (tracks, _) = search_ytmusic_with_albums(cdp, query, options).await?;
    Ok(tracks)
}

/// YouTube Music에서 곡과 앨범 카드(`MPREb...`)를 함께 검색한다.
pub async fn search_ytmusic_with_albums(
    cdp: &mut CdpClient,
    query: &str,
    options: &YtMusicReadOptions,
) -> Result<(Vec<Track>, Vec<AlbumCard>), AppError> {
    ensure_ytmusic_page(cdp).await?;
    let script = ytmusic_search_js(query, Some(YTMUSIC_SONGS_SEARCH_PARAMS));
    let json = send_ytmusic_js(cdp, &script, options, "YouTube Music 검색").await?;
    Ok((parse_search_response(&json), parse_album_cards(&json)))
}

/// YouTube Music 앨범(`MPREb...`)의 수록곡을 조회한다.
pub async fn browse_ytmusic_album(
    cdp: &mut CdpClient,
    album: &AlbumCard,
    options: &YtMusicReadOptions,
) -> Result<Vec<Track>, AppError> {
    ensure_ytmusic_page(cdp).await?;
    let script = ytmusic_browse_js(&album.browse_id, None);
    let json = send_ytmusic_js(cdp, &script, options, "YouTube Music 앨범").await?;
    let fallback_artists = parse_album_subtitle_artists(&album.subtitle);
    Ok(parse_album_tracks_response(
        &json,
        &album.title,
        &fallback_artists,
    ))
}

/// YouTube Music 좋아요 곡 목록을 끝까지 읽는다.
pub async fn read_ytmusic_liked(
    cdp: &mut CdpClient,
    options: &YtMusicReadOptions,
) -> Result<Vec<Track>, AppError> {
    ensure_ytmusic_page(cdp).await?;
    let mut jitter = Jitter::with_seed(options.seed);
    browse_track_list(
        cdp,
        YTMUSIC_LIKED_BROWSE_ID,
        options,
        &mut jitter,
        "YouTube Music 좋아요 곡",
    )
    .await
}

async fn read_ytmusic_playlist_refs(
    cdp: &mut CdpClient,
    options: &YtMusicReadOptions,
    jitter: &mut Jitter,
) -> Result<Vec<(String, String)>, AppError> {
    let mut refs = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut seen_tokens = HashSet::new();
    let mut continuation: Option<String> = None;

    for page_index in 0..options.max_pages.max(1) {
        if page_index > 0 {
            pace(options, jitter).await;
        }
        let script = ytmusic_browse_js(YTMUSIC_PLAYLISTS_BROWSE_ID, continuation.as_deref());
        let json =
            send_ytmusic_js(cdp, &script, options, "YouTube Music 플레이리스트 목록").await?;
        let (page_refs, next) = parse_playlist_list_response(&json);
        for (id, title) in page_refs {
            if seen_ids.insert(id.clone()) {
                refs.push((id, title));
            }
        }
        match next {
            Some(token) if seen_tokens.insert(token.clone()) => continuation = Some(token),
            _ => break,
        }
    }
    Ok(refs)
}

async fn read_ytmusic_playlists_with_skipped(
    cdp: &mut CdpClient,
    options: &YtMusicReadOptions,
    jitter: &mut Jitter,
) -> Result<(Vec<Playlist>, Vec<SkippedPlaylist>), AppError> {
    ensure_ytmusic_page(cdp).await?;
    let refs = read_ytmusic_playlist_refs(cdp, options, jitter).await?;
    let mut playlists = Vec::with_capacity(refs.len());
    let mut skipped = Vec::new();

    for (playlist_id, title) in refs {
        pace(options, jitter).await;
        let browse_id = if playlist_id.starts_with("VL") {
            playlist_id.clone()
        } else {
            format!("VL{playlist_id}")
        };
        let label = format!("YouTube Music 플레이리스트 '{title}'");
        match browse_track_list(cdp, &browse_id, options, jitter, &label).await {
            Ok(items) => playlists.push(Playlist {
                id: playlist_id,
                title,
                description: None,
                owner_id: None,
                is_owned: true,
                items,
            }),
            Err(error @ AppError::Auth(_)) | Err(error @ AppError::Partial(_)) => {
                return Err(error);
            }
            Err(error) => skipped.push(SkippedPlaylist {
                id: playlist_id,
                title,
                reason: error.to_string(),
            }),
        }
    }

    Ok((playlists, skipped))
}

/// YouTube Music 플레이리스트 목록과 각 플레이리스트의 곡을 읽는다.
pub async fn read_ytmusic_playlists(
    cdp: &mut CdpClient,
    options: &YtMusicReadOptions,
) -> Result<Vec<Playlist>, AppError> {
    let mut jitter = Jitter::with_seed(options.seed);
    let (playlists, _skipped) =
        read_ytmusic_playlists_with_skipped(cdp, options, &mut jitter).await?;
    Ok(playlists)
}

/// YouTube Music 라이브러리 스냅샷(좋아요 곡 + 플레이리스트)을 읽는다.
pub async fn read_ytmusic_library(
    cdp: &mut CdpClient,
    options: &YtMusicReadOptions,
    now: DateTime<Utc>,
) -> Result<LibrarySnapshot, AppError> {
    ensure_ytmusic_page(cdp).await?;
    let mut jitter = Jitter::with_seed(options.seed);

    let raw_likes = browse_track_list(
        cdp,
        YTMUSIC_LIKED_BROWSE_ID,
        options,
        &mut jitter,
        "YouTube Music 좋아요 곡",
    )
    .await?;

    let mut unsupported_count = 0usize;
    let mut likes = Vec::with_capacity(raw_likes.len());
    for track in raw_likes {
        if track.is_supported() {
            likes.push(track);
        } else {
            unsupported_count += 1;
        }
    }

    pace(options, &mut jitter).await;
    let (raw_playlists, skipped_playlists) =
        read_ytmusic_playlists_with_skipped(cdp, options, &mut jitter).await?;

    let mut playlists = Vec::with_capacity(raw_playlists.len());
    for mut playlist in raw_playlists {
        let mut supported_items = Vec::with_capacity(playlist.items.len());
        for track in playlist.items {
            if track.is_supported() {
                supported_items.push(track);
            } else {
                unsupported_count += 1;
            }
        }
        playlist.items = supported_items;
        playlists.push(playlist);
    }

    Ok(LibrarySnapshot {
        service: Service::YtMusic,
        fetched_at: now,
        likes,
        playlists,
        unsupported_count,
        skipped_playlists,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn js_builders_embed_origin_sapisidhash_and_no_anti_detection() {
        let search = ytmusic_search_js("아이유 밤편지", Some(YTMUSIC_SONGS_SEARCH_PARAMS));
        assert!(search.contains("https://music.youtube.com"));
        assert!(search.contains("/youtubei/v1/search"));
        assert!(search.contains("SAPISIDHASH"));
        assert!(search.contains("x-goog-authuser"));
        assert!(search.contains("SESSION_INDEX"));
        assert!(search.contains("INNERTUBE_API_KEY"));
        assert!(search.contains("INNERTUBE_CONTEXT"));
        assert!(search.contains("아이유 밤편지"));
        assert!(search.contains(YTMUSIC_SONGS_SEARCH_PARAMS));
        assert!(search.contains("chipCloudChipRenderer"));
        assert!(search.contains("findSongsParams"));
        assert!(search.contains("songsParams"));
        assert!(search.contains("utcOffsetMinutes"));
        assert!(search.contains("screenWidthPoints"));
        assert!(
            !search.contains("navigator.webdriver"),
            "자동화 탐지 우회 코드는 넣지 않는다"
        );

        let search_no_params = ytmusic_search_js("hello \"world\"", None);
        assert!(search_no_params.contains(r#"hello \"world\""#));
        assert!(search_no_params.contains("params: songsParams"));

        let browse = ytmusic_browse_js(YTMUSIC_LIKED_BROWSE_ID, Some("CONT_1"));
        assert!(browse.contains("/youtubei/v1/browse"));
        assert!(browse.contains(YTMUSIC_LIKED_BROWSE_ID));
        assert!(browse.contains("CONT_1"));
        assert!(!browse.contains("findSongsParams"));
    }

    #[test]
    fn parse_duration_ms_handles_valid_and_invalid_inputs() {
        assert_eq!(parse_duration_ms("3:45"), Some(225_000));
        assert_eq!(parse_duration_ms("0:59"), Some(59_000));
        assert_eq!(parse_duration_ms("1:02:30"), Some(3_750_000));
        assert_eq!(parse_duration_ms(" 10:00 "), Some(600_000));
        assert_eq!(parse_duration_ms("65:10"), Some(3_910_000));

        assert_eq!(parse_duration_ms(""), None);
        assert_eq!(parse_duration_ms("3:"), None);
        assert_eq!(parse_duration_ms(":45"), None);
        assert_eq!(parse_duration_ms("3:60"), None);
        assert_eq!(parse_duration_ms("1:60:00"), None);
        assert_eq!(parse_duration_ms("1:02:60"), None);
        assert_eq!(parse_duration_ms("1:02:03:04"), None);
        assert_eq!(parse_duration_ms("3m45s"), None);
        assert_eq!(parse_duration_ms("12M views"), None);
    }

    #[test]
    fn parse_play_count_reads_korean_units_and_ignores_duration() {
        assert_eq!(parse_play_count("26억회 재생"), Some(2_600_000_000));
        assert_eq!(parse_play_count("2.6억회 재생"), Some(260_000_000));
        assert_eq!(parse_play_count("1.4천회 재생"), Some(1_400));
        assert_eq!(parse_play_count("18만회 재생"), Some(180_000));
        assert_eq!(parse_play_count("691회 재생"), Some(691));
        assert_eq!(parse_play_count("4:01"), None);
    }

    #[test]
    fn parse_search_response_distinguishes_song_and_video_and_dedups() {
        let fixture = json!({
            "contents": {
                "tabbedSearchResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "content": {
                                "sectionListRenderer": {
                                    "contents": [{
                                        "musicShelfRenderer": {
                                            "contents": [
                                                {
                                                    "musicResponsiveListItemRenderer": {
                                                        "playlistItemData": { "videoId": "SONG_ID_001" },
                                                        "flexColumns": [
                                                            {
                                                                "musicResponsiveListItemFlexColumnRenderer": {
                                                                    "text": {
                                                                        "runs": [{
                                                                            "text": "Sample Song",
                                                                            "navigationEndpoint": {
                                                                                "watchEndpoint": {
                                                                                    "videoId": "SONG_ID_001",
                                                                                    "watchEndpointMusicSupportedConfigs": {
                                                                                        "watchEndpointMusicConfig": {
                                                                                            "musicVideoType": "MUSIC_VIDEO_TYPE_ATV"
                                                                                        }
                                                                                    }
                                                                                }
                                                                            }
                                                                        }]
                                                                    }
                                                                }
                                                            },
                                                            {
                                                                "musicResponsiveListItemFlexColumnRenderer": {
                                                                    "text": {
                                                                        "runs": [
                                                                            { "text": "Song" },
                                                                            { "text": " • " },
                                                                            {
                                                                                "text": "Artist One",
                                                                                "navigationEndpoint": {
                                                                                    "browseEndpoint": { "browseId": "UC_ARTIST_1" }
                                                                                }
                                                                            },
                                                                            { "text": " & " },
                                                                            {
                                                                                "text": "Artist Two",
                                                                                "navigationEndpoint": {
                                                                                    "browseEndpoint": { "browseId": "UC_ARTIST_2" }
                                                                                }
                                                                            },
                                                                            { "text": " • " },
                                                                            {
                                                                                "text": "Sample Album",
                                                                                "navigationEndpoint": {
                                                                                    "browseEndpoint": { "browseId": "MPREb_ALBUM_1" }
                                                                                }
                                                                            },
                                                                            { "text": " • " },
                                                                            { "text": "3:45" }
                                                                        ]
                                                                    }
                                                                }
                                                            }
                                                        ]
                                                    }
                                                },
                                                {
                                                    "musicResponsiveListItemRenderer": {
                                                        "overlay": {
                                                            "musicItemThumbnailOverlayRenderer": {
                                                                "content": {
                                                                    "musicPlayButtonRenderer": {
                                                                        "playNavigationEndpoint": {
                                                                            "watchEndpoint": {
                                                                                "videoId": "VIDEO_ID_02",
                                                                                "watchEndpointMusicSupportedConfigs": {
                                                                                    "watchEndpointMusicConfig": {
                                                                                        "musicVideoType": "MUSIC_VIDEO_TYPE_OMV"
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        },
                                                        "flexColumns": [
                                                            {
                                                                "musicResponsiveListItemFlexColumnRenderer": {
                                                                    "text": { "runs": [{ "text": "Sample Song (Official Video)" }] }
                                                                }
                                                            },
                                                            {
                                                                "musicResponsiveListItemFlexColumnRenderer": {
                                                                    "text": {
                                                                        "runs": [
                                                                            { "text": "Artist One" },
                                                                            { "text": " • " },
                                                                            { "text": "12M views" },
                                                                            { "text": " • " },
                                                                            { "text": "4:02" }
                                                                        ]
                                                                    }
                                                                }
                                                            }
                                                        ]
                                                    }
                                                },
                                                {
                                                    "musicResponsiveListItemRenderer": {
                                                        "playlistItemData": { "videoId": "SONG_ID_001" },
                                                        "flexColumns": [{
                                                            "musicResponsiveListItemFlexColumnRenderer": {
                                                                "text": { "runs": [{ "text": "Duplicate Song" }] }
                                                            }
                                                        }]
                                                    }
                                                },
                                                {
                                                    "musicResponsiveListItemRenderer": {
                                                        "playlistItemData": { "videoId": "bad id!" },
                                                        "flexColumns": [{
                                                            "musicResponsiveListItemFlexColumnRenderer": {
                                                                "text": { "runs": [{ "text": "Invalid Track" }] }
                                                            }
                                                        }]
                                                    }
                                                }
                                            ]
                                        }
                                    }]
                                }
                            }
                        }
                    }]
                }
            }
        });

        let tracks = parse_search_response(&fixture);
        assert_eq!(tracks.len(), 2);

        assert_eq!(tracks[0].key.to_string(), "ytmusic:SONG_ID_001");
        assert_eq!(tracks[0].title, "Sample Song");
        assert_eq!(tracks[0].artists, vec!["Artist One", "Artist Two"]);
        assert_eq!(tracks[0].album.as_deref(), Some("Sample Album"));
        assert_eq!(tracks[0].duration_ms, Some(225_000));
        assert_eq!(tracks[0].kind, TrackKind::Song);

        assert_eq!(tracks[1].key.to_string(), "ytmusic:VIDEO_ID_02");
        assert_eq!(tracks[1].title, "Sample Song (Official Video)");
        assert_eq!(tracks[1].artists, vec!["Artist One"]);
        assert_eq!(tracks[1].album, None);
        assert_eq!(tracks[1].duration_ms, Some(242_000));
        assert_eq!(tracks[1].kind, TrackKind::Video);
    }

    #[test]
    fn parse_search_response_reads_top_result_card_shelf() {
        let fixture = json!({
            "contents": {
                "tabbedSearchResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "content": {
                                "sectionListRenderer": {
                                    "contents": [{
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
                                            "onTap": {
                                                "watchEndpoint": { "videoId": "ZO1xdXOXarc" }
                                            }
                                        }
                                    }]
                                }
                            }
                        }
                    }]
                }
            }
        });

        let tracks = parse_search_response(&fixture);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].key.to_string(), "ytmusic:ZO1xdXOXarc");
        assert_eq!(tracks[0].title, "봄날");
        assert_eq!(tracks[0].artists, vec!["BTS (방탄소년단)"]);
        assert_eq!(tracks[0].album, None);
        assert_eq!(tracks[0].duration_ms, Some(275_000));
        assert_eq!(tracks[0].kind, TrackKind::Song);
    }

    #[test]
    fn parse_playlist_list_response_strips_vl_and_skips_system_cards() {
        let fixture = json!({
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
                                "title": { "runs": [{ "text": "New Releases" }] },
                                "navigationEndpoint": { "browseEndpoint": { "browseId": "FEmusic_new_releases" } }
                            }
                        },
                        {
                            "musicTwoRowItemRenderer": {
                                "title": { "runs": [{ "text": "Morning Coffee" }] },
                                "navigationEndpoint": { "browseEndpoint": { "browseId": "VLPL_COFFEE_1" } }
                            }
                        },
                        {
                            "musicResponsiveListItemRenderer": {
                                "navigationEndpoint": { "browseEndpoint": { "browseId": "PL_DRIVE_2" } },
                                "flexColumns": [{
                                    "musicResponsiveListItemFlexColumnRenderer": {
                                        "text": { "runs": [{ "text": "Night Drive" }] }
                                    }
                                }]
                            }
                        }
                    ],
                    "continuations": [{
                        "nextContinuationData": { "continuation": "NEXT_PL_TOKEN" }
                    }]
                }
            }
        });

        let (playlists, next) = parse_playlist_list_response(&fixture);
        assert_eq!(
            playlists,
            vec![
                ("PL_COFFEE_1".to_string(), "Morning Coffee".to_string()),
                ("PL_DRIVE_2".to_string(), "Night Drive".to_string()),
            ]
        );
        assert_eq!(next.as_deref(), Some("NEXT_PL_TOKEN"));
    }

    #[test]
    fn ensure_auth_error_detects_401_403_and_unauthenticated() {
        let ok = PageResponse {
            ok: true,
            status: 200,
            body: "{}".into(),
            error: String::new(),
            truncated: false,
        };
        assert!(ensure_auth_error(&ok).is_ok());

        for status in [401, 403] {
            let err = ensure_auth_error(&PageResponse {
                ok: false,
                status,
                body: String::new(),
                error: String::new(),
                truncated: false,
            })
            .expect_err("인증 오류여야 한다");
            assert_eq!(err.exit_code(), 3);
        }

        let unauth = ensure_auth_error(&PageResponse {
            ok: false,
            status: 400,
            body: r#"{"error":{"status":"UNAUTHENTICATED"}}"#.into(),
            error: String::new(),
            truncated: false,
        })
        .expect_err("UNAUTHENTICATED는 인증 오류여야 한다");
        assert_eq!(unauth.exit_code(), 3);
    }

    fn search_item(
        video_id: &str,
        title: &str,
        artist: &str,
        album: Option<&str>,
        duration: &str,
        video_type: &str,
    ) -> Value {
        let mut runs = vec![
            json!({ "text": "Song" }),
            json!({ "text": " • " }),
            json!({
                "text": artist,
                "navigationEndpoint": {
                    "browseEndpoint": { "browseId": "UC_TEST_ARTIST" }
                }
            }),
        ];
        if let Some(album) = album {
            runs.push(json!({ "text": " • " }));
            runs.push(json!({
                "text": album,
                "navigationEndpoint": {
                    "browseEndpoint": { "browseId": "MPREb_TEST_ALBUM" }
                }
            }));
        }
        runs.push(json!({ "text": " • " }));
        runs.push(json!({ "text": duration }));
        json!({
            "musicResponsiveListItemRenderer": {
                "playlistItemData": { "videoId": video_id },
                "flexColumns": [
                    {
                        "musicResponsiveListItemFlexColumnRenderer": {
                            "text": {
                                "runs": [{
                                    "text": title,
                                    "navigationEndpoint": {
                                        "watchEndpoint": {
                                            "videoId": video_id,
                                            "watchEndpointMusicSupportedConfigs": {
                                                "watchEndpointMusicConfig": {
                                                    "musicVideoType": video_type
                                                }
                                            }
                                        }
                                    }
                                }]
                            }
                        }
                    },
                    {
                        "musicResponsiveListItemFlexColumnRenderer": {
                            "text": { "runs": runs }
                        }
                    }
                ]
            }
        })
    }

    #[test]
    fn parse_search_response_merges_unfiltered_and_songs_by_video_id() {
        let unfiltered = json!({
            "contents": {
                "musicShelfRenderer": {
                    "contents": [
                        search_item(
                            "UF_ONLY",
                            "The Way You Make Me Feel",
                            "Michael Jackson",
                            None,
                            "4:58",
                            "MUSIC_VIDEO_TYPE_OMV"
                        ),
                        search_item(
                            "DUP_ID",
                            "Dup (Official Video)",
                            "Artist",
                            None,
                            "3:20",
                            "MUSIC_VIDEO_TYPE_OMV"
                        )
                    ]
                }
            }
        });
        let songs = json!({
            "contents": {
                "musicShelfRenderer": {
                    "contents": [
                        search_item(
                            "DUP_ID",
                            "Dup",
                            "Artist",
                            Some("Official Album"),
                            "3:20",
                            "MUSIC_VIDEO_TYPE_ATV"
                        ),
                        search_item(
                            "SONGS_ONLY",
                            "Love wins all",
                            "IU",
                            Some("Album"),
                            "3:45",
                            "MUSIC_VIDEO_TYPE_ATV"
                        )
                    ]
                }
            }
        });
        let fixture = json!({
            "__stk_dual_search": {
                "unfiltered": unfiltered,
                "songs": songs
            }
        });

        let tracks = parse_search_response(&fixture);
        assert_eq!(tracks.len(), 3);
        assert_eq!(
            tracks.iter().map(|t| t.key.id()).collect::<Vec<_>>(),
            vec!["UF_ONLY", "DUP_ID", "SONGS_ONLY"]
        );
        let duplicate = tracks
            .iter()
            .find(|t| t.key.id() == "DUP_ID")
            .expect("중복 병합 곡");
        assert_eq!(duplicate.kind, TrackKind::Song);
        assert_eq!(duplicate.title, "Dup");
        assert_eq!(duplicate.album.as_deref(), Some("Official Album"));
        assert_eq!(duplicate.duration_ms, Some(200_000));
    }

    #[test]
    fn parse_track_renderer_ignores_korean_separator_and_stats_tokens() {
        assert!(is_artist_separator("및"));
        for token in ["26억회 재생", "1.4천회 재생", "691회 재생", "재생"] {
            assert!(
                is_stats_token(token),
                "stats token으로 분류되어야 한다: {token}"
            );
        }
        let fixture = json!({
            "contents": {
                "musicShelfRenderer": {
                    "contents": [{
                        "musicResponsiveListItemRenderer": {
                            "playlistItemData": { "videoId": "SEP_ID_1" },
                            "flexColumns": [
                                {
                                    "musicResponsiveListItemFlexColumnRenderer": {
                                        "text": { "runs": [{ "text": "Snowman" }] }
                                    }
                                },
                                {
                                    "musicResponsiveListItemFlexColumnRenderer": {
                                        "text": {
                                            "runs": [
                                                { "text": "Song" },
                                                { "text": " • " },
                                                { "text": "Sia" },
                                                { "text": " 및 " },
                                                { "text": "Endel" },
                                                { "text": " • " },
                                                { "text": "26억회 재생" },
                                                { "text": " • " },
                                                { "text": "4:20" }
                                            ]
                                        }
                                    }
                                }
                            ]
                        }
                    }]
                }
            }
        });
        let tracks = parse_search_response(&fixture);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].artists, vec!["Sia", "Endel"]);
        assert_eq!(tracks[0].album, None);
        assert_eq!(tracks[0].duration_ms, Some(260_000));
    }

    #[test]
    fn parse_card_shelf_track_reads_top_level_video_metadata() {
        let card = |title: &str, field: &str| -> Value {
            let endpoint = json!({
                "watchEndpoint": {
                    "videoId": format!("{field}_VID"),
                    "watchEndpointMusicSupportedConfigs": {
                        "watchEndpointMusicConfig": {
                            "musicVideoType": "MUSIC_VIDEO_TYPE_ATV"
                        }
                    }
                }
            });
            let mut renderer = json!({
                "title": { "runs": [{ "text": title }] },
                "subtitle": {
                    "runs": [
                        { "text": "Song" },
                        { "text": " • " },
                        { "text": "Artist" },
                        { "text": " • " },
                        { "text": "3:00" }
                    ]
                }
            });
            match field {
                "NAV" => renderer["navigationEndpoint"] = endpoint,
                "ON_TAP" => renderer["onTap"] = endpoint,
                "OVERLAY" => {
                    renderer["overlay"] = json!({
                        "musicItemThumbnailOverlayRenderer": {
                            "content": {
                                "musicPlayButtonRenderer": {
                                    "playNavigationEndpoint": endpoint
                                }
                            }
                        }
                    });
                }
                _ => unreachable!(),
            }
            renderer
        };
        let fixture = json!({
            "contents": {
                "musicShelfRenderer": {
                    "contents": [
                        { "musicCardShelfRenderer": card("Nav Card", "NAV") },
                        { "musicCardShelfRenderer": card("OnTap Card", "ON_TAP") },
                        { "musicCardShelfRenderer": card("Overlay Card", "OVERLAY") }
                    ]
                }
            }
        });
        let tracks = parse_search_response(&fixture);
        assert_eq!(tracks.len(), 3);
        assert_eq!(tracks[0].key.id(), "NAV_VID");
        assert_eq!(tracks[1].key.id(), "ON_TAP_VID");
        assert_eq!(tracks[2].key.id(), "OVERLAY_VID");
        assert!(tracks.iter().all(|track| track.kind == TrackKind::Song));
    }
}
