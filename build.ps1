# subscription-toolkit 공통 빌드 진입점(Windows). macOS·Linux는 build.sh를 쓴다.
# 두 스크립트는 같은 명령·옵션·기본값·종료 코드를 쓴다. 도움말 전문은 .\build.ps1 --help.
# PowerShell은 따옴표 없는 --를 지울 수 있으므로 run 인자 구분자는 '--'처럼 따옴표로 감싼다.
$ErrorActionPreference = 'Stop'
# 리다이렉트된 출력(CI, 테스트)은 콘솔 코드 페이지 대신 UTF-8로 내보낸다.
if ([Console]::IsOutputRedirected -or [Console]::IsErrorRedirected) { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 }
Set-Location -LiteralPath $PSScriptRoot

$AllPlatforms = @('macos', 'windows', 'linux', 'android', 'ios')
$ProjectPlatforms = @('macos', 'linux', 'windows')
$Targets = @('stk')
$TestTypes = @('lint', 'unit', 'integration', 'doc')

function Err([string]$m) { [Console]::Error.WriteLine($m) }
function Info([string]$m) { Err "==> $m" }
function Die([int]$code, [string]$m) { Err "오류: $m"; exit $code }

$HelpMain = @'
사용법: .\build.ps1 <명령> [옵션]      (macOS·Linux: ./build.sh <명령> [옵션])

명령:
  build     stk 바이너리를 빌드합니다.
  run       stk를 바로 실행합니다. stk 인자는 '--' 뒤에 씁니다.
  install   stk를 사용자 경로에 설치합니다(실행과 독립).
  clean     빌드가 만든 파일을 지웁니다(--scope 필수).
  test      회귀 테스트를 실행합니다(기본: 전체 스위트, 모든 플랫폼).

공통 옵션:
  --platform <macos|windows|linux|android|ios>
            대상 플랫폼. 생략 시 test는 모든 지원 플랫폼, 나머지는 현재 호스트.
            이 프로젝트가 지원하는 값: macos, linux, windows(각 호스트에서만 빌드).
  --mode <dev|release>   빌드 모드(기본 dev). dev는 target\debug, release는 target\release.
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

산출물: target\<debug|release>\stk.exe  (설치 기본 경로: %LOCALAPPDATA%\Programs\stk\stk.exe)

종료 코드: 0 성공, 1 실행 실패, 2 잘못된 옵션·미지원 조합, 3 의존성 누락·불일치, 4 일부 미실행

예:
  .\build.ps1 build --mode release
  .\build.ps1 run '--' auth status
  .\build.ps1 install --mode release
  .\build.ps1 clean --scope output --mode release
  .\build.ps1 test --type unit,integration --platform windows
'@

