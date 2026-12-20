//! 명령 정의와 라우팅.

use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::Value;

use crate::account::Account;
use crate::auth::{self, FileTokenStore, LoginOptions, LoginOutcome};
use crate::browser::cdp::CdpClient;
use crate::browser::playlists::{
    copy_history_playlist, copy_missing_playlists, read_target_playlists,
};
use crate::browser::reconcile::{
    diff_missing, read_liked_videos, read_subscriptions, reconcile, reconcile_via_api,
};
use crate::browser::sync::{BrowserSyncOptions, sync_actions, verify_account};
use crate::browser::watch_later::{
    WatchLaterFile, plan_watch_later, read_watch_later, sync_watch_later,
};
use crate::config::OAuthConfig;
use crate::error::AppError;
use crate::history::{self, HistoryFile};
use crate::migrate::executor::{ExecOptions, Executor, ExecutorDeps};
use crate::migrate::journal::Journal;
use crate::migrate::model::{Action, DataType, PushKind};
use crate::migrate::progress::ProgressReporter;
use crate::migrate::quota::{QuotaLedger, QuotaSnapshot};
use crate::migrate::status::build_status;
use crate::migrate::{
    WRITE_QUOTA_UNIT, build_plan, estimate_quota, fetch_snapshot, fetch_target_state,
    is_snapshot_fresh, load_or_collect_snapshot, load_plan, save_plan, save_snapshot, summary_json,
};
use crate::paths::{DataLock, Paths};
use crate::youtube::YouTubeApi;
use crate::youtube::client::{ChannelProbe, HttpYouTube, base_from_env};

/// 기본 쿼터 예산(units). 읽기용 500 units를 남겨 둔다.
pub const DEFAULT_BUDGET: u64 = 9_500;

/// 기본 쓰기 간격(ms).
pub const DEFAULT_DELAY_MS: u64 = 200;

/// `stk` 명령줄.
#[derive(Debug, Parser)]
#[command(
    name = "stk",
    version,
    about = "구독 계정 관리 CLI",
    long_about = "YouTube 계정의 구독·플레이리스트·좋아요를 다른 계정으로 복사하고, Takeout 시청기록을 분석합니다. 원본 계정의 데이터는 삭제하지 않습니다.",
    disable_help_flag = true,
    disable_version_flag = true,
    disable_help_subcommand = true,
    propagate_version = true,
    help_template = "{about-with-newline}\n사용법: {usage}\n\n명령:\n{subcommands}\n\n옵션:\n{options}"
)]
pub struct Cli {
    /// 디버그 로그를 출력합니다.
    #[arg(long, global = true)]
    pub verbose: bool,
    /// 경고 이상만 출력합니다.
    #[arg(long, global = true)]
    pub quiet: bool,
    /// 쓰기 요청 하나의 쿼터 단가(기본: 장부 값, 없으면 50).
    #[arg(long, global = true)]
    pub write_cost: Option<u64>,
    /// 도움말을 출력합니다.
    #[arg(long, short = 'h', global = true, action = clap::ArgAction::Help)]
    pub help: Option<bool>,
    /// 버전을 출력합니다.
    #[arg(long, short = 'V', global = true, action = clap::ArgAction::Version)]
    pub version: Option<bool>,
    /// 실행할 명령.
    #[command(subcommand)]
    pub command: Command,
}

/// 최상위 명령.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Google 계정 인증을 관리합니다.
    #[command(
        help_template = "{about-with-newline}\n사용법: {usage}\n\n명령:\n{subcommands}\n\n옵션:\n{options}"
    )]
    Auth {
        /// 인증 하위 명령.
        #[command(subcommand)]
        command: AuthCommand,
    },
    /// 이전 계획을 계산합니다(쓰기 없음).
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Plan {
        /// 계산할 데이터 유형(쉼표 구분).
        #[arg(
            long,
            value_enum,
            value_delimiter = ',',
            default_value = "subscriptions,playlists,likes"
        )]
        types: Vec<DataType>,
        /// 24시간 캐시를 무시하고 원본을 다시 읽습니다.
        #[arg(long)]
        refresh: bool,
        /// 요약을 JSON으로 출력합니다.
        #[arg(long)]
        json: bool,
    },
    /// 계획을 실행합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Push {
        /// 실행할 데이터 유형: subscriptions, playlists, likes, all.
        #[arg(value_enum, hide_possible_values = true)]
        kind: PushKind,
        /// 데이터 유형별 최대 액션 수.
        #[arg(long)]
        limit: Option<usize>,
        /// 오늘 사용할 쿼터 예산(units). 기본: 장부 값 또는 9500.
        #[arg(long)]
        budget: Option<u64>,
        /// 쓰기 요청 사이 지연(ms).
        #[arg(long, default_value_t = DEFAULT_DELAY_MS)]
        delay_ms: u64,
        /// 확인 없이 실행합니다.
        #[arg(long)]
        yes: bool,
    },
    /// Takeout 시청기록을 다룹니다.
    #[command(
        help_template = "{about-with-newline}\n사용법: {usage}\n\n명령:\n{subcommands}\n\n옵션:\n{options}"
    )]
    History {
        /// 시청기록 하위 명령.
        #[command(subcommand)]
        command: HistoryCommand,
    },
    /// 브라우저 세션(CDP)으로 동기화를 실행합니다.
    #[command(
        help_template = "{about-with-newline}\n사용법: {usage}\n\n명령:\n{subcommands}\n\n옵션:\n{options}"
    )]
    Browser {
        /// 브라우저 하위 명령.
        #[command(subcommand)]
        command: BrowserCommand,
    },
    /// 계획·확인·실행을 한 번에 수행합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Migrate {
        /// 데이터 유형별 최대 액션 수.
        #[arg(long)]
        limit: Option<usize>,
        /// 오늘 사용할 쿼터 예산(units). 기본: 장부 값 또는 9500.
        #[arg(long)]
        budget: Option<u64>,
        /// 쓰기 요청 사이 지연(ms).
        #[arg(long, default_value_t = DEFAULT_DELAY_MS)]
        delay_ms: u64,
        /// 원본 스냅샷 캐시를 무시하고 다시 읽습니다.
        #[arg(long)]
        refresh: bool,
        /// 확인 없이 실행합니다.
        #[arg(long)]
        yes: bool,
    },
    /// 이전 진행률과 남은 일수를 보여줍니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Status {
        /// JSON으로 출력합니다.
        #[arg(long)]
        json: bool,
    },
    /// 쿼터 장부를 조회하거나 콘솔 실측값으로 맞춥니다.
    #[command(
        help_template = "{about-with-newline}\n사용법: {usage}\n\n명령:\n{subcommands}\n\n옵션:\n{options}"
    )]
    Quota {
        /// 쿼터 하위 명령.
        #[command(subcommand)]
        command: QuotaCommand,
    },
    /// 음악 라이브러리 동기화(Spotify ↔ YouTube Music).
    #[command(
        help_template = "{about-with-newline}\n사용법: {usage}\n\n명령:\n{subcommands}\n\n옵션:\n{options}"
    )]
    Music {
        /// 음악 동기화 하위 명령.
        #[command(subcommand)]
        command: MusicCommand,
    },
    /// 저장한 API 데이터를 삭제합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Purge {
        /// 토큰 파일도 삭제합니다.
        #[arg(long)]
        tokens: bool,
        /// 확인 없이 삭제합니다.
        #[arg(long)]
        yes: bool,
    },
}

/// 인증 하위 명령.
#[derive(Debug, Subcommand)]
#[command(
    help_template = "{about-with-newline}\n사용법: {usage}\n\n명령:\n{subcommands}\n\n옵션:\n{options}"
)]
pub enum AuthCommand {
    /// 계정으로 로그인합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Login {
        /// 로그인할 계정: source(원본) 또는 target(대상).
        #[arg(long, value_enum, hide_possible_values = true)]
        account: Account,
        /// OAuth 클라이언트 설정 파일 경로.
        #[arg(long)]
        client_secret: Option<PathBuf>,
        /// 로그인 화면에서 미리 채울 이메일.
        #[arg(long)]
        login_hint: Option<String>,
        /// 브라우저를 열지 않고 주소만 출력합니다.
        #[arg(long)]
        no_browser: bool,
    },
    /// 인증 상태를 출력합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Status {
        /// JSON으로 출력합니다.
        #[arg(long)]
        json: bool,
    },
    /// 저장된 토큰을 삭제합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Logout {
        /// 로그아웃할 계정: source(원본) 또는 target(대상).
        #[arg(long, value_enum, hide_possible_values = true)]
        account: Account,
    },
}

