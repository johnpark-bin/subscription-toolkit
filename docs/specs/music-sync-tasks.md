# 음악 라이브러리 동기화 작업 보드

[음악 라이브러리 동기화 스펙](music-sync.md)을 구현하는 실행 세션이 갱신하는 문서다. 요구사항·계약은 스펙이 정본이고, 이 문서는 작업 순서·상태·완료 근거·인계만 다룬다.

## 1. 작업 방법

### 시작할 때

1. 스펙의 "0. 읽는 순서"대로 읽는다.
2. 아래 "3. 인계"와 "2. 작업 목록"에서 현재 상태를 확인한다. `진행` 상태인 작업이 있으면 그 작업의 브랜치와 남은 쟁점부터 본다.
3. 변경 전 기준으로 `./build.sh test --platform <현재 호스트>`를 실행해 결과를 "3. 인계"의 기준선에 적는다(이미 적혀 있으면 현재 `main`과 같은지만 확인).

### 작업 단위

- 작업 하나는 브랜치 하나다: `<type>/YYYY-MM-DD-music-<slug>`. [docs/git-workflow.md](../git-workflow.md)대로 최신 `main` 위로 rebase하고 검증한 뒤 `git merge --no-ff`로 병합한다. 커밋은 gitmoji 유형별로 나눈다.
- 의존성이 없는 작업은 서브에이전트에 나눠 줄 수 있다. 이때 작업마다 브랜치·worktree를 따로 쓰고, 병합은 의존 순서대로 하나씩 한다.
- push, 고객 배포, 실제 계정에 쓰는 실행은 사용자가 요청하거나 확인한 경우에만 한다.
- 스펙과 다른 구현이 필요하면 스펙을 같은 브랜치에서 먼저 고친다. 스펙 3장의 확정 사항(D1~D5)이나 범위를 바꿔야 하면 작업을 `차단`으로 두고 사용자에게 묻는다.

### 상태 갱신

- 상태 값: `대기`(시작 전) · `진행`(브랜치에서 작업 중) · `차단`(외부 조건·사용자 결정 대기) · `완료`(완료 조건 충족, `main`에 병합됨).
- 작업을 시작할 때 `진행`으로, 병합 직전에 `완료`로 바꾼다. 상태 변경은 그 작업 브랜치의 📝 커밋에 담는다(`main` 직접 커밋 금지).
- 각 작업은 자기 행과 "3. 인계"만 고친다. 병렬 브랜치의 충돌을 줄이기 위해서다.
- `완료`로 바꿀 때 "검증 근거"에 실제 실행한 명령과 결과(통과/실패 수, 미실행 항목과 사유)를 적는다. 실행하지 않은 검증을 통과로 적지 않는다.
- `차단`은 "남은 쟁점"에 막힌 이유와 풀리는 조건을 적는다.
- 이 문서는 변경 이력이 아니다. 지난 경과를 누적하지 않고 현재 상태만 유지한다. 모든 작업이 `완료`되면 남은 쟁점을 스펙 13장으로 옮기고 이 문서와 README·스펙의 링크를 같은 작업에서 삭제한다.

## 2. 작업 목록

구현 순서는 표의 위에서 아래다. "선행"이 모두 `완료`여야 시작한다. T2~T5는 T1 뒤에 병렬로 할 수 있다.

| ID | 작업 | 선행 | 상태 |
| --- | --- | --- | --- |
| T0 | 외부 사실 확인과 스펙 보정 | - | 완료 |
| T1 | 곡 모델·정규화·점수·판정(순수 로직)과 골든 픽스처 | T0 | 완료 |
| T2 | Spotify 인증(PKCE)과 토큰 저장 | T0 | 완료 |
| T3 | Spotify 클라이언트(읽기·검색·쓰기)와 오류 매핑 | T2 | 완료 |
| T4 | Spotify 내보내기 파일 파서 | T1 | 완료 |
| T5 | 브라우저 YouTube Music 읽기·검색 | T0, T1 | 완료 |
| T6 | 저장소(스냅샷·쌍·검토)와 `pull`·`match`·`review` 명령 | T1, T3, T4, T5 | 완료 |
| T7 | `plan`·`push --to ytmusic`(YouTube API, journal·쿼터) | T6 | 완료 |
| T8 | `plan`·`push --to spotify` | T6 | 완료 |
| T9 | `status`, 보관 정리, `purge` 확장 | T7, T8 | 완료 |
| T10 | 사용자 문서, 에이전트용 실행 순서, 버전 올림 | T9 | 대기 |
| T11 | 통합 회귀와 실제 계정 소량 확인 | T10 | 대기 |

### T0. 외부 사실 확인과 스펙 보정