$HelpCmd = @{
    build   = @'
사용법: .\build.ps1 build [--platform <호스트>] [--mode dev|release] [--target stk] [--format bin]
  현재 호스트용 stk를 cargo build --locked로 빌드하고 경로·버전을 출력합니다.
  대상은 stk 하나뿐이라 --target 생략 시 stk를 씁니다.
  산출물: target\debug\stk.exe(dev), target\release\stk.exe(release)
예: .\build.ps1 build --mode release
'@
    run     = @'
사용법: .\build.ps1 run [--platform <호스트>] [--mode dev|release] ['--' <stk 인자>...]
  산출물이 소스(src, Cargo.toml, Cargo.lock, rust-toolchain.toml)보다 새로우면 재빌드 없이
  실행합니다. 이때 cargo를 요구하지 않습니다. 오래됐거나 없으면 빌드 후 실행합니다.
예: .\build.ps1 run '--' plan --json
'@
    install = @'
사용법: .\build.ps1 install [--platform <호스트>] [--mode dev|release] [--dir <경로>]
  최신 산출물을 재사용하거나 빌드한 뒤 <경로>\stk.exe로 복사합니다
  (기본 %LOCALAPPDATA%\Programs\stk). 작업 스케줄러에 넣을 절대 경로를 출력합니다.
예: .\build.ps1 install --mode release
'@
    clean   = @'
사용법: .\build.ps1 clean --scope <intermediate|output|all> [--platform <호스트>] [--mode dev|release]
                          [--target stk] [--format bin]
  intermediate: target\<모드>\{deps,build,incremental,.fingerprint,examples,.cargo-lock,
                libsubscription_toolkit.rlib,libsubscription_toolkit.d}
  output:       target\<모드>\stk.exe, stk.pdb, stk.d (macOS·Linux: stk, stk.d)
  all:          둘 다
  선택한 모드만 지웁니다. 소스·Cargo.lock·cargo 캐시·설치된 stk·STK_HOME 데이터는 보존합니다.
  이미 없으면 성공입니다. 도구(cargo)가 필요 없습니다.
예: .\build.ps1 clean --scope all --mode release
'@
    test    = @'
사용법: .\build.ps1 test [--target stk] [--type <유형>[,<유형>...]] [--platform <플랫폼>] [--mode dev|release]
  기본은 전체 스위트(모든 유형)이며 CI와 같은 검사를 실행합니다.
  대상(--target): stk (단일 크레이트, 모든 테스트가 이 대상에 속함)
  유형(--type):
    lint         cargo fmt --all -- --check, cargo clippy --all-targets --all-features -- -D warnings
    unit         cargo test --lib --bins   (src\ 안의 단위 테스트)
    integration  cargo test --test '*'     (tests\*.rs: auth, browser_cdp, build_entry, cli, executor,
                                            history, http_contract, likes, playlists, reconcile_api,
                                            subscriptions)
    doc          cargo test --doc
  플랫폼(--platform): 생략 시 macos, linux, windows 전체. 현재 호스트가 아닌 플랫폼은
    실행할 수 없어 '미실행'으로 표시하고 종료 코드 4로 끝납니다(전체 성공이 아님).
예:
  .\build.ps1 test                                  # 전체(다른 OS는 미실행으로 표시)
  .\build.ps1 test --platform windows               # 현재 호스트 전체 스위트
  .\build.ps1 test --type lint
  .\build.ps1 test --type unit,integration --platform windows --mode release
'@
}

function Get-HostPlatform {
    if ($env:OS -eq 'Windows_NT') { return 'windows' }
    if ($IsMacOS) { return 'macos' }
    if ($IsLinux) { return 'linux' }
    Die 2 '지원하지 않는 호스트입니다.'
}

function Test-Value([string]$opt, [string]$value, [string[]]$allowed) {
    if ($allowed -notcontains $value) { Die 2 "$opt 값이 잘못되었습니다: '$value'. 가능한 값: $($allowed -join ', ')" }
}

# ---- 인자 해석(도움말은 도구 점검 전에 출력) ----
$argv = @($args)
if ($argv.Count -eq 0) { Err $HelpMain; exit 2 }
$cmd = $argv[0]
if (@('-h', '--help') -contains $cmd) { Write-Output $HelpMain; exit 0 }
if (@('build', 'run', 'install', 'clean', 'test') -notcontains $cmd) {
    Die 2 "알 수 없는 명령입니다: '$cmd'. 가능한 명령: build, run, install, clean, test"
}

$platform = ''; $mode = 'dev'; $target = ''; $format = ''; $scope = ''; $types = ''; $dir = ''; $dryRun = $false
$runArgs = @()
$allowedFor = @{ '--target' = @('build', 'clean', 'test'); '--format' = @('build', 'clean'); '--scope' = @('clean'); '--type' = @('test'); '--dir' = @('install') }
$i = 1
while ($i -lt $argv.Count) {
    $a = [string]$argv[$i]
    switch -exact ($a) {
        { @('-h', '--help') -contains $_ } { Write-Output $HelpCmd[$cmd]; exit 0 }
        { @('--platform', '--mode', '--target', '--format', '--scope', '--type', '--dir') -contains $_ } {
            if ($allowedFor.ContainsKey($a) -and $allowedFor[$a] -notcontains $cmd) {
                Die 2 "$a 옵션은 $cmd 명령에서 쓸 수 없습니다. .\build.ps1 $cmd --help를 보세요."
            }
            if ($i + 1 -ge $argv.Count -or [string]::IsNullOrEmpty([string]$argv[$i + 1])) { Die 2 "$a 옵션에 값이 필요합니다." }
            $v = [string]$argv[$i + 1]
            switch ($a) {
                '--platform' { $platform = $v } '--mode' { $mode = $v } '--target' { $target = $v }
                '--format' { $format = $v } '--scope' { $scope = $v } '--type' { $types = $v } '--dir' { $dir = $v }
            }
            $i += 2; continue
        }
        '--dry-run' { $dryRun = $true; $i += 1; continue }
        '--push' { Die 2 '--push는 지원하지 않습니다. 이 프로젝트에는 배포 서버와 docker 형식이 없습니다.' }
        '--device' { Die 2 '--device는 지원하지 않습니다. 이 프로젝트에는 모바일 앱 대상이 없습니다.' }
        '--' {
            if ($cmd -ne 'run') { Die 2 '-- 뒤 인자는 run 명령에서만 씁니다.' }
            if ($i + 1 -lt $argv.Count) { $runArgs = $argv[($i + 1)..($argv.Count - 1)] }
            $i = $argv.Count; continue
        }
        default { Die 2 "알 수 없는 옵션입니다: '$a'. .\build.ps1 $cmd --help를 보세요." }
    }
}