/// 브라우저 하위 명령.
#[derive(Debug, Subcommand)]
#[command(
    help_template = "{about-with-newline}\n사용법: {usage}\n\n명령:\n{subcommands}\n\n옵션:\n{options}"
)]
pub enum BrowserCommand {
    /// DevTools에 연결해 로그인한 채널을 확인합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Check {
        /// Chrome DevTools 포트.
        #[arg(long, default_value_t = 9222)]
        port: u16,
        /// 기대하는 채널 ID(지정하면 불일치 시 중단).
        #[arg(long)]
        expect_channel: Option<String>,
    },
    /// 두 브라우저 세션을 비교해 빠진 좋아요·구독만 반영합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Reconcile {
        /// 원본 계정 Chrome DevTools 포트. 생략하면 저장된 계획의 원본 스냅샷을 쓴다.
        #[arg(long)]
        source_port: Option<u16>,
        /// 대상 계정 Chrome DevTools 포트.
        #[arg(long, default_value_t = 9222)]
        target_port: u16,
        /// 비교할 유형(쉼표 구분): likes, subscriptions.
        #[arg(
            long,
            value_enum,
            value_delimiter = ',',
            default_value = "likes,subscriptions",
            hide_possible_values = true
        )]
        types: Vec<ReconcileType>,
        /// 유형별 최대 추가 개수.
        #[arg(long)]
        limit: Option<usize>,
        /// 액션 사이 최소 대기(ms).
        #[arg(long, default_value_t = 3_000)]
        delay_ms: u64,
        /// 최소 대기에 더할 무작위 폭(ms).
        #[arg(long, default_value_t = 1_500)]
        jitter_ms: u64,
        /// 실제 쓰기 없이 차이만 확인합니다.
        #[arg(long)]
        dry_run: bool,
        /// 확인 없이 실행합니다.
        #[arg(long)]
        yes: bool,
        /// 쓰기 방식: cdp 또는 api.
        #[arg(long, value_enum, default_value = "cdp", hide_possible_values = true)]
        via: ReconcileVia,
        /// API 모드에서 오늘 사용할 쿼터 예산(units).
        #[arg(long)]
        budget: Option<u64>,
        /// 브라우저 채널 확인을 생략합니다(권장하지 않음).
        #[arg(long)]
        skip_account_check: bool,
    },
    /// 원본 재생목록 중 대상에 없는 제목만 복제합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Playlists {
        /// 대상 계정 Chrome DevTools 포트.
        #[arg(long, default_value_t = 9222)]
        port: u16,
        /// 액션 사이 최소 대기(ms).
        #[arg(long, default_value_t = 3_000)]
        delay_ms: u64,
        /// 최소 대기에 더할 무작위 폭(ms).
        #[arg(long, default_value_t = 1_500)]
        jitter_ms: u64,
        /// 실제 쓰기 없이 예정만 출력합니다.
        #[arg(long)]
        dry_run: bool,
        /// 확인 없이 실행합니다.
        #[arg(long)]
        yes: bool,
        /// 브라우저 채널 확인을 생략합니다(권장하지 않음).
        #[arg(long)]
        skip_account_check: bool,
    },
    /// Takeout 시청기록을 대상 계정의 비공개 재생목록으로 재현합니다(CDP).
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    History {
        /// 대상 계정 Chrome DevTools 포트.
        #[arg(long, default_value_t = 9222)]
        port: u16,
        /// 재생목록 이름.
        #[arg(long, default_value = history::DEFAULT_PLAYLIST_NAME)]
        name: String,
        /// 최대 항목 수.
        #[arg(long)]
        limit: Option<usize>,
        /// 액션 사이 최소 대기(ms).
        #[arg(long, default_value_t = 3_000)]
        delay_ms: u64,
        /// 최소 대기에 더할 무작위 폭(ms).
        #[arg(long, default_value_t = 1_500)]
        jitter_ms: u64,
        /// 실제 쓰기 없이 예정만 출력합니다.
        #[arg(long)]
        dry_run: bool,
        /// 확인 없이 실행합니다.
        #[arg(long)]
        yes: bool,
        /// 브라우저 채널 확인을 생략합니다(권장하지 않음).
        #[arg(long)]
        skip_account_check: bool,
    },
    /// Watch Later(나중에 볼 동영상)를 브라우저 세션으로 내보내고 동기화합니다.
    #[command(
        help_template = "{about-with-newline}\n사용법: {usage}\n\n명령:\n{subcommands}\n\n옵션:\n{options}"
    )]
    WatchLater {
        /// Watch Later 하위 명령.
        #[command(subcommand)]
        command: WatchLaterCommand,
    },
    /// 저장된 계획을 브라우저 세션으로 실행합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Sync {
        /// 실행할 데이터 유형: subscriptions, playlists, likes, all.
        #[arg(value_enum, hide_possible_values = true)]
        kind: PushKind,
        /// 대상 계정 Chrome DevTools 포트.
        #[arg(long, default_value_t = 9222)]
        port: u16,
        /// 데이터 유형별 최대 액션 수.
        #[arg(long)]
        limit: Option<usize>,
        /// 액션 사이 최소 대기(ms).
        #[arg(long, default_value_t = 3_000)]
        delay_ms: u64,
        /// 최소 대기에 더할 무작위 폭(ms). 0이면 고정 간격.
        #[arg(long, default_value_t = 1_500)]
        jitter_ms: u64,
        /// 실제 쓰기 없이 예정만 출력합니다.
        #[arg(long)]
        dry_run: bool,
        /// 확인 없이 실행합니다.
        #[arg(long)]
        yes: bool,
        /// 브라우저 채널 확인을 생략합니다(권장하지 않음).
        #[arg(long)]
        skip_account_check: bool,
    },
}

/// 조정 시 쓰기 경로.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReconcileVia {
    /// 브라우저 세션(CDP)으로 쓴다.
    Cdp,
    /// YouTube Data API로 쓴다(쿼터 사용).
    Api,
}

/// 브라우저 비교 대상 유형.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReconcileType {
    /// 좋아요.
    Likes,
    /// 구독.
    Subscriptions,
}

/// Watch Later 하위 명령.
#[derive(Debug, Subcommand)]
#[command(
    help_template = "{about-with-newline}\n사용법: {usage}\n\n명령:\n{subcommands}\n\n옵션:\n{options}"
)]
pub enum WatchLaterCommand {
    /// 원본 계정의 Watch Later를 파일로 내보냅니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Export {
        /// 원본 계정 Chrome DevTools 포트.
        #[arg(long, default_value_t = 9223)]
        port: u16,
        /// 저장 경로(기본: data/watch-later.json).
        #[arg(long)]
        out: Option<PathBuf>,
        /// 기대하는 채널 ID(기본: 계획의 원본 채널).
        #[arg(long)]
        expect_channel: Option<String>,
    },
    /// 내보낸 목록을 대상 계정의 Watch Later에 반영합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Sync {
        /// 대상 계정 Chrome DevTools 포트.
        #[arg(long, default_value_t = 9222)]
        port: u16,
        /// 최대 추가 개수.
        #[arg(long)]
        limit: Option<usize>,
        /// 액션 사이 최소 대기(ms).
        #[arg(long, default_value_t = 3_000)]
        delay_ms: u64,
        /// 최소 대기에 더할 무작위 폭(ms).
        #[arg(long, default_value_t = 1_500)]
        jitter_ms: u64,
        /// 실제 쓰기 없이 차이만 확인합니다.
        #[arg(long)]
        dry_run: bool,
        /// 확인 없이 실행합니다.
        #[arg(long)]
        yes: bool,
        /// 대상에만 있는 항목을 삭제합니다(원본과 동일하게 맞춤).
        #[arg(long)]
        prune: bool,
        /// 브라우저 채널 확인을 생략합니다(권장하지 않음).
        #[arg(long)]
        skip_account_check: bool,
    },
}

/// 쿼터 하위 명령.
#[derive(Debug, Subcommand)]
#[command(
    help_template = "{about-with-newline}\n사용법: {usage}\n\n명령:\n{subcommands}\n\n옵션:\n{options}"
)]
pub enum QuotaCommand {
    /// 오늘 장부와 남은 쓰기 수를 보여줍니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Show {
        /// JSON으로 출력합니다.
        #[arg(long)]
        json: bool,
    },
    /// Google 콘솔에서 확인한 사용량으로 장부를 맞춥니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Sync {
        /// 콘솔에 표시된 오늘 사용량(units).
        #[arg(long)]
        used: u64,
        /// 오늘 예산(units). 생략하면 장부 값 또는 9500.
        #[arg(long)]
        budget: Option<u64>,
        /// 쓰기 단가(units). 콘솔 사용량과 계산이 어긋날 때 지정합니다.
        #[arg(long)]
        write_cost: Option<u64>,
    },
}

/// 시청기록 하위 명령.
#[derive(Debug, Subcommand)]
#[command(
    help_template = "{about-with-newline}\n사용법: {usage}\n\n명령:\n{subcommands}\n\n옵션:\n{options}"
)]
pub enum HistoryCommand {
    /// Takeout에서 시청기록을 가져옵니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Import {
        /// Takeout 디렉터리 또는 zip 경로.
        #[arg(long)]
        takeout: PathBuf,
    },
    /// 시청기록 통계를 출력합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Report {
        /// 상위 채널/영상 개수.
        #[arg(long, default_value_t = 20)]
        top: usize,
        /// 출력 형식: markdown 또는 json.
        #[arg(
            long,
            value_enum,
            default_value = "markdown",
            hide_possible_values = true
        )]
        format: ReportFormat,
        /// 파일로 저장할 경로.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// 시청기록을 비공개 플레이리스트로 재현합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Playlist {
        /// 플레이리스트 이름.
        #[arg(long, default_value = history::DEFAULT_PLAYLIST_NAME)]
        name: String,
        /// 최대 항목 수.
        #[arg(long)]
        limit: Option<usize>,
        /// 오늘 사용할 쿼터 예산(units). 기본: 장부 값 또는 9500.
        #[arg(long)]
        budget: Option<u64>,
        /// 실제 쓰기 없이 예상만 출력합니다.
        #[arg(long)]
        dry_run: bool,
        /// 확인 없이 실행합니다.
        #[arg(long)]
        yes: bool,
        /// 쓰기 요청 사이 지연(ms).
        #[arg(long, default_value_t = DEFAULT_DELAY_MS)]
        delay_ms: u64,
    },
}

/// 리포트 출력 형식.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReportFormat {
    /// Markdown.
    Markdown,
    /// JSON.
    Json,
}

/// 명령을 실행하고 종료 코드를 돌려준다.
pub async fn run(cli: Cli) -> i32 {
    match dispatch(cli).await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("오류: {error}");
            error.exit_code()
        }
    }
}

async fn dispatch(cli: Cli) -> Result<i32, AppError> {
    let paths = Paths::discover()?;
    let write_cost = cli.write_cost;
    match cli.command {
        Command::Auth { command } => auth_command(&paths, command).await,
        Command::Plan {
            types,
            refresh,
            json,
        } => plan_command(&paths, &types, refresh, json, write_cost).await,
        Command::Push {
            kind,
            limit,
            budget,
            delay_ms,
            yes,
        } => push_command(&paths, kind, limit, budget, delay_ms, yes, write_cost).await,
        Command::Migrate {
            limit,
            budget,
            delay_ms,
            refresh,
            yes,
        } => migrate_command(&paths, limit, budget, delay_ms, refresh, yes, write_cost).await,
        Command::Status { json } => status_command(&paths, json, write_cost).await,
        Command::Browser { command } => browser_command(&paths, command, write_cost).await,
        Command::Quota { command } => quota_command(&paths, command, write_cost).await,
        Command::History { command } => history_command(&paths, command, write_cost).await,
        Command::Music { command } => music_command(&paths, command, write_cost).await,
        Command::Purge { tokens, yes } => purge_command(&paths, tokens, yes),
    }
}

fn build_api(paths: &Paths, account: Account) -> Result<Box<dyn YouTubeApi>, AppError> {
    let tokens = auth::resolve_token_source(paths, account)?;
    let client = HttpYouTube::new(base_from_env(), Arc::from(tokens))?;
    Ok(Box::new(client))
}

async fn auth_command(paths: &Paths, command: AuthCommand) -> Result<i32, AppError> {
    match command {
        AuthCommand::Login {
            account,
            client_secret,
            login_hint,
            no_browser,
        } => {
            let config_path = client_secret.unwrap_or_else(|| paths.client_secret());
            let config = OAuthConfig::load(&config_path)?;
            paths.ensure_layout()?;
            let store = FileTokenStore::new(paths.clone());
            let probe = ChannelProbe::new()?;
            let options = LoginOptions {
                no_browser,
                login_hint,
            };
            let outcome: LoginOutcome =
                auth::login(account, &config, &store, &options, &probe).await?;
            println!(
                "{} 계정 로그인 완료: {} ({})",
                account.label(),
                outcome.channel_title,
                outcome.channel_id
            );
            eprintln!("토큰을 저장했습니다: {}", outcome.token_path);
            Ok(0)
        }
        AuthCommand::Status { json } => {
            let report = auth::status(paths)?;
            if json {
                let value = serde_json::to_string_pretty(&report.to_json())
                    .map_err(|err| AppError::json("상태를 직렬화할 수 없습니다", err))?;
                println!("{value}");
            } else {
                for account in [Account::Source, Account::Target] {
                    let status = report.get(account);
                    if status.logged_in {
                        println!(
                            "{}: 로그인됨 · {} ({}) · refresh token {} · 토큰 파일 {}",
                            account.label(),
                            status.channel_title.as_deref().unwrap_or("-"),
                            status.channel_id.as_deref().unwrap_or("-"),
                            if status.has_refresh_token {
                                "있음"
                            } else {
                                "없음"
                            },
                            status.token_path
                        );
                    } else {
                        println!(
                            "{}: 로그인 안 됨 · `stk auth login --account {}`로 로그인하세요",
                            account.label(),
                            account
                        );
                    }
                }
            }
            Ok(0)
        }
        AuthCommand::Logout { account } => {
            if auth::logout(paths, account)? {
                println!("{} 계정 토큰을 삭제했습니다.", account.label());
            } else {
                println!("{} 계정에 저장된 토큰이 없습니다.", account.label());
            }
            Ok(0)
        }
    }
}

