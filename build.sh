#!/usr/bin/env bash
# subscription-toolkit 공통 빌드 진입점(macOS·Linux). Windows는 build.ps1을 쓴다.
# 두 스크립트는 같은 명령·옵션·기본값·종료 코드를 쓴다.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT"

ALL_PLATFORMS="macos windows linux android ios"
PROJECT_PLATFORMS="macos linux windows"
TARGETS="stk"
TEST_TYPES="lint unit integration doc"

# 종료 코드: 0 성공, 1 실행 실패, 2 사용법·미지원 조합, 3 의존성 문제, 4 일부 미실행
die() { echo "오류: $2" >&2; exit "$1"; }
info() { echo "==> $*" >&2; }

help_main() {
    cat <<'EOF'
사용법: ./build.sh <명령> [옵션]      (Windows: .\build.ps1 <명령> [옵션])

명령:
  build     stk 바이너리를 빌드합니다.
  run       stk를 바로 실행합니다. stk 인자는 -- 뒤에 씁니다.
  install   stk를 사용자 경로에 설치합니다(실행과 독립).
  clean     빌드가 만든 파일을 지웁니다(--scope 필수).
  test      회귀 테스트를 실행합니다(기본: 전체 스위트, 모든 플랫폼).

공통 옵션:
  --platform <macos|windows|linux|android|ios>
            대상 플랫폼. 생략 시 test는 모든 지원 플랫폼, 나머지는 현재 호스트.
            이 프로젝트가 지원하는 값: macos, linux, windows(각 호스트에서만 빌드).
  --mode <dev|release>   빌드 모드(기본 dev). dev는 target/debug, release는 target/release.
  --dry-run              도구 점검·실행 없이 선택된 계획만 stdout에 출력합니다.
  -h, --help             도움말. <명령> --help는 명령별 도움말입니다.

지원 조합: 대상 stk, 형식 bin(단일 실행 파일). 배포 서버·.app·모바일 앱이 없어
--format app|dmg|docker, --push, --device, --platform android|ios는 지원하지 않습니다.

요구사항(자동 설치하지 않음):
  - rustup이 있으면 rust-toolchain.toml의 툴체인을 이 프로세스에서만 강제합니다.
    RUSTUP_TOOLCHAIN 환경 변수는 무시하고, 툴체인이 없으면 설치 명령을 안내하고 실패합니다.
  - rustup이 없으면 cargo가 Cargo.toml의 rust-version 이상이어야 합니다.
  - 의존성은 Cargo.lock 기준 --locked로 복원합니다. 잠금 파일은 갱신하지 않습니다.
  - test --type lint에만 rustfmt·clippy 구성 요소가 필요합니다. clean은 도구가 필요 없습니다.
  - STK_BUILD_CARGO로 cargo 경로를, CARGO_TARGET_DIR로 산출물 디렉터리를 바꿀 수 있습니다.

산출물: target/<debug|release>/stk  (설치 기본 경로: ~/.local/bin/stk)

종료 코드: 0 성공, 1 실행 실패, 2 잘못된 옵션·미지원 조합, 3 의존성 누락·불일치, 4 일부 미실행

예:
  ./build.sh build --mode release
  ./build.sh run -- auth status
  ./build.sh install --mode release
  ./build.sh clean --scope output --mode release
  ./build.sh test --type unit,integration --platform macos
EOF
}

help_cmd() {
    case "$1" in
        build) cat <<'EOF'
사용법: ./build.sh build [--platform <호스트>] [--mode dev|release] [--target stk] [--format bin]
  현재 호스트용 stk를 cargo build --locked로 빌드하고 경로·버전을 출력합니다.
  대상은 stk 하나뿐이라 --target 생략 시 stk를 씁니다.
  산출물: target/debug/stk(dev), target/release/stk(release)
예: ./build.sh build --mode release
EOF
        ;;
        run) cat <<'EOF'
사용법: ./build.sh run [--platform <호스트>] [--mode dev|release] [-- <stk 인자>...]
  산출물이 소스(src, Cargo.toml, Cargo.lock, rust-toolchain.toml)보다 새로우면 재빌드 없이
  실행합니다. 이때 cargo를 요구하지 않습니다. 오래됐거나 없으면 빌드 후 실행합니다.