Test-Value '--mode' $mode @('dev', 'release')
if ($platform) {
    Test-Value '--platform' $platform $AllPlatforms
    if ($ProjectPlatforms -notcontains $platform) { Die 2 "이 프로젝트는 $platform 플랫폼을 지원하지 않습니다. 가능한 값: $($ProjectPlatforms -join ', ')" }
}
if ($target) { Test-Value '--target' $target $Targets } else { $target = 'stk' }
if ($format) {
    switch ($format) {
        'bin' {}
        { @('app', 'dmg') -contains $_ } { Die 2 "--format ${format}는 macOS 앱 전용입니다. stk는 CLI라 가능한 값은 bin뿐입니다." }
        'docker' { Die 2 '--format docker는 배포 서버 전용입니다. 이 프로젝트에는 서버가 없어 가능한 값은 bin뿐입니다.' }
        default { Die 2 "--format 값이 잘못되었습니다: '$format'. 가능한 값: bin" }
    }
} else { $format = 'bin' }

$hostPlatform = Get-HostPlatform
if ($cmd -ne 'test') {
    if (-not $platform) { $platform = $hostPlatform }
    if ($platform -ne $hostPlatform) { Die 2 "$platform 대상은 $platform 호스트에서만 빌드합니다(교차 빌드 미지원). 이 호스트에서 가능한 값: $hostPlatform" }
}

if ($env:CARGO_TARGET_DIR) { $targetDir = $env:CARGO_TARGET_DIR } else { $targetDir = Join-Path $PSScriptRoot 'target' }
if ($mode -eq 'release') { $profileName = 'release'; $releaseFlag = @('--release') } else { $profileName = 'debug'; $releaseFlag = @() }
$profileDir = Join-Path $targetDir $profileName
if ($hostPlatform -eq 'windows') { $exeName = 'stk.exe' } else { $exeName = 'stk' }
$bin = Join-Path $profileDir $exeName