async fn plan_command(
    paths: &Paths,
    types: &[DataType],
    refresh: bool,
    json: bool,
    write_cost: Option<u64>,
) -> Result<i32, AppError> {
    if types.is_empty() {
        return Err(AppError::Usage(
            "--types에는 subscriptions, playlists, likes 중 하나 이상을 지정해야 합니다."
                .to_string(),
        ));
    }
    let _lock = DataLock::acquire(paths)?;
    let now = Utc::now();

    let source_api = build_api(paths, Account::Source)?;
    let snapshot =
        load_or_collect_snapshot(paths, source_api.as_ref(), Account::Source, now, refresh).await?;

    let target_api = build_api(paths, Account::Target)?;
    let target = fetch_target_state(target_api.as_ref(), &snapshot.playlists).await?;
    let plan = build_plan(&snapshot, &target, types, now)?;
    save_plan(paths, &plan)?;

    let (budget, write_cost) = quota_context(paths, None, write_cost, now);
    let summary = summary_json(&plan, budget, write_cost);
    if json {
        let text = serde_json::to_string_pretty(&summary)
            .map_err(|err| AppError::json("계획 요약을 직렬화할 수 없습니다", err))?;
        println!("{text}");
    } else {
        print!("{}", render_plan_summary(&summary));
        eprintln!("계획을 저장했습니다: {}", paths.plan().display());
    }
    Ok(0)
}

fn field(value: &Value, path: &[&str]) -> String {
    let mut current = value;
    for key in path {
        current = &current[*key];
    }
    current
        .as_u64()
        .map(|number| number.to_string())
        .or_else(|| current.as_str().map(str::to_string))
        .unwrap_or_else(|| "-".to_string())
}

/// 사람이 읽는 계획 요약.
pub fn render_plan_summary(summary: &Value) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "원본 채널: {} ({})\n",
        field(summary, &["source", "channel_title"]),
        field(summary, &["source", "channel_id"])
    ));
    out.push_str(&format!(
        "대상 채널: {} ({})\n",
        field(summary, &["target", "channel_title"]),
        field(summary, &["target", "channel_id"])
    ));
    out.push_str(&format!(
        "구독: 원본 {} · 대상 기존 {} · 추가 {}\n",
        field(summary, &["subscriptions", "source"]),
        field(summary, &["subscriptions", "target_existing"]),
        field(summary, &["subscriptions", "to_add"])
    ));
    out.push_str(&format!(
        "플레이리스트: 원본 {} · 생성 {} · 항목 추가 {} · 건너뜀 {} · 잘림 {}\n",
        field(summary, &["playlists", "source"]),
        field(summary, &["playlists", "to_create"]),
        field(summary, &["playlists", "items_to_add"]),
        field(summary, &["playlists", "items_skipped"]),
        field(summary, &["playlists", "items_truncated"])
    ));
    out.push_str(&format!(
        "좋아요: 원본 {} · 대상 기존 {} · 추가 {} (최근 1,000개까지만 조회)\n",
        field(summary, &["likes", "source"]),
        field(summary, &["likes", "target_existing"]),
        field(summary, &["likes", "to_add"])
    ));
    out.push_str(&format!(
        "쿼터: 쓰기 {}건 · 예상 {} units · 예상 {}일\n",
        field(summary, &["quota", "write_actions"]),
        field(summary, &["quota", "estimated_units"]),
        field(summary, &["quota", "estimated_days"])
    ));
    out
}

fn confirm(prompt: &str, yes: bool) -> Result<bool, AppError> {
    if yes {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        return Err(AppError::Usage(
            "확인이 필요하지만 표준 입력이 TTY가 아닙니다. --yes를 붙여 다시 실행하세요."
                .to_string(),
        ));
    }
    eprintln!("{prompt}\n계속하려면 yes를 입력하세요:");
    let mut input = String::new();
    std::io::stdin()
        .read_line(&mut input)
        .map_err(|err| AppError::io("표준 입력을 읽을 수 없습니다", err))?;
    Ok(input.trim() == "yes")
}

async fn push_command(
    paths: &Paths,
    kind: PushKind,
    limit: Option<usize>,
    budget: Option<u64>,
    delay_ms: u64,
    yes: bool,
    write_cost: Option<u64>,
) -> Result<i32, AppError> {
    let _lock = DataLock::acquire(paths)?;
    let now = Utc::now();
    let types = kind.data_types();
    let (budget, write_cost) = quota_context(paths, budget, write_cost, now);

    let source_api = build_api(paths, Account::Source)?;
    let snapshot = match load_plan(paths, now)? {
        Some(plan) if is_snapshot_fresh(&plan.source, now) => plan.source,
        _ => {
            let snapshot = fetch_snapshot(source_api.as_ref(), Account::Source, now).await?;
            save_snapshot(paths, &snapshot)?;
            snapshot
        }
    };

    let target_api = build_api(paths, Account::Target)?;
    let target = fetch_target_state(target_api.as_ref(), &snapshot.playlists).await?;
    let plan = build_plan(&snapshot, &target, &types, now)?;

    if plan.actions.is_empty() {
        println!("이미 완료되었습니다. 실행할 작업이 없습니다.");
        return Ok(0);
    }

    let quota = estimate_quota(&plan, budget, write_cost);
    let prompt = format!(
        "쓰기 {}건, 예상 쿼터 {}/{} units입니다.",
        quota.write_actions, quota.estimated_units, budget
    );
    if !confirm(&prompt, yes)? {
        eprintln!("취소했습니다.");
        return Ok(0);
    }

    let orders = expected_orders(&plan.source.playlists);
    run_plan(
        paths,
        target_api.as_ref(),
        &plan.actions,
        plan.playlist_targets.clone(),
        orders,
        ExecOptions {
            limit,
            delay: Duration::from_millis(delay_ms),
            verify_order: true,
            write_cost,
        },
        budget,
        now,
    )
    .await
}

/// 쿼터 장부와 플래그에서 예산·단가를 결정한다.
fn quota_context(
    paths: &Paths,
    budget: Option<u64>,
    write_cost: Option<u64>,
    now: chrono::DateTime<Utc>,
) -> (u64, u64) {
    let snapshot: Option<QuotaSnapshot> = QuotaLedger::peek(paths, now);
    let budget = budget
        .or_else(|| snapshot.map(|item| item.limit))
        .unwrap_or(DEFAULT_BUDGET);
    let write_cost = write_cost
        .or_else(|| snapshot.map(|item| item.write_cost))
        .unwrap_or(WRITE_QUOTA_UNIT);
    (budget, write_cost.max(1))
}

/// 액션 목록을 실행기로 돌리고 결과를 출력한다.
#[allow(clippy::too_many_arguments)]
async fn run_plan(
    paths: &Paths,
    api: &dyn YouTubeApi,
    actions: &[Action],
    targets: HashMap<String, String>,
    expected_orders: HashMap<String, Vec<String>>,
    opts: ExecOptions,
    budget: u64,
    now: chrono::DateTime<Utc>,
) -> Result<i32, AppError> {
    let mut journal = Journal::open(paths, now)?;
    let mut quota_ledger = QuotaLedger::open_with_cost(paths, budget, Some(opts.write_cost), now)?;
    let progress = ProgressReporter::new();
    let mut executor = Executor::new(ExecutorDeps {
        api,
        journal: &mut journal,
        quota: &mut quota_ledger,
        progress: &progress,
        opts,
        targets,
        expected_orders,
    });
    let summary = executor.run(actions, now).await?;
    print!("{}", summary.render());
    if summary.limit_reached() {
        eprintln!("--limit에 도달했습니다. 같은 명령을 다시 실행하면 이어서 진행합니다.");
    } else if summary.skipped_total() > 0 {
        eprintln!("건너뛴 항목은 journal에 기록되어 다시 시도하지 않습니다.");
    }
    Ok(0)
}

fn expected_orders(playlists: &[crate::youtube::Playlist]) -> HashMap<String, Vec<String>> {
    playlists
        .iter()
        .map(|playlist| {
            (
                playlist.id.clone(),
                playlist
                    .items
                    .iter()
                    .map(|item| item.video_id.clone())
                    .collect(),
            )
        })
        .collect()
}

async fn history_command(
    paths: &Paths,
    command: HistoryCommand,
    write_cost: Option<u64>,
) -> Result<i32, AppError> {
    match command {
        HistoryCommand::Import { takeout } => {
            let file = history::import(paths, &takeout, Utc::now())?;
            let report = history::build_report(&file.entries, 0);
            println!(
                "시청기록 {}건을 가져왔습니다: 원본 {}, 고유 영상 {}, 파싱 실패 {}, 광고 {}",
                report.total_events,
                file.source_file,
                report.unique_videos,
                report.unparsed_events,
                report.ad_events
            );
            eprintln!("저장 위치: {}", paths.history().display());
            Ok(0)
        }
        HistoryCommand::Report { top, format, out } => {
            let file: HistoryFile = history::load(paths)?;
            let report = history::build_report(&file.entries, top);
            let (payload, label) = match format {
                ReportFormat::Markdown => (report.to_markdown(), "Markdown"),
                ReportFormat::Json => {
                    let text = serde_json::to_string_pretty(&report.to_json())
                        .map_err(|err| AppError::json("리포트를 직렬화할 수 없습니다", err))?;
                    (text, "JSON")
                }
            };
            match out {
                Some(path) => {
                    if let Some(parent) = path
                        .parent()
                        .filter(|parent| !parent.as_os_str().is_empty())
                    {
                        std::fs::create_dir_all(parent).map_err(|err| {
                            AppError::io(
                                format!("디렉터리를 만들 수 없습니다: {}", parent.display()),
                                err,
                            )
                        })?;
                    }
                    std::fs::write(&path, payload).map_err(|err| {
                        AppError::io(format!("리포트를 쓸 수 없습니다: {}", path.display()), err)
                    })?;
                    eprintln!("{label} 리포트를 저장했습니다: {}", path.display());
                }
                None => println!("{payload}"),
            }
            Ok(0)
        }
        HistoryCommand::Playlist {
            name,
            limit,
            budget,
            dry_run,
            yes,
            delay_ms,
        } => {
            let _lock = DataLock::acquire(paths)?;
            let now = Utc::now();
            let (budget, write_cost) = quota_context(paths, budget, write_cost, now);
            let file = history::load(paths)?;
            let target_api = build_api(paths, Account::Target)?;
            let target = fetch_target_state(target_api.as_ref(), &[]).await?;
            let plan = history::plan_history_playlist(&file, &target, &name, limit)?;

            if dry_run {
                println!(
                    "플레이리스트 '{}': 항목 {}건, 생성 {}, 기존 건너뜀 {}, 잘림 {}",
                    plan.playlist_title,
                    plan.video_ids.len(),
                    if plan.existing_playlist_id.is_some() {
                        "없음(기존 재사용)"
                    } else {
                        "1건"
                    },
                    plan.skipped_existing,
                    plan.truncated
                );
                println!(
                    "예상 쿼터: {} units (쓰기 {}건, 단가 {})",
                    plan.actions.len() as u64 * write_cost,
                    plan.actions.len(),
                    write_cost
                );
                return Ok(0);
            }

            let estimate = plan.actions.len() as u64 * write_cost;
            let prompt = format!(
                "플레이리스트 '{}'에 항목 {}건을 추가합니다. 예상 쿼터 {estimate}/{budget} units.",
                plan.playlist_title,
                plan.video_ids.len()
            );
            if !confirm(&prompt, yes)? {
                eprintln!("취소했습니다.");
                return Ok(0);
            }

            let mut targets = HashMap::new();
            if let Some(existing) = &plan.existing_playlist_id {
                targets.insert(history::HISTORY_PLAYLIST_ID.to_string(), existing.clone());
            }
            let mut orders = HashMap::new();
            orders.insert(
                history::HISTORY_PLAYLIST_ID.to_string(),
                plan.video_ids.clone(),
            );

            run_plan(
                paths,
                target_api.as_ref(),
                &plan.actions,
                targets,
                orders,
                ExecOptions {
                    limit: None,
                    delay: Duration::from_millis(delay_ms),
                    verify_order: true,
                    write_cost,
                },
                budget,
                now,
            )
            .await?;
            println!(
                "플레이리스트 '{}' 처리 완료 (계획 항목 {}건)",
                plan.playlist_title,
                plan.video_ids.len()
            );
            Ok(0)
        }
    }
}

