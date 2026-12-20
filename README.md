# subscription-toolkit

구독 계정 관리 도구 모음. 단일 바이너리 `stk`로 제공하는 Rust CLI다.

첫 기능은 YouTube 계정 이전이다. 원본 계정의 구독, 플레이리스트와 항목, 좋아요를 대상 계정으로 복사하고, Google Takeout 시청기록을 분석해 리포트와 비공개 플레이리스트를 만든다. 원본 계정의 데이터는 삭제하지 않는다. 모든 작업은 대상 계정으로의 복사다.

## 요구 사항

- Rust 툴체인 1.100.1(`rust-toolchain.toml` 고정, rustup 사용 시 이 버전이 설치돼 있어야 함). rustup 없이 쓰면 `Cargo.toml`의 `rust-version`(1.96) 이상
- Google Cloud 프로젝트의 OAuth 데스크톱 클라이언트(`youtube.force-ssl` 스코프)
- 원본/대상 두 계정 각각의 YouTube 채널
- Google Takeout 시청기록(선택, `history` 명령에만 필요)

준비 절차는 [docs/setup.md](docs/setup.md)를 따른다.

## 빌드와 설치

모든 호스트에서 같은 명령·옵션·기본값을 쓴다. macOS·Linux는 `./build.sh`, Windows는 `.\build.ps1`이다.

```text
<스크립트> <build|run|install|clean|test> [--platform <p>] [--mode dev|release] [옵션]
```

| 명령 | 하는 일 | 산출물·경로 |
| --- | --- | --- |
| `build` | `cargo build --locked` | `target/debug/stk`(dev), `target/release/stk`(release). Windows는 `stk.exe` |
| `run` | 최신 산출물이 있으면 재빌드 없이 실행, 없거나 오래됐으면 빌드 후 실행 | stk 인자는 `--` 뒤(PowerShell은 `'--'`) |
| `install` | 산출물을 사용자 경로로 복사(`--dir`로 변경) | `~/.local/bin/stk`, Windows `%LOCALAPPDATA%\Programs\stk\stk.exe` |
| `clean` | `--scope intermediate\|output\|all`(필수). 선택한 모드의 빌드 파일만 삭제, 이미 없으면 성공 | 소스·`Cargo.lock`·cargo 캐시·설치본·`STK_HOME`은 보존 |
| `test` | 회귀 테스트. `--type lint,unit,integration,doc`, `--target stk`, `--platform` 조합 | 다른 OS 항목은 '미실행'으로 표시하고 종료 코드 4 |

- 기본값: `--mode dev`. `--platform`을 생략하면 `test`는 macos·linux·windows 전체, 나머지 명령은 현재 호스트를 쓴다. 교차 빌드는 지원하지 않는다.
- 지원 조합: 대상 `stk`, 형식 `bin`뿐이다. 서버·.app·모바일 앱이 없어 `--format app|dmg|docker`, `--push`, `--device`, `--platform android|ios`는 사용법 오류(종료 코드 2)로 끝난다.
- 자동 해소 범위: rustup이 있으면 `rust-toolchain.toml`의 툴체인을 이 프로세스에서만 강제하고(`RUSTUP_TOOLCHAIN` 무시, 자동 설치 끔), 의존성은 `--locked`로 `Cargo.lock`대로 내려받는다. 툴체인·구성 요소 설치, 잠금 파일 갱신, 전역 설정 변경은 하지 않고, 부족하면 요구값·감지값·해결 명령을 출력한 뒤 종료 코드 3으로 끝난다.
- `--help`와 `--dry-run`(선택 결과만 출력)은 도구가 없어도 동작한다. `clean`은 cargo가 필요 없다.
- 종료 코드: 0 성공, 1 실행·테스트 실패, 2 잘못된 옵션·미지원 조합, 3 의존성 누락·불일치, 4 일부 미실행.

```bash
./build.sh build --mode release
./build.sh run -- auth status
./build.sh install --mode release           # 스케줄러용 절대 경로를 출력
./build.sh clean --scope all --mode release
./build.sh test --platform macos            # 현재 호스트 전체 스위트(CI와 같음)
./build.sh test --type unit,integration
```

```powershell
.\build.ps1 build --mode release
.\build.ps1 run '--' auth status
.\build.ps1 test --platform windows
```

## 주요 명령