# ---- 툴체인 점검(필요한 단계에서만 호출) ----
if ($env:STK_BUILD_CARGO) { $cargo = $env:STK_BUILD_CARGO } else { $cargo = 'cargo' }
$script:toolchainReady = $false
function Confirm-Toolchain {
    if ($script:toolchainReady) { return }
    $channel = ''; $declared = ''
    if (Test-Path rust-toolchain.toml) {
        $m = Select-String -Path rust-toolchain.toml -Pattern '^channel\s*=\s*"(.*)"' | Select-Object -First 1
        if ($m) { $channel = $m.Matches[0].Groups[1].Value }
    }
    $m = Select-String -Path Cargo.toml -Pattern '^rust-version\s*=\s*"(.*)"' | Select-Object -First 1
    if ($m) { $declared = $m.Matches[0].Groups[1].Value }
    if ((Get-Command rustup -ErrorAction SilentlyContinue) -and $channel -and -not $env:STK_BUILD_CARGO) {
        if ($env:RUSTUP_TOOLCHAIN -and $env:RUSTUP_TOOLCHAIN -ne $channel) {
            Info "RUSTUP_TOOLCHAIN=$($env:RUSTUP_TOOLCHAIN) 대신 프로젝트 선언 ${channel}을 씁니다(이 프로세스에서만)."
        }
        $env:RUSTUP_TOOLCHAIN = $channel; $env:RUSTUP_AUTO_INSTALL = '0'
    }
    $detected = $null
    try { $detected = & $cargo --version 2>$null } catch { $detected = $null }
    if (-not $detected -or $LASTEXITCODE -ne 0) {
        $req = $channel; if (-not $req) { $req = "rust-version $declared" }
        $fix = $channel; if (-not $fix) { $fix = 'stable' }
        Err "오류: 작업 ${cmd}에 필요한 Rust 툴체인을 찾을 수 없습니다."
        Err "  요구값: $req (rust-toolchain.toml / Cargo.toml)"
        Err "  감지값: '$cargo' 실행 실패"
        Err "  해결: rustup toolchain install $fix --component rustfmt clippy"
        exit 3
    }
    $version = ([string]$detected -split ' ')[1]
    $core = ($version -split '-')[0]
    if ($declared -and ([version]$core -lt [version]$declared)) {
        Err "오류: 작업 ${cmd}: cargo가 선언보다 오래되었습니다."
        Err "  요구값: rust-version >= $declared, 감지값: $version"
        exit 3
    }
    Info "툴체인: $detected"
    $script:toolchainReady = $true
}

function Confirm-LintTools {
    $missing = @()
    & $cargo fmt --version *> $null; if ($LASTEXITCODE -ne 0) { $missing += 'rustfmt' }
    & $cargo clippy --version *> $null; if ($LASTEXITCODE -ne 0) { $missing += 'clippy' }
    if ($missing.Count -gt 0) {
        Err "오류: 작업 test --type lint에 필요한 구성 요소가 없습니다: $($missing -join ' ')"
        Err "  해결: rustup component add $($missing -join ' ') --toolchain $($env:RUSTUP_TOOLCHAIN)"
        exit 3
    }
}

function Invoke-CargoBuild {
    Confirm-Toolchain
    Info "cargo build --locked $($releaseFlag -join ' ')"
    & $cargo build --locked @releaseFlag
    if ($LASTEXITCODE -ne 0) {
        Err "오류: 작업 build 실패. Cargo.lock 불일치('--locked')라면 의존성 선언을 확인하고"
        Err '  cargo update로 잠금 파일을 별도 변경으로 갱신하세요. 네트워크 오류라면 다시 시도하세요.'
        exit 1
    }
}

# ponytail: mtime 비교라 오래된 mtime의 소스로 되돌리면 최신으로 오판한다. 필요하면 build를 명시 실행.
function Test-ArtifactFresh {
    if (-not (Test-Path -LiteralPath $bin)) { return $false }
    $stamp = (Get-Item -LiteralPath $bin).LastWriteTimeUtc
    $sources = @(Get-ChildItem -Recurse -File src) + @(Get-Item Cargo.toml, Cargo.lock, rust-toolchain.toml -ErrorAction SilentlyContinue)
    return -not ($sources | Where-Object { $_.LastWriteTimeUtc -gt $stamp } | Select-Object -First 1)
}

function Confirm-Artifact {
    if (Test-ArtifactFresh) { Info "최신 산출물 재사용: $bin" } else { Invoke-CargoBuild }
}