async fn watch_later_command(paths: &Paths, command: WatchLaterCommand) -> Result<i32, AppError> {
    let now = Utc::now();
    match command {
        WatchLaterCommand::Export {
            port,
            out,
            expect_channel,
        } => {
            let plan_channel = load_plan(paths, now)?.map(|plan| plan.source.channel.id);
            let expected = expect_channel.or(plan_channel).unwrap_or_default();
            let mut cdp = CdpClient::attach(port)
                .await
                .map_err(|error| AppError::Config(format!("{error} — {}", error.hint())))?;
            let account = verify_account(&mut cdp, &expected).await?;
            let items = read_watch_later(&mut cdp, 50).await?;
            cdp.close().await;

            let file = WatchLaterFile {
                exported_at: now,
                channel_id: account["channel_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                items,
            };
            let path = out.unwrap_or_else(|| paths.watch_later());
            let payload = serde_json::to_vec_pretty(&file)
                .map_err(|error| AppError::json("Watch Later를 직렬화할 수 없습니다", error))?;
            if let Some(parent) = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                std::fs::create_dir_all(parent).map_err(|error| {
                    AppError::io(
                        format!("디렉터리를 만들 수 없습니다: {}", parent.display()),
                        error,
                    )
                })?;
            }
            std::fs::write(&path, payload).map_err(|error| {
                AppError::io(
                    format!("Watch Later를 쓸 수 없습니다: {}", path.display()),
                    error,
                )
            })?;
            println!(
                "Watch Later {}건을 내보냈습니다: 채널 {}",
                file.items.len(),
                file.channel_id
            );
            eprintln!("저장 위치: {}", path.display());
            Ok(0)
        }
        WatchLaterCommand::Sync {
            port,
            limit,
            delay_ms,
            jitter_ms,
            dry_run,
            yes,
            prune,
            skip_account_check,
        } => {
            let path = paths.watch_later();
            let raw = std::fs::read_to_string(&path).map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    AppError::Usage(
                        "Watch Later 내보내기 파일이 없습니다. `stk browser watch-later export --port <원본 포트>`를 먼저 실행하세요."
                            .to_string(),
                    )
                } else {
                    AppError::io(
                        format!("Watch Later 파일을 읽을 수 없습니다: {}", path.display()),
                        error,
                    )
                }
            })?;
            let file: WatchLaterFile = serde_json::from_str(&raw).map_err(|error| {
                AppError::json(
                    format!("Watch Later 파일을 해석할 수 없습니다: {}", path.display()),
                    error,
                )
            })?;
            let opts = BrowserSyncOptions {
                delay: Duration::from_millis(delay_ms),
                jitter: Duration::from_millis(jitter_ms),
                retry_base: Duration::from_secs(5),
                limit,
            };

            let mut cdp = CdpClient::attach(port)
                .await
                .map_err(|error| AppError::Config(format!("{error} — {}", error.hint())))?;
            if !skip_account_check {
                let expected = load_plan(paths, now)?
                    .map(|plan| plan.target.channel.id)
                    .unwrap_or_default();
                verify_account(&mut cdp, &expected).await?;
            }

            let target = read_watch_later(&mut cdp, 50).await?;
            let target_ids: std::collections::HashSet<String> =
                target.iter().map(|item| item.video_id.clone()).collect();
            let source_ids: std::collections::HashSet<String> = file
                .items
                .iter()
                .map(|item| item.video_id.clone())
                .collect();
            let to_add = plan_watch_later(&file.items, &target_ids, limit);
            let to_remove = if prune {
                target
                    .iter()
                    .filter(|item| !source_ids.contains(&item.video_id))
                    .count()
            } else {
                0
            };

            if dry_run {
                cdp.close().await;
                println!(
                    "Watch Later 차이: 원본 {} · 대상 {} · 추가 {} · 삭제 {}",
                    file.items.len(),
                    target.len(),
                    to_add.len(),
                    to_remove
                );
                for item in to_add.iter().take(5) {
                    println!("+ {}", item.video_id);
                }
                return Ok(0);
            }

            let prompt = format!(
                "Watch Later에 {}건 추가{}. 대상 계정 상태가 바뀝니다.",
                to_add.len(),
                if prune {
                    format!(", {}건 삭제", to_remove)
                } else {
                    String::new()
                }
            );
            if !confirm(&prompt, yes)? {
                cdp.close().await;
                eprintln!("취소했습니다.");
                return Ok(0);
            }

            let mut journal = Journal::open(paths, now)?;
            let report =
                sync_watch_later(&mut cdp, &file.items, &mut journal, &opts, prune, now).await?;
            cdp.close().await;
            print!("{}", report.render());
            Ok(0)
        }
    }
}