- 할 일: 스펙 3장 "구현 전에 확인할 외부 사실"을 공식 문서와 (가능하면) 실제 세션으로 확인한다. 결과로 스펙의 가정·엔드포인트·스코프·보관 정책을 고치고, `docs/services/spotify.md` 초안(6개 절 체크리스트)을 만든다.
- 완료 조건: 확인 항목마다 결과와 출처 링크가 문서에 있다. 확인하지 못한 항목은 스펙 13장에 사유와 함께 남았다. A3의 참/거짓이 판별됐거나, 판별 불가 사유와 사용자 확인 요청이 기록됐다.
- 검증 근거: 웹 검색으로 Spotify 2026년 2월 Web API 변경(`PUT /v1/me/library`, `POST /v1/me/playlists`, `/playlists/{id}/items`, `limit=10`, Premium·5명 제한, `localhost` 금지), Spotify Developer Policy, 내보내기 JSON 구조(`YourLibrary.json`/`Playlist*.json`), `music.youtube.com` InnerTube 구조, A3 문서 근거를 확인해 `docs/specs/music-sync.md` 3장·13장과 `docs/services/spotify.md` 초안에 반영. `curl http://127.0.0.1:9222/json/version` 연결 거부로 실세션 확인 미실행.
- 남은 쟁점: 실세션 기반 `music.youtube.com` 응답 채집(T5·T11), Spotify 실앱 응답의 `item` vs `track` 필드 및 내보내기 실파일 확인(T4·T11), A3 실계정 확인(T11).

### T1. 곡 모델·정규화·점수·판정과 골든 픽스처

- 할 일: 스펙 7.1~7.4를 `src/music/`에 순수 함수로 구현한다. `tests/fixtures/music/`에 골든 픽스처를 만든다(스펙 11장의 최소 사례).
- 완료 조건: 수용 기준 5. 정규화·점수·판정 단위 테스트가 경계값(길이 3초/10초/30초, 임계값 양쪽, 후보 없음, 길이·앨범 없음)을 다룬다. I/O와 시간 의존이 없다.
- 검증 근거: `./build.sh test --platform macos` 통과(`lint`, `unit` 80[+11], `integration` 111[`music_match` 골든 13개 사례 포함], `doc` 0, 실패 0).
- 남은 쟁점: `unicode-normalization` 0.1.26 추가(유니코드 NFKC는 표준/기존 의존성으로 불가, MIT/Apache-2.0, rust-unicode 유지보수). 문자열 유사도는 직접 구현으로 의존성 미추가.

### T2. Spotify 인증과 토큰 저장

- 할 일: `stk music auth login|status|logout`. 기존 루프백·PKCE·브라우저 열기 코드를 재사용한다. `tokens/spotify.json`(0600), 만료 전 자동 갱신.
- 완료 조건: 수용 기준 2. state 불일치·거부·refresh token 없음·갱신 실패를 테스트한다. 기존 `tests/auth.rs`가 그대로 통과한다.
- 검증 근거: rebase 후 `../stk-wt-spotify-auth`에서 `./build.sh test --platform macos` 통과(`lint`, `unit` 84[+4], `integration` 124[`spotify_auth` 13, `auth` 8, `music_match` 1], `doc` 0, 실패 0). `src/auth/spotify.rs`에서 `unwrap`/`expect`/`panic!` 테스트 외 0건, `localhost`·`client_secret` 전송 없음 확인.
- 남은 쟁점: `stk music auth login|status|logout` CLI 라우팅은 T6에서 함께 배선한다. 실제 Spotify 앱 종단간 로그인은 T11에서 확인한다.

### T3. Spotify 클라이언트와 오류 매핑

- 할 일: `SpotifyApi` trait과 HTTP 구현(저장한 곡 조회/저장, 플레이리스트 목록·항목 조회, 플레이리스트 생성·항목 추가, 검색). 페이지네이션, `401`/`429`/`404`/`5xx` 처리(스펙 8장), 종료 코드 매핑.
- 완료 조건: wiremock 계약 테스트가 요청 경로·쿼리·본문·인증 헤더와 페이지네이션, 오류별 재시도·건너뜀·중단을 검증한다. 테스트용 기본 주소·재시도 지연을 환경 변수로 바꿀 수 있고 `docs/usage.md`에 적혔다.
- 검증 근거: `./build.sh test --platform macos --type lint` 통과, `tests/spotify_contract.rs` 7건 통과(`/me/tracks` 페이지네이션·unsupported 집계, `PUT /me/library` 40개 배치, `POST /me/playlists` 비공개 생성, `POST /playlists/{id}/items` 100개 배치, `GET /search` `limit=10` 제한, `404` 에디토리얼 플레이리스트 건너뜀·`item` 필드 호환, `401` 1회 갱신, `429` 종료 코드 5, `5xx` 종료 코드 1, `DELETE` 0건). 환경 변수 `STK_SPOTIFY_API_BASE`·`STK_SPOTIFY_RETRY_BASE_MS` 지원(`docs/usage.md` 기록은 T10).
- 남은 쟁점: 실제 Spotify 앱 응답의 `item` vs `track` 필드와 비소유 플레이리스트 403/404 동작은 T11에서 확인한다.