| 목적 | 명령 |
| --- | --- |
| 로그인/상태 | `stk auth login --account source`, `stk auth status` |
| 계획 확인 | `stk plan [--refresh] [--json]` |
| 실행 | `stk push <subscriptions\|playlists\|likes\|all> [--yes]`, `stk migrate --yes` |
| 진행/쿼터 | `stk status`, `stk quota show`, `stk quota sync --used <콘솔값>` |
| 시청기록 | `stk history import --takeout <zip>`, `stk browser history --port 9222 --yes` |
| 브라우저 세션 | `stk browser check --port 9222`, `stk browser reconcile --target-port 9222` |
| 음악 동기화 | `stk music pull --from spotify`, `stk music pull --from ytmusic --port 9222`, `stk music match --to ytmusic --port 9222`, `stk music push --to ytmusic --via browser --port 9222 --yes` |
| 정리 | `stk purge [--tokens] --yes` |

전체 옵션, 종료 코드, 쿼터·재개 규칙, 파일 위치는 [docs/usage.md](docs/usage.md)에 있다. 브라우저(CDP) 백엔드는 [docs/browser-mode.md](docs/browser-mode.md), 무인 반복 실행은 [docs/automation.md](docs/automation.md)를 따른다.

## 구조

| 경로 | 역할 |
| --- | --- |
| `src/cli.rs` | 명령 정의와 라우팅 |
| `src/auth/` | OAuth 로그인, 토큰 저장 |
| `src/youtube/` | API 클라이언트, 모델, 오류 매핑 |
| `src/migrate/` | 계획, 실행기, journal, 쿼터, 진행률 |
| `src/history/` | Takeout 파싱, 리포트, 플레이리스트 |
| `src/music/` | 음악 매칭(정규화·점수·판정), 저장소, 양방향 계획·실행·상태 |
| `src/spotify/` | Spotify 내보내기 파서, Web API 클라이언트·모델·오류 매핑 |
| `src/browser/` | CDP 클라이언트, 브라우저 기반 동기화·YouTube Music 읽기/검색 |
| `build.sh`, `build.ps1` | 공통 빌드·실행·설치·정리·테스트 진입점 |
| `scripts/` | 브라우저(CDP용 Chrome) 실행 도우미 |
| `tests/` | 종단간·HTTP 계약 테스트, 픽스처 |

## 문서

| 문서 | 내용 |
| --- | --- |
| [docs/usage.md](docs/usage.md) | 전체 명령, 종료 코드, 쿼터와 재개, 파일 위치, 환경 변수 |
| [docs/setup.md](docs/setup.md) | Google Cloud/OAuth 준비, 로그인, Takeout 내보내기, 문제 해결 |
| [docs/browser-mode.md](docs/browser-mode.md) | CDP 브라우저 세션 실행(준비·경계·한계·문제 해결) |
| [docs/services/README.md](docs/services/README.md) | 서비스별 문서 허브와 새 서비스 문서 규칙 |
| [docs/services/youtube.md](docs/services/youtube.md) | YouTube 전처리 체크리스트와 일일 실행 전략 |
| [docs/services/spotify.md](docs/services/spotify.md) | Spotify 전처리·한도·인증·오류·약관 위험 |
| [docs/youtube-migration-requirements.md](docs/youtube-migration-requirements.md) | 이전 가능/불가능 범위, 쿼터 계산, 보관 정책, 오류 |
| [docs/specs/music-sync.md](docs/specs/music-sync.md) | Spotify ↔ YouTube Music 음악 라이브러리 동기화 스펙 |
| [docs/music-sync-lessons.md](docs/music-sync-lessons.md) | 음악 동기화 작업 기록, 장애 원인, 재사용 진단 체크리스트 |
| [docs/automation.md](docs/automation.md) | cron/launchd 무인 반복 실행과 안전장치 |
| [docs/git-workflow.md](docs/git-workflow.md) | 브랜치·커밋·병합 절차와 병합 후 정리 |
| [AGENTS.md](AGENTS.md) | 저장소 운영 규칙(지침 정본, 커밋·병합 금지 사항, 버전, 테스트, 보안) |

## 개발

`./build.sh test --platform <현재 호스트>`가 CI와 같은 검사(fmt, clippy, 단위·통합·doc 테스트)를 실행한다. 테스트는 실제 네트워크를 쓰지 않는다. HTTP는 wiremock, Takeout은 `tests/fixtures/takeout/`의 픽스처를 사용하며, 모든 테스트는 임시 `STK_HOME`에서 실행된다.