async fn browser_command(
    paths: &Paths,
    command: BrowserCommand,
    write_cost_flag: Option<u64>,
) -> Result<i32, AppError> {
    match command {
        BrowserCommand::Check {
            port,
            expect_channel,
        } => {
            let mut cdp = CdpClient::attach(port)
                .await
                .map_err(|error| AppError::Config(format!("{error} — {}", error.hint())))?;
            let account = verify_account(&mut cdp, expect_channel.as_deref().unwrap_or("")).await?;
            cdp.close().await;
            println!(
                "브라우저 확인: 채널 {} · 로그인됨 · 세션 {}",
                account["channel_id"].as_str().unwrap_or("-"),
                account["session_index"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| account["session_index"]
                        .as_u64()
                        .map(|value| value.to_string()))
                    .unwrap_or_else(|| "-".to_string())
            );
            Ok(0)
        }
        BrowserCommand::Reconcile {
            source_port,
            target_port,
            types,
            limit,
            delay_ms,
            jitter_ms,
            dry_run,
            yes,
            via,
            budget,
            skip_account_check,
        } => {
            let now = Utc::now();
            let plan = load_plan(paths, now)?;
            let opts = BrowserSyncOptions {
                delay: Duration::from_millis(delay_ms),
                jitter: Duration::from_millis(jitter_ms),
                retry_base: Duration::from_secs(5),
                limit,
            };

            let want_likes = types.contains(&ReconcileType::Likes);
            let want_subs = types.contains(&ReconcileType::Subscriptions);
            let (source_likes, source_subs) = match source_port {
                Some(port) => {
                    let mut source_cdp = CdpClient::attach(port)
                        .await
                        .map_err(|error| AppError::Config(format!("{error} — {}", error.hint())))?;
                    if !skip_account_check {
                        let expected = plan
                            .as_ref()
                            .map(|plan| plan.source.channel.id.clone())
                            .unwrap_or_default();
                        verify_account(&mut source_cdp, &expected).await?;
                    }
                    let likes = if want_likes {
                        Some(
                            read_liked_videos(&mut source_cdp, 50)
                                .await?
                                .into_iter()
                                .map(|item| item.video_id)
                                .collect::<Vec<_>>(),
                        )
                    } else {
                        None
                    };
                    let subs = if want_subs {
                        Some(
                            read_subscriptions(&mut source_cdp, 50)
                                .await?
                                .into_iter()
                                .map(|item| item.video_id)
                                .collect::<Vec<_>>(),
                        )
                    } else {
                        None
                    };
                    source_cdp.close().await;
                    (likes, subs)
                }
                None => {
                    let Some(snapshot) = plan.as_ref().map(|plan| &plan.source) else {
                        return Err(AppError::Usage(
                            "--source-port를 생략하려면 저장된 계획이 필요합니다. `stk plan --refresh`를 먼저 실행하세요."
                                .to_string(),
                        ));
                    };
                    let likes = want_likes.then(|| {
                        snapshot
                            .likes
                            .iter()
                            .map(|item| item.video_id.clone())
                            .collect::<Vec<_>>()
                    });
                    let subs = want_subs.then(|| {
                        snapshot
                            .subscriptions
                            .iter()
                            .map(|item| item.channel_id.clone())
                            .collect::<Vec<_>>()
                    });
                    (likes, subs)
                }
            };

            let mut target_cdp = CdpClient::attach(target_port)
                .await
                .map_err(|error| AppError::Config(format!("{error} — {}", error.hint())))?;
            if !skip_account_check {
                let expected = plan
                    .as_ref()
                    .map(|plan| plan.target.channel.id.clone())
                    .unwrap_or_default();
                verify_account(&mut target_cdp, &expected).await?;
            }

            if dry_run {
                let mut lines = Vec::new();
                if let Some(likes) = &source_likes {
                    let target = read_liked_videos(&mut target_cdp, 50).await?;
                    let target_ids: std::collections::HashSet<String> =
                        target.iter().map(|item| item.video_id.clone()).collect();
                    let missing = diff_missing(likes, &target_ids, limit);
                    lines.push(format!(
                        "좋아요: 원본 {} · 대상 {} · 추가 {}",
                        likes.len(),
                        target.len(),
                        missing.len()
                    ));
                }
                if let Some(subs) = &source_subs {
                    let target = read_subscriptions(&mut target_cdp, 50).await?;
                    let target_ids: std::collections::HashSet<String> =
                        target.iter().map(|item| item.video_id.clone()).collect();
                    let missing = diff_missing(subs, &target_ids, limit);
                    lines.push(format!(
                        "구독: 원본 {} · 대상 {} · 추가 {}",
                        subs.len(),
                        target.len(),
                        missing.len()
                    ));
                }
                target_cdp.close().await;
                for line in lines {
                    println!("{line}");
                }
                return Ok(0);
            }

            let total_add = source_likes.as_ref().map(|v| v.len()).unwrap_or(0)
                + source_subs.as_ref().map(|v| v.len()).unwrap_or(0);
            let prompt = format!(
                "브라우저 기준으로 빠진 항목만 반영합니다(원본 좋아요 {}건 · 구독 {}건 기준). 대상 계정 상태가 바뀝니다.",
                source_likes.as_ref().map(|v| v.len()).unwrap_or(0),
                source_subs.as_ref().map(|v| v.len()).unwrap_or(0)
            );
            let _ = total_add;
            if !confirm(&prompt, yes)? {
                target_cdp.close().await;
                eprintln!("취소했습니다.");
                return Ok(0);
            }

            let report = match via {
                ReconcileVia::Cdp => {
                    let mut journal = Journal::open(paths, now)?;
                    let report = reconcile(
                        &mut target_cdp,
                        source_likes.as_deref(),
                        source_subs.as_deref(),
                        &mut journal,
                        &opts,
                        now,
                    )
                    .await?;
                    target_cdp.close().await;
                    report
                }
                ReconcileVia::Api => {
                    let (budget, cost) = quota_context(paths, budget, write_cost_flag, now);
                    let api = build_api(paths, Account::Target)?;
                    let mut quota = QuotaLedger::open_with_cost(paths, budget, Some(cost), now)?;
                    let target_likes: std::collections::HashSet<String> = if want_likes {
                        read_liked_videos(&mut target_cdp, 50)
                            .await?
                            .into_iter()
                            .map(|item| item.video_id)
                            .collect()
                    } else {
                        std::collections::HashSet::new()
                    };
                    let target_subs: std::collections::HashSet<String> = if want_subs {
                        read_subscriptions(&mut target_cdp, 50)
                            .await?
                            .into_iter()
                            .map(|item| item.video_id)
                            .collect()
                    } else {
                        std::collections::HashSet::new()
                    };
                    target_cdp.close().await;
                    let mut journal = Journal::open(paths, now)?;
                    reconcile_via_api(
                        api.as_ref(),
                        &mut quota,
                        source_likes.as_deref(),
                        source_subs.as_deref(),
                        &target_likes,
                        &target_subs,
                        &mut journal,
                        limit,
                        cost,
                        now,
                    )
                    .await?
                }
            };
            print!("{}", report.render());
            Ok(0)
        }
        BrowserCommand::Playlists {
            port,
            delay_ms,
            jitter_ms,
            dry_run,
            yes,
            skip_account_check,
        } => {
            let now = Utc::now();
            let Some(plan) = load_plan(paths, now)? else {
                return Err(AppError::Usage(
                    "저장된 계획이 없습니다. `stk plan --refresh`를 먼저 실행하세요.".to_string(),
                ));
            };
            let opts = BrowserSyncOptions {
                delay: Duration::from_millis(delay_ms),
                jitter: Duration::from_millis(jitter_ms),
                retry_base: Duration::from_secs(5),
                limit: None,
            };
            let mut cdp = CdpClient::attach(port)
                .await
                .map_err(|error| AppError::Config(format!("{error} — {}", error.hint())))?;
            if !skip_account_check {
                verify_account(&mut cdp, &plan.target.channel.id).await?;
            }

            if dry_run {
                let target = read_target_playlists(&mut cdp, 50).await?;
                let existing: std::collections::HashSet<String> =
                    target.into_iter().map(|item| item.title).collect();
                let titles = crate::migrate::plan::display_titles(&plan.source.playlists);
                let mut missing = 0usize;
                let mut items = 0usize;
                for (playlist, (_, title)) in plan.source.playlists.iter().zip(titles) {
                    if existing.contains(&title) {
                        continue;
                    }
                    missing += 1;
                    items += playlist
                        .items
                        .iter()
                        .map(|item| item.video_id.as_str())
                        .collect::<std::collections::HashSet<_>>()
                        .len();
                }
                cdp.close().await;
                println!(
                    "재생목록 복제 예정: 생성 {missing}개 · 항목 {items}건 (대상 보유 {}개)",
                    existing.len()
                );
                return Ok(0);
            }

            let prompt = format!(
                "원본 재생목록 {}개 중 대상에 없는 제목만 생성하고 항목을 추가합니다.",
                plan.source.playlists.len()
            );
            if !confirm(&prompt, yes)? {
                cdp.close().await;
                eprintln!("취소했습니다.");
                return Ok(0);
            }
            let report =
                copy_missing_playlists(&mut cdp, &plan.source.playlists, &opts, now).await?;
            cdp.close().await;
            print!("{}", report.render());
            Ok(0)
        }
        BrowserCommand::History {
            port,
            name,
            limit,
            delay_ms,
            jitter_ms,
            dry_run,
            yes,
            skip_account_check,
        } => {
            let now = Utc::now();
            let file = history::load(paths)?;
            let (videos, truncated) = history::history_video_ids(&file, limit);
            if videos.is_empty() {
                return Err(AppError::Config(
                    "재현할 시청기록이 없습니다. `stk history import --takeout <경로>` 결과를 확인하세요."
                        .to_string(),
                ));
            }
            let opts = BrowserSyncOptions {
                delay: Duration::from_millis(delay_ms),
                jitter: Duration::from_millis(jitter_ms),
                retry_base: Duration::from_secs(5),
                limit: None,
            };
            let mut cdp = CdpClient::attach(port)
                .await
                .map_err(|error| AppError::Config(format!("{error} — {}", error.hint())))?;
            if !skip_account_check {
                let expected = load_plan(paths, now)?
                    .map(|plan| plan.target.channel.id)
                    .unwrap_or_default();
                verify_account(&mut cdp, &expected).await?;
            }

            if dry_run {
                let target = read_target_playlists(&mut cdp, 50).await?;
                let exists = target.iter().find(|item| item.title == name);
                cdp.close().await;
                println!(
                    "시청기록 재현 예정: 항목 {}건{}
대상 재생목록 '{}': {}",
                    videos.len(),
                    if truncated > 0 {
                        format!(" (잘림 {truncated})")
                    } else {
                        String::new()
                    },
                    name,
                    exists
                        .map(|item| format!("이미 있음 ({})", item.video_id))
                        .unwrap_or_else(|| "없음(새로 생성)".to_string())
                );
                return Ok(0);
            }

            let prompt = format!(
                "시청기록 {}건을 비공개 재생목록 '{name}'으로 재현합니다. 대상 계정에 새 재생목록이 생깁니다.",
                videos.len()
            );
            if !confirm(&prompt, yes)? {
                cdp.close().await;
                eprintln!("취소했습니다.");
                return Ok(0);
            }
            let report = copy_history_playlist(
                &mut cdp,
                &videos,
                &name,
                history::HISTORY_DESCRIPTION,
                &opts,
            )
            .await?;
            cdp.close().await;
            print!("{}", report.render());
            if truncated > 0 {
                eprintln!("5,000/--limit 상한으로 {truncated}건을 잘라냈습니다.");
            }
            Ok(0)
        }
        BrowserCommand::WatchLater { command } => watch_later_command(paths, command).await,
        BrowserCommand::Sync {
            kind,
            port,
            limit,
            delay_ms,
            jitter_ms,
            dry_run,
            yes,
            skip_account_check,
        } => {
            let now = Utc::now();
            let Some(plan) = load_plan(paths, now)? else {
                return Err(AppError::Usage(
                    "저장된 계획이 없습니다. `stk plan`을 먼저 실행하세요.".to_string(),
                ));
            };
            let types = kind.data_types();
            let actions: Vec<Action> = plan
                .actions
                .iter()
                .filter(|action| types.contains(&action.kind.data_type()))
                .cloned()
                .collect();

            let pending = {
                let journal = Journal::open(paths, now)?;
                actions
                    .iter()
                    .filter(|action| !journal.is_complete(&action.key))
                    .count()
            };
            if pending == 0 {
                println!("이미 완료되었습니다. 브라우저에서 실행할 작업이 없습니다.");
                return Ok(0);
            }

            if dry_run {
                println!(
                    "브라우저 실행 예정: {pending}건 (유형별 상한 {}, 대기 {}ms)",
                    limit
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "없음".to_string()),
                    delay_ms
                );
                println!("간격: 최소 {delay_ms}ms + 지터 0~{jitter_ms}ms");
                for action in actions.iter().take(10) {
                    println!("- {}", action.key);
                }
                if pending > 10 {
                    println!("- … 외 {}건", pending - 10);
                }
                return Ok(0);
            }

            let prompt = format!(
                "브라우저 세션으로 쓰기 {pending}건을 실행합니다. 대상 계정 상태가 실제로 바뀝니다."
            );
            if !confirm(&prompt, yes)? {
                eprintln!("취소했습니다.");
                return Ok(0);
            }

            let mut cdp = CdpClient::attach(port)
                .await
                .map_err(|error| AppError::Config(format!("{error} — {}", error.hint())))?;
            if !skip_account_check {
                verify_account(&mut cdp, &plan.target.channel.id).await?;
            }

            let mut journal = Journal::open(paths, now)?;
            let mut targets = plan.playlist_targets.clone();
            let opts = BrowserSyncOptions {
                delay: Duration::from_millis(delay_ms),
                jitter: Duration::from_millis(jitter_ms),
                retry_base: Duration::from_secs(5),
                limit,
            };
            let report =
                sync_actions(&mut cdp, &actions, &mut journal, &mut targets, &opts, now).await?;
            cdp.close().await;
            print!("{}", report.render());
            eprintln!("진행률은 `stk status`로 확인하고, 다음 실행은 같은 명령을 반복하면 됩니다.");
            Ok(0)
        }
    }
}

async fn status_command(
    paths: &Paths,
    json: bool,
    write_cost: Option<u64>,
) -> Result<i32, AppError> {
    let now = Utc::now();
    let Some(plan) = load_plan(paths, now)? else {
        return Err(AppError::Usage(
            "저장된 계획이 없습니다. `stk plan` 또는 `stk migrate`를 먼저 실행하세요.".to_string(),
        ));
    };
    let journal = Journal::open(paths, now)?;
    let snapshot = QuotaLedger::peek(paths, now);
    let (budget, write_cost) = quota_context(paths, None, write_cost, now);
    let status = build_status(&plan, &journal, snapshot, write_cost, budget);
    if json {
        let text = serde_json::to_string_pretty(&status)
            .map_err(|err| AppError::json("진행률을 직렬화할 수 없습니다", err))?;
        println!("{text}");
    } else {
        print!("{}", status.render());
        if status.pending_actions > 0 {
            eprintln!(
                "다음 실행: `stk migrate{}` 또는 `stk push <유형>`",
                if status.pending_days > 1 {
                    " (하루 예산 한도까지 자동 진행)"
                } else {
                    ""
                }
            );
        } else {
            eprintln!("이전이 끝났습니다. `stk purge`로 API 데이터를 정리할 수 있습니다.");
        }
    }
    Ok(0)
}