### T4. Spotify 내보내기 파일 파서

- 할 일: 디렉터리 또는 zip에서 좋아요 곡과 플레이리스트를 읽어 T1의 곡 모델로 바꾼다. 기존 `zip` 의존성과 `history` 모듈의 Takeout 읽기 방식을 참고한다.
- 완료 조건: `tests/fixtures/spotify/`의 가공 픽스처(개인정보 없음)로 정상·빈 파일·알 수 없는 필드·URI 없는 항목을 검증한다. 수용 기준 3의 `--export` 부분.
- 검증 근거: `tests/spotify_export.rs` 4건 통과(디렉터리·ZIP 동일 결과, 중복 좋아요 제거, episode/localTrack/URI 누락 `unsupported` 집계, 빈 파일·누락 경로·잘못된 JSON 오류, 결정적 플레이리스트 ID). `./build.sh test --platform macos` 병합 전 재확인.
- 남은 쟁점: 실제 Spotify 계정 내보내기 ZIP 원본과의 필드 차이는 T11에서 확인한다.

### T5. 브라우저 YouTube Music 읽기·검색

- 할 일: `src/browser/`에 `music.youtube.com` 검색, 좋아요 곡, 플레이리스트·항목 읽기 스크립트와 응답 파서를 추가한다. 페이싱·재시도는 기존 규칙, 탐지 회피 없음.
- 완료 조건: 가짜 CDP 서버 테스트로 검색 결과 파싱(곡/영상 구분, 아티스트·앨범·길이), 연속 페이지, 미로그인(종료 코드 3), 429·5xx 재시도를 검증한다. 기존 `tests/browser_cdp.rs`가 그대로 통과한다. 수용 기준 4의 읽기 부분.
- 검증 근거: rebase 후 `../stk-wt-ytmusic-browser`에서 `./build.sh test --platform macos` 통과(`lint`, `unit` 89[+5 `browser::music`], `integration` 141[`browser_music_cdp` 6, `browser_cdp` 22 포함], `doc` 0, 실패 0). `src/browser/music.rs`에 `unwrap`/`expect`/`panic!`/`unsafe` 없음 확인.
- 남은 쟁점: 실제 로그인된 Chrome `music.youtube.com` 세션 캡처·`YTMUSIC_SONGS_SEARCH_PARAMS` 실측 확인(`stk browser check`)은 T11에서 실행한다.

### T6. 저장소와 `pull`·`match`·`review`

- 할 일: `data/music/` 파일(스펙 9장), `stk music pull|match|review list|review apply`와 `--json` 출력. `cli.rs`에는 정의와 라우팅만 둔다.
- 완료 조건: 수용 기준 3, 4, 6, 7. 중단 후 재실행 시 이어서 진행함을 테스트한다. 파일 권한과 원자적 쓰기를 확인한다.
- 검증 근거: `./build.sh test --platform macos --type lint` 통과, `tests/cli.rs` 19건 통과, `tests/music_cli.rs` 3건 통과(토큰 없음 종료 코드 3, `pull --export`, `review apply` 부분 실패 종료 코드 5·멱등 재적용, `match --to spotify` 2회 실행 시 2회차 검색 0건). `stk music auth login|status|logout` CLI 라우팅도 함께 연결.
- 남은 쟁점: 없음.

### T7. `plan`·`push --to ytmusic`

- 할 일: 확정 쌍과 대상 상태로 액션을 계산하고 YouTube API로 쓴다. journal 키와 쿼터 장부는 스펙 8장. 기존 실행기를 넓힐지, 음악 전용 루프가 journal·장부만 공유할지는 스펙 10장의 기준으로 정하고 이유를 커밋 본문에 적는다.
- 완료 조건: 수용 기준 8, 9, 11, 13. `music:` 키가 섞인 journal에서 기존 `stk status`·`stk plan`·`stk push` 결과가 변하지 않음을 테스트한다.
- 검증 근거: `./build.sh test --platform macos --type lint` 통과, `tests/music_push_ytmusic.rs` 3건 통과(계획 쓰기 0건·오름차순 정렬·멱등 재실행 0건, `--budget 50` 종료 코드 4·journal 1건만 기록, `music:` 키 혼재 시 기존 `complete_counts`/`created_playlists` 불변).
- 남은 쟁점: 스펙 O2(A3 실계정 확인은 T11). 기존 `DataType`/`ActionKind`를 넓히지 않고 `src/music/push_ytmusic.rs` 전용 루프가 `Journal`·`QuotaLedger`만 공유하는 쪽으로 결정해 기존 YouTube 이전 코드 회귀 범위를 최소화했다.