예: ./build.sh run -- plan --json
EOF
        ;;
        install) cat <<'EOF'
사용법: ./build.sh install [--platform <호스트>] [--mode dev|release] [--dir <경로>]
  최신 산출물을 재사용하거나 빌드한 뒤 <경로>/stk로 복사합니다(기본 ~/.local/bin).
  스케줄러(launchd/cron)에 넣을 절대 경로를 출력합니다.
예: ./build.sh install --mode release --dir ~/.local/bin
EOF
        ;;
        clean) cat <<'EOF'
사용법: ./build.sh clean --scope <intermediate|output|all> [--platform <호스트>] [--mode dev|release]
                         [--target stk] [--format bin]
  intermediate: target/<모드>/{deps,build,incremental,.fingerprint,examples,.cargo-lock,
                libsubscription_toolkit.rlib,libsubscription_toolkit.d}
  output:       target/<모드>/stk, stk.d (Windows: stk.exe, stk.pdb)
  all:          둘 다
  선택한 모드만 지웁니다. 소스·Cargo.lock·cargo 캐시·설치된 stk·STK_HOME 데이터는 보존합니다.
  이미 없으면 성공입니다. 도구(cargo)가 필요 없습니다.
예: ./build.sh clean --scope all --mode release
EOF
        ;;
        test) cat <<'EOF'