async fn quota_command(
    paths: &Paths,
    command: QuotaCommand,
    write_cost: Option<u64>,
) -> Result<i32, AppError> {
    let now = Utc::now();
    match command {
        QuotaCommand::Show { json } => {
            let snapshot = QuotaLedger::peek(paths, now);
            if json {
                let payload = serde_json::json!({"today": snapshot});
                let text = serde_json::to_string_pretty(&payload)
                    .map_err(|err| AppError::json("쿼터 상태를 직렬화할 수 없습니다", err))?;
                println!("{text}");
            } else {
                match snapshot {
                    Some(snapshot) => {
                        println!("태평양 날짜: {} (오늘)", snapshot.date_pt);
                        println!(
                            "사용/예산: {}/{} units (남은 {})",
                            snapshot.used,
                            snapshot.limit,
                            snapshot.remaining()
                        );
                        println!(
                            "쓰기 단가: {} units → 남은 쓰기 {}건",
                            snapshot.write_cost,
                            snapshot.writes_left()
                        );
                        println!("리셋: 태평양 시간 자정");
                    }
                    None => {
                        let cost = write_cost.unwrap_or(WRITE_QUOTA_UNIT);
                        println!(
                            "오늘 쿼터 장부가 없습니다. 태평양 자정 이후 첫 쓰기에서 자동 초기화됩니다."
                        );
                        println!(
                            "기본 단가 {} units · 기본 예산 {} units → 하루 {}건",
                            cost,
                            DEFAULT_BUDGET,
                            DEFAULT_BUDGET / cost.max(1)
                        );
                    }
                }
            }
            Ok(0)
        }
        QuotaCommand::Sync {
            used,
            budget,
            write_cost: sync_cost,
        } => {
            let (budget, cost) = quota_context(paths, budget, sync_cost.or(write_cost), now);
            let mut ledger = QuotaLedger::open_with_cost(paths, budget, Some(cost), now)?;
            ledger.sync_used(used)?;
            let snapshot = ledger.snapshot();
            println!(
                "쿼터 장부를 맞췄습니다: {}/{} units · 단가 {} units · 남은 쓰기 {}건",
                snapshot.used,
                snapshot.limit,
                snapshot.write_cost,
                snapshot.writes_left()
            );
            Ok(0)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn migrate_command(
    paths: &Paths,
    limit: Option<usize>,
    budget: Option<u64>,
    delay_ms: u64,
    refresh: bool,
    yes: bool,
    write_cost: Option<u64>,
) -> Result<i32, AppError> {
    let _lock = DataLock::acquire(paths)?;
    let now = Utc::now();
    let (budget, write_cost) = quota_context(paths, budget, write_cost, now);
    let types = [
        DataType::Subscriptions,
        DataType::Playlists,
        DataType::Likes,
    ];

    let source_api = build_api(paths, Account::Source)?;
    let snapshot =
        load_or_collect_snapshot(paths, source_api.as_ref(), Account::Source, now, refresh).await?;
    let target_api = build_api(paths, Account::Target)?;
    let target = fetch_target_state(target_api.as_ref(), &snapshot.playlists).await?;
    let plan = build_plan(&snapshot, &target, &types, now)?;
    save_plan(paths, &plan)?;

    if plan.actions.is_empty() {
        println!("이미 완료되었습니다. 실행할 작업이 없습니다.");
        return Ok(0);
    }

    let summary = summary_json(&plan, budget, write_cost);
    print!("{}", render_plan_summary(&summary));
    eprintln!("계획을 저장했습니다: {}", paths.plan().display());

    let estimate = estimate_quota(&plan, budget, write_cost);
    let prompt = format!(
        "쓰기 {}건, 예상 쿼터 {}/{} units입니다.",
        estimate.write_actions, estimate.estimated_units, budget
    );
    if !confirm(&prompt, yes)? {
        eprintln!("취소했습니다.");
        return Ok(0);
    }

    let orders = expected_orders(&plan.source.playlists);
    run_plan(
        paths,
        target_api.as_ref(),
        &plan.actions,
        plan.playlist_targets.clone(),
        orders,
        ExecOptions {
            limit,
            delay: Duration::from_millis(delay_ms),
            verify_order: true,
            write_cost,
        },
        budget,
        now,
    )
    .await
}

fn purge_command(paths: &Paths, tokens: bool, yes: bool) -> Result<i32, AppError> {
    let _lock = DataLock::acquire(paths)?;
    let files = [
        paths.snapshot(),
        paths.history(),
        paths.watch_later(),
        paths.plan(),
        paths.journal(),
        paths.quota(),
    ];
    let existing: Vec<PathBuf> = files.into_iter().filter(|path| path.exists()).collect();
    let music_dir = paths.music_dir();
    let has_music_dir = music_dir.exists();

    if existing.is_empty() && !has_music_dir && !tokens {
        println!("삭제할 API 데이터가 없습니다.");
        return Ok(0);
    }

    let total_targets = existing.len() + usize::from(has_music_dir);
    let prompt = format!(
        "다음 {}개 항목을 삭제합니다{}. 이 작업은 되돌릴 수 없습니다.",
        total_targets,
        if tokens { " (토큰 포함)" } else { "" }
    );
    if !confirm(&prompt, yes)? {
        eprintln!("취소했습니다.");
        return Ok(0);
    }

    for path in &existing {
        std::fs::remove_file(path).map_err(|err| {
            AppError::io(
                format!("파일을 삭제할 수 없습니다: {}", path.display()),
                err,
            )
        })?;
    }
    if has_music_dir {
        match std::fs::remove_dir_all(&music_dir) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(AppError::io(
                    format!(
                        "음악 데이터 디렉터리를 삭제할 수 없습니다: {}",
                        music_dir.display()
                    ),
                    err,
                ));
            }
        }
    }
    if tokens {
        let tokens_dir = paths.tokens_dir();
        match std::fs::remove_dir_all(&tokens_dir) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(AppError::io(
                    format!(
                        "토큰 디렉터리를 삭제할 수 없습니다: {}",
                        tokens_dir.display()
                    ),
                    err,
                ));
            }
        }
    }

    if existing.is_empty() && !has_music_dir {
        println!("삭제한 API 데이터가 없습니다.");
    } else {
        println!("삭제한 파일:");
        for path in &existing {
            println!("- {}", path.display());
        }
        if has_music_dir {
            println!("- {}", music_dir.display());
        }
    }
    if tokens {
        println!("토큰을 삭제했습니다. 다시 사용하려면 로그인하세요.");
    }
    Ok(0)
}

/// 음악 서비스 선택 인자.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MusicServiceArg {
    /// Spotify.
    Spotify,
    /// YouTube Music.
    Ytmusic,
}

impl From<MusicServiceArg> for crate::music::Service {
    fn from(arg: MusicServiceArg) -> Self {
        match arg {
            MusicServiceArg::Spotify => Self::Spotify,
            MusicServiceArg::Ytmusic => Self::YtMusic,
        }
    }
}

/// 음악 라이브러리 동기화 하위 명령.
#[derive(Debug, Subcommand)]
#[command(
    help_template = "{about-with-newline}\n사용법: {usage}\n\n명령:\n{subcommands}\n\n옵션:\n{options}"
)]
pub enum MusicCommand {
    /// Spotify 인증을 관리합니다.
    #[command(
        help_template = "{about-with-newline}\n사용법: {usage}\n\n명령:\n{subcommands}\n\n옵션:\n{options}"
    )]
    Auth {
        /// Spotify 인증 하위 명령.
        #[command(subcommand)]
        command: MusicAuthCommand,
    },
    /// 원본 라이브러리를 읽어 스냅샷을 저장합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Pull {
        /// 읽어 올 원본 서비스.
        #[arg(long, value_enum)]
        from: MusicServiceArg,
        /// Spotify 내보내기 디렉터리 또는 ZIP 파일(지정 시 네트워크 미사용).
        #[arg(long)]
        export: Option<PathBuf>,
        /// YouTube Music 브라우저 디버깅 포트.
        #[arg(long, default_value_t = 9222)]
        port: u16,
        /// 요청 사이 기본 지연(ms).
        #[arg(long, default_value_t = 1_500)]
        delay_ms: u64,
        /// 요청 사이 무작위 지터 상한(ms).
        #[arg(long, default_value_t = 500)]
        jitter_ms: u64,
        /// 요약을 JSON으로 출력합니다.
        #[arg(long)]
        json: bool,
    },
    /// 아직 쌍이 없는 곡의 후보를 검색하고 점수화합니다(계정 쓰기 없음).
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Match {
        /// 매칭 대상 서비스.
        #[arg(long, value_enum)]
        to: MusicServiceArg,
        /// YouTube Music 검색용 브라우저 디버깅 포트.
        #[arg(long, default_value_t = 9222)]
        port: u16,
        /// 외부에서 생성한 검색어·별칭 힌트 JSON 파일.
        #[arg(long)]
        query_hints: Option<PathBuf>,
        /// 이번 실행에서 검색할 최대 곡 수.
        #[arg(long)]
        limit: Option<usize>,
        /// 요청 사이 기본 지연(ms).
        #[arg(long, default_value_t = 1_500)]
        delay_ms: u64,
        /// 요청 사이 무작위 지터 상한(ms).
        #[arg(long, default_value_t = 500)]
        jitter_ms: u64,
        /// 요약을 JSON으로 출력합니다.
        #[arg(long)]
        json: bool,
    },
    /// 검토 대기 항목 조회와 판정 반영.
    #[command(
        help_template = "{about-with-newline}\n사용법: {usage}\n\n명령:\n{subcommands}\n\n옵션:\n{options}"
    )]
    Review {
        /// 검토 하위 명령.
        #[command(subcommand)]
        command: MusicReviewCommand,
    },
    /// 확정 쌍과 대상 상태를 비교해 쓰기 계획을 계산합니다(쓰기 없음).
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Plan {
        /// 대상 서비스.
        #[arg(long, value_enum)]
        to: MusicServiceArg,
        /// 동기화할 유형(쉼표 구분).
        #[arg(
            long,
            value_enum,
            value_delimiter = ',',
            default_value = "likes,playlists"
        )]
        types: Vec<MusicSyncTypeArg>,
        /// 복사할 플레이리스트 ID 또는 제목(반복 지정 가능).
        #[arg(long)]
        playlist: Vec<String>,
        /// YouTube 대상 계정(`source` 또는 `target`).
        #[arg(long, value_enum, default_value = "target")]
        account: Account,
        /// YouTube Music 대상 읽기 백엔드(`browser`는 저장된 YouTube Music 스냅샷 사용).
        #[arg(long, value_enum, default_value = "api")]
        via: MusicBackendArg,
        /// 요약을 JSON으로 출력합니다.
        #[arg(long)]
        json: bool,
    },
    /// 확정된 곡을 대상 계정으로 복사합니다(추가 전용).
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Push {
        /// 대상 서비스.
        #[arg(long, value_enum)]
        to: MusicServiceArg,
        /// 동기화할 유형(쉼표 구분).
        #[arg(
            long,
            value_enum,
            value_delimiter = ',',
            default_value = "likes,playlists"
        )]
        types: Vec<MusicSyncTypeArg>,
        /// 복사할 플레이리스트 ID 또는 제목(반복 지정 가능).
        #[arg(long)]
        playlist: Vec<String>,
        /// 유형별 최대 쓰기 수.
        #[arg(long)]
        limit: Option<usize>,
        /// YouTube 하루 쿼터 예산(units). 기본: 장부 값 또는 9500.
        #[arg(long)]
        budget: Option<u64>,
        /// YouTube 대상 계정(`source` 또는 `target`).
        #[arg(long, value_enum, default_value = "target")]
        account: Account,
        /// YouTube Music 대상 백엔드(`browser`는 CDP 세션으로 쓰고 쿼터를 쓰지 않음).
        #[arg(long, value_enum, default_value = "api")]
        via: MusicBackendArg,
        /// YouTube Music 쓰기용 브라우저 디버깅 포트(`--via browser`).
        #[arg(long, default_value_t = 9222)]
        port: u16,
        /// 쓰기 요청 사이 기본 지연(ms, `--via browser`).
        #[arg(long, default_value_t = 3_000)]
        delay_ms: u64,
        /// 쓰기 요청 지연 지터 상한(ms, `--via browser`).
        #[arg(long, default_value_t = 1_500)]
        jitter_ms: u64,
        /// 쓰기 없이 예상 결과만 출력합니다.
        #[arg(long)]
        dry_run: bool,
        /// 확인 없이 실행합니다.
        #[arg(long)]
        yes: bool,
        /// 결과를 JSON으로 출력합니다.
        #[arg(long)]
        json: bool,
    },
    /// 방향별 매칭·검토·남은 쓰기 상태를 조회합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Status {
        /// JSON으로 출력합니다.
        #[arg(long)]
        json: bool,
    },
}