# ---- 명령 ----
switch ($cmd) {
    'build' {
        if ($dryRun) { Write-Output "build target=$target platform=$platform mode=$mode format=$format artifact=$bin"; exit 0 }
        Invoke-CargoBuild
        Err "빌드 완료: $bin"
        Err "  버전: $(& $bin --version)"
        Write-Output $bin
    }
    'run' {
        if ($dryRun) { Write-Output "run platform=$platform mode=$mode artifact=$bin args=$($runArgs -join ' ')"; exit 0 }
        Confirm-Artifact
        & $bin @runArgs
        exit $LASTEXITCODE
    }
    'install' {
        if (-not $dir) { $dir = Join-Path $env:LOCALAPPDATA 'Programs\stk' }
        $dest = Join-Path $dir $exeName
        if ($dryRun) { Write-Output "install platform=$platform mode=$mode artifact=$bin dest=$dest"; exit 0 }
        Confirm-Artifact
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        Copy-Item -LiteralPath $bin -Destination $dest -Force
        Err "설치 완료: $dest"
        if (($env:PATH -split ';') -notcontains $dir) { Err "안내: PATH에 $dir 가 없습니다. 사용자 환경 변수 PATH에 추가하세요." }
        Write-Output $dest
    }
    'clean' {
        if (-not $scope) { Die 2 'clean에는 --scope가 필요합니다. 가능한 값: intermediate, output, all' }
        Test-Value '--scope' $scope @('intermediate', 'output', 'all')
        $paths = @()
        if ($scope -ne 'output') { $paths += @('deps', 'build', 'incremental', '.fingerprint', 'examples', '.cargo-lock', 'libsubscription_toolkit.rlib', 'libsubscription_toolkit.d') | ForEach-Object { Join-Path $profileDir $_ } }
        if ($scope -ne 'intermediate') { $paths += @($exeName, 'stk.pdb', 'stk.d') | ForEach-Object { Join-Path $profileDir $_ } }
        foreach ($p in $paths) {
            if ($dryRun) { Write-Output "clean $p"; continue }
            if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -Recurse -Force; Err "삭제: $p" } else { Err "이미 없음: $p" }
        }
    }
    'test' {
        if (-not $types) { $types = $TestTypes -join ',' }
        $sel = @($types -split ',')
        foreach ($t in $sel) {
            if (-not $t) { Die 2 "--type에 빈 값이 있습니다. 가능한 값: $($TestTypes -join ', ')" }
            Test-Value '--type' $t $TestTypes
        }
        # 중복을 없애고 lint→unit→integration→doc 순서로 한 번씩만 실행
        $chosen = @($TestTypes | Where-Object { $sel -contains $_ })
        if ($platform) { $plats = @($platform) } else { $plats = $ProjectPlatforms }
        if ($dryRun) {
            foreach ($p in $plats) {
                foreach ($t in $chosen) {
                    if ($p -eq $hostPlatform) { Write-Output "test target=$target platform=$p type=$t mode=$mode" }
                    else { Write-Output "skip target=$target platform=$p type=$t (호스트 ${hostPlatform}에서 실행 불가)" }
                }
            }
            exit 0
        }
        $results = @(); $failed = $false; $skipped = $false
        foreach ($p in $plats) {
            if ($p -ne $hostPlatform) {
                foreach ($t in $chosen) { $results += "미실행 $p/$t`: $p 호스트가 필요" }
                $skipped = $true; continue
            }
            Confirm-Toolchain
            if ($chosen -contains 'lint') { Confirm-LintTools }
            foreach ($t in $chosen) {
                $ok = $true
                switch ($t) {
                    'lint' {
                        Info 'cargo fmt --all -- --check'
                        & $cargo fmt --all -- --check; if ($LASTEXITCODE -ne 0) { $ok = $false }
                        Info 'cargo clippy --locked --all-targets --all-features -- -D warnings'
                        & $cargo clippy --locked --all-targets --all-features @releaseFlag -- -D warnings; if ($LASTEXITCODE -ne 0) { $ok = $false }
                    }
                    'unit' { Info 'cargo test --lib --bins'; & $cargo test --locked --no-fail-fast --all-features @releaseFlag --lib --bins; if ($LASTEXITCODE -ne 0) { $ok = $false } }
                    'integration' { Info "cargo test --test '*'"; & $cargo test --locked --no-fail-fast --all-features @releaseFlag --test '*'; if ($LASTEXITCODE -ne 0) { $ok = $false } }
                    'doc' { Info 'cargo test --doc'; & $cargo test --locked --no-fail-fast --all-features @releaseFlag --doc; if ($LASTEXITCODE -ne 0) { $ok = $false } }
                }
                if ($ok) { $results += "통과 $p/$t" } else { $results += "실패 $p/$t"; $failed = $true }
            }
        }
        Err '테스트 요약:'
        foreach ($r in $results) { Err "  $r" }
        if ($failed) { exit 1 }
        if ($skipped) { Err '일부 항목을 실행하지 못했습니다. 전체 성공이 아닙니다.'; exit 4 }
    }
}
exit 0