### T8. `plan`·`push --to spotify`

- 할 일: 확정 쌍과 Spotify 현재 상태로 액션을 계산하고 Spotify API로 쓴다.
- 완료 조건: 수용 기준 8, 10, 11. 배치 추가 한도와 부분 실패 시 journal 기록을 테스트한다.
- 검증 근거: `./build.sh test --platform macos --type lint` 통과, `tests/music_push_spotify.rs` 2건 통과(좋아요 40개·항목 100개 배치 분할·재실행 0건·`DELETE` 0건, 2번째 배치 500 실패 시 1번째 배치만 성공 기록·2번째 배치 재시도 가능).
- 남은 쟁점: 없음.

### T9. `status`, 보관 정리, `purge` 확장

- 할 일: `stk music status`, 30일 지난 스냅샷·검토 항목 정리, `stk purge`·`--tokens` 확장.
- 완료 조건: 수용 기준 12, 13. 보관 경계(30일 직전·직후)를 주입한 시각으로 테스트한다.
- 검증 근거: `./build.sh test --platform macos --type lint` 통과, `tests/cli.rs` 19건 통과, `tests/music_status_purge.rs` 2건 통과(방향별 상태 집계, 30일 정각 유지·30일+1초 스냅샷/검토 삭제·확정 쌍 유지, `stk purge --yes`는 `data/music/` 삭제·Spotify 토큰 유지, `--tokens`는 둘 다 삭제).
- 남은 쟁점: 스펙 O5(확정 쌍 장기 보관 정책 적정성).

### T10. 사용자 문서, 에이전트용 실행 순서, 버전

- 할 일: `docs/usage.md`(명령·JSON 스키마·파일 위치·환경 변수·외부 에이전트용 단계별 실행 순서), `docs/setup.md`(Spotify 앱 등록·내보내기 요청), `docs/browser-mode.md`(`music.youtube.com`), `docs/services/spotify.md` 완성, `docs/services/README.md` 지원 현황 표, `README.md`(주요 명령·구조·문서 표), `AGENTS.md` 2·8장 확인. `Cargo.toml` 마이너 버전 올림과 `Cargo.lock` 동기화.
- 완료 조건: 수용 기준 14, 15. 문서의 명령 예시가 실제 `--help`와 일치한다.
- 검증 근거: (완료 시 기록)
- 남은 쟁점: README가 약 150줄을 넘으면 AGENTS.md 4장대로 분리한다.

### T11. 통합 회귀와 실제 계정 소량 확인

- 할 일: `main`에서 전체 검사를 다시 실행한다. 테스트와 `Cargo.toml`·`build.sh`·`build.ps1`·`scripts/`·CI diff를 확인해 기존 검증이 그대로 수집·실행되는지 본다. 사용자 확인을 받아 실제 계정으로 방향마다 소량(`--limit` 한 자릿수) 실행한다.
- 완료 조건: 수용 기준 1~15 전부. 실제 실행 결과 또는 미실행 사유가 기록됐다. 이 보드의 정리 규칙(1장 마지막 항목)을 수행했다.
- 검증 근거: (완료 시 기록)
- 남은 쟁점: 임계값 보정(스펙 O3)은 실제 라이브러리 결과를 본 뒤 한다.

## 3. 인계

세션을 끝낼 때 아래 항목을 현재 상태로 덮어쓴다(누적하지 않는다).

- 기준선(변경 전 `./build.sh test --platform macos` 결과): 통과 — `lint`, `unit` 69, `integration` 110(`auth` 8, `browser_cdp` 22, `build_entry` 9, `cli` 19, `executor` 6, `history` 13, `http_contract` 14, `likes` 4, `playlists` 5, `reconcile_api` 4, `subscriptions` 6), `doc` 0(실패 0). Linux/Windows는 현재 호스트에서 미실행.
- 진행 중인 작업과 브랜치: 없음
- 병합되지 않은 브랜치·worktree: 없음
- 다음에 할 일: T10 (문서·에이전트 실행 순서·버전 올림)
- 사용자 확인 대기: 없음
- 미실행 검증과 사유: 로그인된 Chrome(`127.0.0.1:9222`)과 Spotify 개발자 앱·내보내기 실파일 미제공으로 T0 실세션 확인 미실행(스펙 13장 O1·O2 이관).