/// 동기화 유형 선택 인자.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MusicSyncTypeArg {
    /// 좋아요 곡.
    Likes,
    /// 플레이리스트.
    Playlists,
}

impl From<MusicSyncTypeArg> for crate::music::MusicSyncType {
    fn from(arg: MusicSyncTypeArg) -> Self {
        match arg {
            MusicSyncTypeArg::Likes => Self::Likes,
            MusicSyncTypeArg::Playlists => Self::Playlists,
        }
    }
}

/// YouTube Music 대상 백엔드 선택 인자.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MusicBackendArg {
    /// YouTube Data API(OAuth, 쿼터 사용).
    Api,
    /// 브라우저 세션(CDP, 쿼터 미사용).
    Browser,
}

/// Spotify 인증 하위 명령.
#[derive(Debug, Subcommand)]
#[command(
    help_template = "{about-with-newline}\n사용법: {usage}\n\n명령:\n{subcommands}\n\n옵션:\n{options}"
)]
pub enum MusicAuthCommand {
    /// Spotify PKCE 로그인을 수행합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Login {
        /// Spotify 앱 Client ID.
        #[arg(long)]
        client_id: Option<String>,
        /// 브라우저를 자동으로 열지 않고 주소만 출력합니다.
        #[arg(long)]
        no_browser: bool,
    },
    /// Spotify 인증 상태를 확인합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Status {
        /// 상태를 JSON으로 출력합니다.
        #[arg(long)]
        json: bool,
    },
    /// 저장된 Spotify 토큰을 삭제합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Logout,
}

/// 검토 대기 하위 명령.
#[derive(Debug, Subcommand)]
#[command(
    help_template = "{about-with-newline}\n사용법: {usage}\n\n명령:\n{subcommands}\n\n옵션:\n{options}"
)]
pub enum MusicReviewCommand {
    /// 검토 대기 목록을 출력합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    List {
        /// 대상 서비스.
        #[arg(long, value_enum)]
        to: MusicServiceArg,
        /// JSON으로 출력합니다.
        #[arg(long)]
        json: bool,
    },
    /// 외부 판정 JSON 파일을 검증·반영합니다.
    #[command(help_template = "{about-with-newline}\n사용법: {usage}\n\n옵션:\n{options}")]
    Apply {
        /// 판정 파일 경로(`-`이면 표준 입력).
        #[arg(long)]
        file: String,
        /// 결과를 JSON으로 출력합니다.
        #[arg(long)]
        json: bool,
    },
}

fn build_spotify_client(paths: &Paths) -> Result<crate::spotify::HttpSpotifyClient, AppError> {
    let token_source = auth::spotify::resolve_spotify_token_source(paths)?;
    crate::spotify::HttpSpotifyClient::from_env(Arc::from(token_source)).map_err(AppError::from)
}