사용법: ./build.sh test [--target stk] [--type <유형>[,<유형>...]] [--platform <플랫폼>] [--mode dev|release]
  기본은 전체 스위트(모든 유형)이며 CI와 같은 검사를 실행합니다.
  대상(--target): stk (단일 크레이트, 모든 테스트가 이 대상에 속함)
  유형(--type):
    lint         cargo fmt --all -- --check, cargo clippy --all-targets --all-features -- -D warnings
    unit         cargo test --lib --bins   (src/ 안의 단위 테스트)
    integration  cargo test --test '*'     (tests/*.rs: auth, browser_cdp, build_entry, cli, executor,
                                            history, http_contract, likes, playlists, reconcile_api,
                                            subscriptions)
    doc          cargo test --doc
  플랫폼(--platform): 생략 시 macos, linux, windows 전체. 현재 호스트가 아닌 플랫폼은
    실행할 수 없어 '미실행'으로 표시하고 종료 코드 4로 끝납니다(전체 성공이 아님).
예:
  ./build.sh test                                  # 전체(다른 OS는 미실행으로 표시)
  ./build.sh test --platform macos                 # 현재 호스트 전체 스위트
  ./build.sh test --type lint
  ./build.sh test --type unit,integration --platform linux --mode release
EOF
        ;;
    esac
}

host_platform() {
    case "$(uname -s)" in
        Darwin) echo macos ;;
        Linux) echo linux ;;
        *) die 2 "지원하지 않는 호스트입니다: $(uname -s). Windows에서는 .\\build.ps1을 쓰세요." ;;
    esac
}

has_word() { case " $2 " in *" $1 "*) return 0 ;; *) return 1 ;; esac; }

check_value() { # <옵션> <값> <허용 목록>
    has_word "$2" "$3" || die 2 "$1 값이 잘못되었습니다: '$2'. 가능한 값: ${3// /, }"
}

# ---- 인자 해석(도움말은 도구 점검 전에 출력) ----
[[ $# -eq 0 ]] && { help_main >&2; exit 2; }
case "$1" in
    -h | --help) help_main; exit 0 ;;
    build | run | install | clean | test) cmd="$1"; shift ;;
    *) die 2 "알 수 없는 명령입니다: '$1'. 가능한 명령: build, run, install, clean, test" ;;
esac

platform="" mode="dev" target="" format="" scope="" types="" dir="" dry_run=false
run_args=()
need_arg() { [[ $# -ge 2 && -n "$2" ]] || die 2 "$1 옵션에 값이 필요합니다."; }
allowed_opt() { has_word "$cmd" "$2" || die 2 "$1 옵션은 $cmd 명령에서 쓸 수 없습니다. ./build.sh $cmd --help를 보세요."; }
while [[ $# -gt 0 ]]; do
    case "$1" in
        -h | --help) help_cmd "$cmd"; exit 0 ;;
        --platform) need_arg "$@"; platform="$2"; shift 2 ;;
        --mode) need_arg "$@"; mode="$2"; shift 2 ;;
        --target) allowed_opt "$1" "build clean test"; need_arg "$@"; target="$2"; shift 2 ;;
        --format) allowed_opt "$1" "build clean"; need_arg "$@"; format="$2"; shift 2 ;;
        --scope) allowed_opt "$1" "clean"; need_arg "$@"; scope="$2"; shift 2 ;;
        --type) allowed_opt "$1" "test"; need_arg "$@"; types="$2"; shift 2 ;;
        --dir) allowed_opt "$1" "install"; need_arg "$@"; dir="$2"; shift 2 ;;
        --dry-run) dry_run=true; shift ;;
        --push) die 2 "--push는 지원하지 않습니다. 이 프로젝트에는 배포 서버와 docker 형식이 없습니다." ;;
        --device) die 2 "--device는 지원하지 않습니다. 이 프로젝트에는 모바일 앱 대상이 없습니다." ;;
        --)
            [[ "$cmd" == run ]] || die 2 "-- 뒤 인자는 run 명령에서만 씁니다."
            shift; run_args=("$@"); break ;;
        *) die 2 "알 수 없는 옵션입니다: '$1'. ./build.sh $cmd --help를 보세요." ;;
    esac
done

check_value --mode "$mode" "dev release"
[[ -z "$platform" ]] || check_value --platform "$platform" "$ALL_PLATFORMS"
if [[ -n "$platform" ]] && ! has_word "$platform" "$PROJECT_PLATFORMS"; then
    die 2 "이 프로젝트는 $platform 플랫폼을 지원하지 않습니다. 가능한 값: ${PROJECT_PLATFORMS// /, }"
fi
[[ -z "$target" ]] || check_value --target "$target" "$TARGETS"
target="${target:-stk}"
if [[ -n "$format" ]]; then
    case "$format" in
        bin) ;;
        app | dmg) die 2 "--format ${format}는 macOS 앱 전용입니다. stk는 CLI라 가능한 값은 bin뿐입니다." ;;
        docker) die 2 "--format docker는 배포 서버 전용입니다. 이 프로젝트에는 서버가 없어 가능한 값은 bin뿐입니다." ;;
        *) die 2 "--format 값이 잘못되었습니다: '$format'. 가능한 값: bin" ;;
    esac
fi
format="${format:-bin}"

host="$(host_platform)"
if [[ "$cmd" != test ]]; then
    platform="${platform:-$host}"
    [[ "$platform" == "$host" ]] || die 2 "$platform 대상은 $platform 호스트에서만 빌드합니다(교차 빌드 미지원). 이 호스트에서 가능한 값: $host"
fi

profile_dir_name() { [[ "$mode" == release ]] && echo release || echo debug; }
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
PROFILE_DIR="$TARGET_DIR/$(profile_dir_name)"
BIN="$PROFILE_DIR/stk"
release_flag=()
[[ "$mode" == release ]] && release_flag=(--release)

# ---- 툴체인 점검(필요한 단계에서만 호출) ----
CARGO="${STK_BUILD_CARGO:-cargo}"
toolchain_ready=false
ensure_toolchain() {
    $toolchain_ready && return 0
    local channel declared detected
    channel="$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml 2>/dev/null || true)"
    declared="$(sed -n 's/^rust-version *= *"\(.*\)"/\1/p' Cargo.toml)"
    if command -v rustup >/dev/null 2>&1 && [[ -n "$channel" && -z "${STK_BUILD_CARGO:-}" ]]; then
        if [[ -n "${RUSTUP_TOOLCHAIN:-}" && "$RUSTUP_TOOLCHAIN" != "$channel" ]]; then
            info "RUSTUP_TOOLCHAIN=$RUSTUP_TOOLCHAIN 대신 프로젝트 선언 ${channel}을 씁니다(이 프로세스에서만)."
        fi
        export RUSTUP_TOOLCHAIN="$channel" RUSTUP_AUTO_INSTALL=0
    fi
    if ! detected="$("$CARGO" --version 2>/dev/null)"; then
        echo "오류: 작업 ${cmd}에 필요한 Rust 툴체인을 찾을 수 없습니다." >&2
        echo "  요구값: ${channel:-rust-version $declared} (rust-toolchain.toml / Cargo.toml)" >&2
        echo "  감지값: '$CARGO' 실행 실패" >&2
        echo "  해결: rustup toolchain install ${channel:-stable} --component rustfmt clippy" >&2
        exit 3
    fi
    local version="${detected#cargo }"; version="${version%% *}"
    if [[ "$(printf '%s\n%s\n' "$declared" "$version" | sort -V | head -1)" != "$declared" ]]; then
        echo "오류: 작업 $cmd: cargo가 선언보다 오래되었습니다." >&2
        echo "  요구값: rust-version >= $declared, 감지값: $version" >&2
        echo "  해결: rustup toolchain install ${channel:-stable}" >&2
        exit 3
    fi
    info "툴체인: $detected"
    toolchain_ready=true
}

ensure_lint_tools() {
    local missing=()
    "$CARGO" fmt --version >/dev/null 2>&1 || missing+=(rustfmt)
    "$CARGO" clippy --version >/dev/null 2>&1 || missing+=(clippy)
    if [[ ${#missing[@]} -gt 0 ]]; then
        echo "오류: 작업 test --type lint에 필요한 구성 요소가 없습니다: ${missing[*]}" >&2
        echo "  해결: rustup component add ${missing[*]} --toolchain ${RUSTUP_TOOLCHAIN:-<툴체인>}" >&2
        return 1
    fi
}

cargo_build() {
    ensure_toolchain
    info "cargo build --locked ${release_flag[*]:-}"
    if ! "$CARGO" build --locked ${release_flag[@]+"${release_flag[@]}"}; then
        echo "오류: 작업 build 실패. Cargo.lock 불일치('--locked')라면 의존성 선언을 확인하고" >&2
        echo "  cargo update로 잠금 파일을 별도 변경으로 갱신하세요. 네트워크 오류라면 다시 시도하세요." >&2
        exit 1
    fi
}

# ponytail: mtime 비교라 오래된 mtime의 소스로 되돌리면 최신으로 오판한다. 필요하면 build를 명시 실행.
artifact_fresh() {
    [[ -x "$BIN" ]] || return 1
    local newer
    newer="$(find src Cargo.toml Cargo.lock rust-toolchain.toml -newer "$BIN" -print 2>/dev/null | head -1)"
    [[ -z "$newer" ]]
}

ensure_artifact() {
    if artifact_fresh; then
        info "최신 산출물 재사용: $BIN"
    else
        cargo_build
    fi
}

# ---- 명령 ----
case "$cmd" in
    build)
        if $dry_run; then echo "build target=$target platform=$platform mode=$mode format=$format artifact=$BIN"; exit 0; fi
        cargo_build
        echo "빌드 완료: $BIN" >&2
        echo "  버전: $("$BIN" --version)" >&2
        echo "$BIN"
        ;;
    run)
        if $dry_run; then echo "run platform=$platform mode=$mode artifact=$BIN args=${run_args[*]:-}"; exit 0; fi
        ensure_artifact
        exec "$BIN" ${run_args[@]+"${run_args[@]}"}
        ;;
    install)
        dir="${dir:-$HOME/.local/bin}"
        if $dry_run; then echo "install platform=$platform mode=$mode artifact=$BIN dest=$dir/stk"; exit 0; fi
        ensure_artifact
        mkdir -p "$dir"
        install -m 0755 "$BIN" "$dir/stk"
        echo "설치 완료: $dir/stk" >&2
        case ":$PATH:" in *":$dir:"*) ;; *) echo "안내: PATH에 $dir 가 없습니다. export PATH=\"$dir:\$PATH\"" >&2 ;; esac
        echo "$dir/stk"
        ;;
    clean)
        [[ -n "$scope" ]] || die 2 "clean에는 --scope가 필요합니다. 가능한 값: intermediate, output, all"
        check_value --scope "$scope" "intermediate output all"
        paths=()
        if [[ "$scope" != output ]]; then
            paths+=("$PROFILE_DIR/deps" "$PROFILE_DIR/build" "$PROFILE_DIR/incremental" \
                "$PROFILE_DIR/.fingerprint" "$PROFILE_DIR/examples" "$PROFILE_DIR/.cargo-lock" \
                "$PROFILE_DIR/libsubscription_toolkit.rlib" "$PROFILE_DIR/libsubscription_toolkit.d")
        fi
        [[ "$scope" != intermediate ]] && paths+=("$PROFILE_DIR/stk" "$PROFILE_DIR/stk.d")
        for p in "${paths[@]}"; do
            if $dry_run; then echo "clean $p"; continue; fi
            if [[ -e "$p" || -L "$p" ]]; then rm -rf -- "$p"; echo "삭제: $p" >&2; else echo "이미 없음: $p" >&2; fi
        done
        ;;
    test)
        IFS=',' read -r -a sel <<<"${types:-$TEST_TYPES}"
        for t in "${sel[@]}"; do
            [[ -n "$t" ]] || die 2 "--type에 빈 값이 있습니다. 가능한 값: ${TEST_TYPES// /, }"
            check_value --type "$t" "$TEST_TYPES"
        done
        chosen="" # 중복을 없애고 lint→unit→integration→doc 순서로 한 번씩만 실행
        for t in $TEST_TYPES; do has_word "$t" "${sel[*]}" && chosen="$chosen $t"; done
        plats="${platform:-$PROJECT_PLATFORMS}"
        if $dry_run; then
            for p in $plats; do
                for t in $chosen; do
                    if [[ "$p" == "$host" ]]; then echo "test target=$target platform=$p type=$t mode=$mode"
                    else echo "skip target=$target platform=$p type=$t (호스트 ${host}에서 실행 불가)"; fi
                done
            done
            exit 0
        fi
        results=() failed=false skipped=false
        for p in $plats; do
            if [[ "$p" != "$host" ]]; then
                for t in $chosen; do results+=("미실행 $p/$t: $p 호스트가 필요"); done
                skipped=true; continue
            fi
            ensure_toolchain
            if has_word lint "$chosen"; then ensure_lint_tools || exit 3; fi
            for t in $chosen; do
                rc=0
                case "$t" in
                    lint)
                        info "cargo fmt --all -- --check"
                        "$CARGO" fmt --all -- --check || rc=1
                        info "cargo clippy --locked --all-targets --all-features -- -D warnings"
                        "$CARGO" clippy --locked --all-targets --all-features ${release_flag[@]+"${release_flag[@]}"} -- -D warnings || rc=1
                        ;;
                    unit) info "cargo test --lib --bins"; "$CARGO" test --locked --no-fail-fast --all-features ${release_flag[@]+"${release_flag[@]}"} --lib --bins || rc=1 ;;
                    integration) info "cargo test --test '*'"; "$CARGO" test --locked --no-fail-fast --all-features ${release_flag[@]+"${release_flag[@]}"} --test '*' || rc=1 ;;
                    doc) info "cargo test --doc"; "$CARGO" test --locked --no-fail-fast --all-features ${release_flag[@]+"${release_flag[@]}"} --doc || rc=1 ;;
                esac
                if [[ $rc -eq 0 ]]; then results+=("통과 $p/$t"); else results+=("실패 $p/$t"); failed=true; fi
            done
        done
        echo "테스트 요약:" >&2
        printf '  %s\n' "${results[@]}" >&2
        if $failed; then exit 1; fi
        if $skipped; then echo "일부 항목을 실행하지 못했습니다. 전체 성공이 아닙니다." >&2; exit 4; fi
        ;;
esac