async fn music_command(
    paths: &Paths,
    command: MusicCommand,
    write_cost: Option<u64>,
) -> Result<i32, AppError> {
    let now = Utc::now();
    match command {
        MusicCommand::Auth { command } => music_auth_command(paths, command).await,
        MusicCommand::Pull {
            from,
            export,
            port,
            delay_ms,
            jitter_ms,
            json,
        } => {
            let _lock = DataLock::acquire(paths)?;
            let from_svc: crate::music::Service = from.into();
            let summary = match from_svc {
                crate::music::Service::Spotify => {
                    if let Some(export_path) = export {
                        crate::music::pull_spotify_from_export(paths, &export_path, now)?
                    } else {
                        let api = build_spotify_client(paths)?;
                        crate::music::pull_spotify_from_api(paths, &api, now).await?
                    }
                }
                crate::music::Service::YtMusic => {
                    if export.is_some() {
                        return Err(AppError::Usage(
                            "--export 옵션은 --from spotify에서만 사용할 수 있습니다.".to_string(),
                        ));
                    }
                    let cdp = CdpClient::attach(port)
                        .await
                        .map_err(|err| AppError::Config(err.to_string()))?;
                    let options = crate::browser::music::YtMusicReadOptions {
                        delay_ms,
                        jitter_ms,
                        ..Default::default()
                    };
                    let mut client = crate::browser::music::CdpYtMusicClient::new(cdp, options);
                    let result =
                        crate::music::pull_ytmusic_from_browser(paths, &mut client, now).await;
                    client.into_inner().close().await;
                    result?
                }
            };
            if json {
                let text = serde_json::to_string_pretty(&summary)
                    .map_err(|err| AppError::json("pull 결과 직렬화 실패", err))?;
                println!("{text}");
            } else {
                println!(
                    "스냅샷 저장({}): 좋아요 {}곡, 플레이리스트 {}개({}곡), 제외 {}개, 건너뛴 플레이리스트 {}개",
                    summary.from,
                    summary.likes,
                    summary.playlists,
                    summary.playlist_items,
                    summary.unsupported,
                    summary.skipped_playlists
                );
            }
            Ok(0)
        }
        MusicCommand::Match {
            to,
            port,
            query_hints,
            limit,
            delay_ms,
            jitter_ms,
            json,
        } => {
            let _lock = DataLock::acquire(paths)?;
            let hints = query_hints
                .as_deref()
                .map(crate::music::load_query_hints)
                .transpose()?;
            let to_svc: crate::music::Service = to.into();
            let summary = match to_svc {
                crate::music::Service::Spotify => {
                    let api = build_spotify_client(paths)?;
                    let mut searcher = crate::music::SpotifySearcher::new(&api);
                    crate::music::match_tracks_with_hints(
                        paths,
                        to_svc,
                        &mut searcher,
                        limit,
                        now,
                        hints.as_ref(),
                    )
                    .await?
                }
                crate::music::Service::YtMusic => {
                    let cdp = CdpClient::attach(port)
                        .await
                        .map_err(|err| AppError::Config(err.to_string()))?;
                    let options = crate::browser::music::YtMusicReadOptions {
                        delay_ms,
                        jitter_ms,
                        ..Default::default()
                    };
                    let mut client = crate::browser::music::CdpYtMusicClient::new(cdp, options);
                    let mut searcher = crate::music::YtMusicSearcher::new(&mut client);
                    let result = crate::music::match_tracks_with_hints(
                        paths,
                        to_svc,
                        &mut searcher,
                        limit,
                        now,
                        hints.as_ref(),
                    )
                    .await;
                    client.into_inner().close().await;
                    result?
                }
            };
            if json {
                let text = serde_json::to_string_pretty(&summary)
                    .map_err(|err| AppError::json("match 결과 직렬화 실패", err))?;
                println!("{text}");
            } else {
                println!(
                    "매칭 완료(→ {}): 검색 {}, 로컬 일치 {}, 자동 확정 {}, 검토 {}, 매칭 없음 {}, 기존 쌍 {}, 남음 {}",
                    summary.to,
                    summary.searched,
                    summary.local_matched,
                    summary.auto_matched,
                    summary.review,
                    summary.unmatched,
                    summary.already_paired,
                    summary.remaining
                );
            }
            Ok(0)
        }
        MusicCommand::Review { command } => match command {
            MusicReviewCommand::List { to, json } => {
                let output = crate::music::review_list(paths, to.into(), now)?;
                if json {
                    let text = serde_json::to_string_pretty(&output)
                        .map_err(|err| AppError::json("검토 목록 직렬화 실패", err))?;
                    println!("{text}");
                } else if output.items.is_empty() {
                    println!("검토 대기 항목이 없습니다.");
                } else {
                    for item in &output.items {
                        println!(
                            "[{}] {} — {} ({}개 후보)",
                            match item.state {
                                crate::music::ReviewState::Review => "검토",
                                crate::music::ReviewState::Unmatched => "없음",
                            },
                            item.source.key,
                            item.source.title,
                            item.candidates.len()
                        );
                    }
                }
                Ok(0)
            }
            MusicReviewCommand::Apply { file, json } => {
                let _lock = DataLock::acquire(paths)?;
                let bytes = if file == "-" {
                    let mut buf = Vec::new();
                    std::io::Read::read_to_end(&mut std::io::stdin(), &mut buf)
                        .map_err(|err| AppError::io("표준 입력을 읽을 수 없습니다", err))?;
                    buf
                } else {
                    std::fs::read(&file).map_err(|err| {
                        AppError::io(format!("판정 파일을 읽을 수 없습니다: {file}"), err)
                    })?
                };
                let result = crate::music::review_apply(paths, &bytes, now)?;
                if json {
                    let text = serde_json::to_string_pretty(&result)
                        .map_err(|err| AppError::json("판정 반영 결과 직렬화 실패", err))?;
                    println!("{text}");
                } else {
                    println!(
                        "판정 반영: 승인 {}, 거절 {}, 거부(오류) {}",
                        result.accepted,
                        result.rejected_count,
                        result.invalid.len()
                    );
                    for bad in &result.invalid {
                        eprintln!("거부({}): {}", bad.source, bad.reason);
                    }
                }
                if result.invalid.is_empty() {
                    Ok(0)
                } else {
                    Ok(5)
                }
            }
        },
        MusicCommand::Plan {
            to,
            types,
            playlist,
            account,
            via,
            json,
        } => {
            let to_svc: crate::music::Service = to.into();
            if via == MusicBackendArg::Browser && to_svc != crate::music::Service::YtMusic {
                return Err(AppError::Usage(
                    "--via browser는 --to ytmusic에서만 지원합니다.".to_string(),
                ));
            }
            let source_svc = to_svc.opposite();
            let Some(source) = crate::music::load_music_snapshot(paths, source_svc, now)? else {
                return Err(AppError::Config(format!(
                    "{source_svc} 스냅샷이 없습니다. 먼저 `stk music pull --from {source_svc}`를 실행하세요."
                )));
            };
            let pairs = crate::music::load_pairs(paths)?;
            let review = crate::music::load_review(paths, now)?;
            let journal = Journal::open(paths, now)?;
            let sync_types: Vec<_> = types.into_iter().map(Into::into).collect();
            let target_state = match to_svc {
                crate::music::Service::YtMusic => {
                    if via == MusicBackendArg::Browser {
                        let Some(snapshot) = crate::music::load_music_snapshot(
                            paths,
                            crate::music::Service::YtMusic,
                            now,
                        )?
                        else {
                            return Err(AppError::Config(
                                "YouTube Music 스냅샷이 없습니다. 먼저 `stk music pull --from ytmusic --port 9222`를 실행하세요."
                                    .to_string(),
                            ));
                        };
                        crate::music::target_state_from_snapshot(&snapshot)
                    } else {
                        let api = build_api(paths, account)?;
                        crate::music::fetch_ytmusic_target_state(api.as_ref()).await?
                    }
                }
                crate::music::Service::Spotify => {
                    let api = build_spotify_client(paths)?;
                    crate::music::fetch_spotify_target_state(&api).await?
                }
            };
            let plan = crate::music::build_music_plan(
                &source,
                to_svc,
                &target_state,
                &pairs,
                &review,
                &journal,
                &sync_types,
                &playlist,
            );
            let daily_budget = QuotaLedger::peek(paths, now)
                .map(|s| s.limit)
                .unwrap_or(DEFAULT_BUDGET);
            let mut summary = plan.summary(to_svc, write_cost, daily_budget);
            if via == MusicBackendArg::Browser {
                summary.quota = None;
            }
            if json {
                let text = serde_json::to_string_pretty(&summary)
                    .map_err(|err| AppError::json("plan 요약 직렬화 실패", err))?;
                println!("{text}");
            } else {
                println!(
                    "계획(→ {}): 좋아요 +{}, 플레이리스트 생성 +{}, 항목 +{}, 건너뜀(쌍 없음 {}, 검토 대기 {})",
                    summary.to,
                    summary.likes_to_add,
                    summary.playlists_to_create,
                    summary.items_to_add,
                    summary.skipped_no_pair,
                    summary.skipped_review
                );
                if let Some(q) = &summary.quota {
                    println!(
                        "예상 쿼터: {} units (약 {}일, 단가 {})",
                        q.estimated_units, q.estimated_days, q.write_cost
                    );
                }
                for w in &summary.warnings {
                    eprintln!("경고: {w}");
                }
            }
            Ok(0)
        }
        MusicCommand::Push {
            to,
            types,
            playlist,
            limit,
            budget,
            account,
            via,
            port,
            delay_ms,
            jitter_ms,
            dry_run,
            yes,
            json,
        } => {
            let _lock = DataLock::acquire(paths)?;
            let to_svc: crate::music::Service = to.into();
            if via == MusicBackendArg::Browser && to_svc != crate::music::Service::YtMusic {
                return Err(AppError::Usage(
                    "--via browser는 --to ytmusic에서만 지원합니다.".to_string(),
                ));
            }
            let source_svc = to_svc.opposite();
            let Some(source) = crate::music::load_music_snapshot(paths, source_svc, now)? else {
                return Err(AppError::Config(format!(
                    "{source_svc} 스냅샷이 없습니다. 먼저 `stk music pull --from {source_svc}`를 실행하세요."
                )));
            };
            let pairs = crate::music::load_pairs(paths)?;
            let review = crate::music::load_review(paths, now)?;
            let journal = Journal::open(paths, now)?;
            let sync_types: Vec<_> = types.into_iter().map(Into::into).collect();
            let summary = match to_svc {
                crate::music::Service::YtMusic => {
                    if via == MusicBackendArg::Browser {
                        let Some(snapshot) = crate::music::load_music_snapshot(
                            paths,
                            crate::music::Service::YtMusic,
                            now,
                        )?
                        else {
                            return Err(AppError::Config(
                                "YouTube Music 스냅샷이 없습니다. 먼저 `stk music pull --from ytmusic --port 9222`를 실행하세요."
                                    .to_string(),
                            ));
                        };
                        let target_state = crate::music::target_state_from_snapshot(&snapshot);
                        let plan = crate::music::build_music_plan(
                            &source,
                            to_svc,
                            &target_state,
                            &pairs,
                            &review,
                            &journal,
                            &sync_types,
                            &playlist,
                        );
                        if !dry_run && plan.total_writes() > 0 {
                            let prompt = format!(
                                "YouTube Music에 브라우저 세션으로 좋아요 {}곡, 플레이리스트 {}개, 항목 {}곡을 추가합니다.",
                                plan.likes_to_add.len(),
                                plan.playlists_to_create(),
                                plan.items_to_add()
                            );
                            if !confirm(&prompt, yes)? {
                                eprintln!("취소했습니다.");
                                return Ok(0);
                            }
                        }
                        let options = crate::music::YtMusicBrowserPushOptions { limit, dry_run };
                        if dry_run {
                            crate::music::push_to_ytmusic_browser(paths, None, &plan, &options, now)
                                .await?
                        } else {
                            let mut cdp = CdpClient::attach(port)
                                .await
                                .map_err(|err| AppError::Config(err.to_string()))?;
                            match FileTokenStore::new(paths.clone()).load(account)? {
                                Some(token) if !token.channel_id.is_empty() => {
                                    crate::browser::verify_account(&mut cdp, &token.channel_id)
                                        .await?;
                                }
                                _ => {
                                    eprintln!(
                                        "경고: YouTube 토큰이 없어 브라우저 세션의 채널을 대조하지 않습니다."
                                    );
                                }
                            }
                            let write_options = crate::browser::YtMusicWriteOptions {
                                delay_ms,
                                jitter_ms,
                                ..Default::default()
                            };
                            let mut writer =
                                crate::browser::CdpYtMusicWriter::new(cdp, write_options);
                            let result = crate::music::push_to_ytmusic_browser(
                                paths,
                                Some(&mut writer),
                                &plan,
                                &options,
                                now,
                            )
                            .await;
                            writer.close().await;
                            result?
                        }
                    } else {
                        let api = build_api(paths, account)?;
                        let target_state =
                            crate::music::fetch_ytmusic_target_state(api.as_ref()).await?;
                        let plan = crate::music::build_music_plan(
                            &source,
                            to_svc,
                            &target_state,
                            &pairs,
                            &review,
                            &journal,
                            &sync_types,
                            &playlist,
                        );
                        if !dry_run && plan.total_writes() > 0 {
                            let prompt = format!(
                                "YouTube Music에 좋아요 {}곡, 플레이리스트 {}개, 항목 {}곡을 추가합니다.",
                                plan.likes_to_add.len(),
                                plan.playlists_to_create(),
                                plan.items_to_add()
                            );
                            if !confirm(&prompt, yes)? {
                                eprintln!("취소했습니다.");
                                return Ok(0);
                            }
                        }
                        let effective_budget = budget
                            .or_else(|| QuotaLedger::peek(paths, now).map(|s| s.limit))
                            .unwrap_or(DEFAULT_BUDGET);
                        let options = crate::music::YtMusicPushOptions {
                            limit,
                            budget: effective_budget,
                            write_cost,
                            dry_run,
                        };
                        crate::music::push_to_ytmusic(paths, api.as_ref(), &plan, &options, now)
                            .await?
                    }
                }
                crate::music::Service::Spotify => {
                    let api = build_spotify_client(paths)?;
                    let target_state = crate::music::fetch_spotify_target_state(&api).await?;
                    let plan = crate::music::build_music_plan(
                        &source,
                        to_svc,
                        &target_state,
                        &pairs,
                        &review,
                        &journal,
                        &sync_types,
                        &playlist,
                    );
                    if !dry_run && plan.total_writes() > 0 {
                        let prompt = format!(
                            "Spotify에 좋아요 {}곡, 플레이리스트 {}개, 항목 {}곡을 추가합니다.",
                            plan.likes_to_add.len(),
                            plan.playlists_to_create(),
                            plan.items_to_add()
                        );
                        if !confirm(&prompt, yes)? {
                            eprintln!("취소했습니다.");
                            return Ok(0);
                        }
                    }
                    let options = crate::music::SpotifyPushOptions { limit, dry_run };
                    crate::music::push_to_spotify(paths, &api, &plan, &options, now).await?
                }
            };
            if json {
                let text = serde_json::to_string_pretty(&summary)
                    .map_err(|err| AppError::json("push 결과 직렬화 실패", err))?;
                println!("{text}");
            } else {
                println!(
                    "실행 완료(→ {}): 좋아요 {}/{}/{}, 플레이리스트 {}/{}/{}, 항목 {}/{}/{} (성공/건너뜀/실패)",
                    summary.to,
                    summary.likes.success,
                    summary.likes.skipped,
                    summary.likes.failed,
                    summary.playlists.success,
                    summary.playlists.skipped,
                    summary.playlists.failed,
                    summary.playlist_items.success,
                    summary.playlist_items.skipped,
                    summary.playlist_items.failed
                );
            }
            if summary.likes.failed > 0
                || summary.playlists.failed > 0
                || summary.playlist_items.failed > 0
            {
                Ok(5)
            } else {
                Ok(0)
            }
        }
        MusicCommand::Status { json } => {
            let report = crate::music::build_music_status(paths, now)?;
            if json {
                let text = serde_json::to_string_pretty(&report)
                    .map_err(|err| AppError::json("status 직렬화 실패", err))?;
                println!("{text}");
            } else {
                println!("확정 곡 쌍(양방향 공유): {}개", report.total_pairs);
                for d in [&report.to_ytmusic, &report.to_spotify] {
                    if !d.has_snapshot {
                        println!("- → {}: 스냅샷 없음", d.to);
                    } else {
                        println!(
                            "- → {}: 전체 {}, 쌍 {}, 검토 {}, 없음 {}, 거절 {}, 미검색 {}, 남은 쓰기 {}",
                            d.to,
                            d.total,
                            d.paired,
                            d.review,
                            d.unmatched,
                            d.rejected,
                            d.unsearched,
                            d.remaining_writes
                        );
                    }
                }
            }
            Ok(0)
        }
    }
}

async fn music_auth_command(paths: &Paths, command: MusicAuthCommand) -> Result<i32, AppError> {
    match command {
        MusicAuthCommand::Login {
            client_id,
            no_browser,
        } => {
            let store = auth::spotify::SpotifyTokenStore::new(paths.clone());
            let resolved_id = match client_id.filter(|v| !v.trim().is_empty()) {
                Some(id) => id,
                None => store
                    .load()?
                    .map(|t| t.client_id)
                    .filter(|v| !v.trim().is_empty())
                    .ok_or_else(|| {
                        AppError::Usage(
                            "Spotify Client ID가 필요합니다. `--client-id <id>`를 지정하세요."
                                .to_string(),
                        )
                    })?,
            };
            let config = auth::spotify::SpotifyOAuthConfig::from_env(resolved_id)?;
            let options = auth::spotify::SpotifyLoginOptions { no_browser };
            let outcome = auth::spotify::login_spotify(&options, &config, &store).await?;
            println!("Spotify 로그인 완료: {}", outcome.token_path);
            Ok(0)
        }
        MusicAuthCommand::Status { json } => {
            let status = auth::spotify::spotify_status(paths)?;
            if json {
                let text = serde_json::to_string_pretty(&status.to_json())
                    .map_err(|err| AppError::json("Spotify 인증 상태 직렬화 실패", err))?;
                println!("{text}");
            } else if status.logged_in {
                println!(
                    "Spotify: 로그인됨 (갱신 토큰: {})",
                    if status.has_refresh_token {
                        "있음"
                    } else {
                        "없음"
                    }
                );
            } else {
                println!("Spotify: 로그아웃 상태 (`stk music auth login --client-id <id>`)");
            }
            Ok(0)
        }
        MusicAuthCommand::Logout => {
            if auth::spotify::spotify_logout(paths)? {
                println!("Spotify 토큰을 삭제했습니다.");
            } else {
                println!("삭제할 Spotify 토큰이 없습니다.");
            }
            Ok(0)
        }
    }
}
