# 음악 라이브러리 동기화 스펙 (Spotify ↔ YouTube Music)

Spotify와 YouTube Music 사이에서 좋아요 곡과 플레이리스트를 양방향으로 복사하는 `stk music` 기능의 범위·동작 계약·수용 기준을 정한다. 이 문서는 이 대화 없이도 구현·운영할 수 있도록 쓴 정본이다.

## 0. 읽는 순서

1. [AGENTS.md](../../AGENTS.md) — 저장소 공통 규칙(언어, 브랜치·병합, 커밋, 코드, 테스트, 보안). 이 스펙보다 우선한다.
2. 이 문서 1~4장(목표, 범위, 확정/가정, 용어) → 5~9장(동작 계약) → 10~12장(영향 코드, 검증, 수용 기준).
3. 작업할 때 필요한 것만: [docs/git-workflow.md](../git-workflow.md)(브랜치·병합), [docs/browser-mode.md](../browser-mode.md)(CDP 경계), [docs/usage.md](../usage.md)(기존 명령·종료 코드·파일 위치), [docs/youtube-migration-requirements.md](../youtube-migration-requirements.md)(쿼터·오류 매핑·멱등성), [docs/services/README.md](../services/README.md)(서비스 문서 체크리스트).

## 1. 목표

- Spotify의 좋아요 곡(Liked Songs)과 플레이리스트(목록과 곡)를 YouTube Music으로, YouTube Music의 좋아요 곡과 플레이리스트를 Spotify로 복사한다.
- 두 서비스 사이에는 곡을 잇는 결정론적 식별자가 없다. 메타데이터(제목·아티스트·앨범·재생 길이·버전 표기) 기반 휴리스틱으로 후보에 점수를 매기고, 확실한 것만 자동 확정한다.
- 애매한 곡은 프로그램이 추측하지 않는다. 검토 대기 목록을 기계가 읽을 수 있는 JSON으로 내보내고, 외부에서 내린 판정을 다시 받아 반영한다.
- 반복 실행해도 안전하다. 한 번 확정한 곡 쌍과 완료한 쓰기는 다시 수행하지 않는다.

### 사용 방식

사용자는 OMP 같은 외부 에이전트 도구에 "이 툴로 계정의 곡 정보를 이관해 달라"고 요청하고, 그 에이전트가 `stk music` 명령을 차례로 호출한다. 따라서 `stk`는 다음을 만족해야 한다.

- 모든 단계가 비대화형으로 실행된다(`--yes`, 프롬프트 없음).
- 모든 단계가 `--json`으로 안정적인 스키마를 stdout에 출력한다.
- 애매한 매칭의 판정(LLM 사용 포함)은 `stk` 밖에서 이뤄진다. `stk`는 판정에 필요한 근거를 내보내고 판정 결과를 검증·저장할 뿐이다.

## 2. 범위

### 포함

| 항목 | Spotify → YouTube Music | YouTube Music → Spotify |
| --- | --- | --- |
| 좋아요 곡 | 대상에서 좋아요 표시 | Liked Songs에 저장 |
| 플레이리스트 | 같은 제목의 비공개 플레이리스트 생성 후 곡 추가 | 같은 제목의 비공개 플레이리스트 생성 후 곡 추가 |
| 곡 매칭 | 브라우저 세션으로 YouTube Music 검색 | Spotify Web API 검색 |
| 검토 흐름 | 검토 목록 내보내기, 판정 파일 반영 | 같음 |

- Spotify 읽기 입력은 두 가지다: Web API(OAuth), 계정 데이터 내보내기 파일(JSON).
- YouTube Music 쓰기는 OAuth API(`--via api`, 기본, 쿼터 장부 사용)와 브라우저 세션(`--via browser`, CDP, 쿼터 미사용) 중 실행마다 하나를 고른다. 대상 상태를 이미 읽어 둔 YouTube Music 스냅샷으로 알 수 있으면 `plan`·`push`는 스냅샷을 대상 상태로 쓴다.
- 진행 상태·남은 검토 수·남은 쓰기 수 조회, 저장 데이터 삭제(`stk purge`)를 포함한다.

### 제외

- 삭제·좋아요 취소의 전파(미러 동기화). 동기화는 **추가 전용**이다. 원본에서 지운 곡을 대상에서 지우지 않는다.
- 프로그램 내부의 LLM 호출·LLM 설정·API 키 관리.
- 팔로우한 아티스트, 저장한 앨범, 팟캐스트·에피소드, 로컬 파일, YouTube Music 업로드 곡, 재생 기록, 추천.
- 플레이리스트 메타데이터의 지속 동기화(제목·설명·커버 변경 추적), 공동 편집 권한.
- 두 방향을 한 번에 합치는 자동 양방향 병합. 방향은 실행마다 하나만 지정한다(두 방향을 차례로 실행하면 결과는 합집합이 된다).
- Spotify·YouTube Music 외 서비스.

## 3. 확정 사항과 가정

### 확정 (2026-12-20 사용자 확인)

| # | 결정 |
| --- | --- |
| D1 | Spotify 읽기는 Web API와 계정 데이터 내보내기 파일을 **둘 다** 지원한다. |
| D2 | YouTube Music 읽기·검색은 **브라우저 세션(CDP)**, 쓰기는 **OAuth API(기본)**와 **브라우저 세션(`--via browser`)**을 모두 지원한다(2026-12-20 확장). 브라우저 쓰기는 쿼터 대신 journal로 멱등성을 보장한다. |
| D3 | 동기화는 **추가 전용**이다. |
| D4 | 프로그램에 **LLM을 배선하지 않는다**. 애매한 곡은 외부 에이전트/사용자가 판정하고 `stk`는 판정을 받아 반영한다. |
| D5 | **양방향**(Spotify → YouTube Music, YouTube Music → Spotify)을 지원한다. |

### 가정 (구현 중 근거가 생기면 이 표와 관련 장을 함께 고친다)

| # | 가정 | 틀렸을 때 영향 |
| --- | --- | --- |
| A1 | 명령 이름과 옵션은 6장의 초안을 따른다. 구현 중 더 나은 형태가 있으면 바꾸되 이 문서와 `docs/usage.md`를 함께 고친다. | 문서·테스트 이름 변경 |
| A2 | YouTube 계정은 기존 `--account <source\|target>` 토큰을 재사용하고 기본값은 `target`이다. | 인증 배선 변경 |
| A3 | YouTube Data API의 좋아요(`videos.rate`)와 플레이리스트는 YouTube Music의 좋아요 곡·플레이리스트에 그대로 보인다. | 쓰기 경로 재검토(사용자 확인 필요) |
| A4 | YouTube Music 라이브러리 읽기(좋아요 곡, 플레이리스트와 곡 메타데이터)는 브라우저 세션으로 한다. API는 영상 제목·채널만 주고 좋아요는 최근 1,000개까지만 조회되기 때문이다. | 역방향 읽기 품질 저하, 범위 축소 |
| A5 | 플레이리스트는 기본으로 전부 복사하고 `--playlist`로 고를 수 있다. 다른 사람이 만든(팔로우한) 플레이리스트도 내 비공개 플레이리스트로 복사한다. | 기본 범위 조정 |
| A6 | 점수 임계값(7장)은 초깃값이다. 골든 픽스처로 보정한다. | 자동 확정 비율 변화 |
| A7 | 저장 데이터 보관은 9장 정책을 따른다(확정 쌍은 ID만 장기 보관). | 보관 정책 재설계 |
| A8 | Spotify 쓰기에는 일일 쿼터 장부를 두지 않고 `429`의 `Retry-After`만 따른다. | 페이싱 추가 |

### T0 외부 사실 확인 결과 (2026-12-20, 공식 문서·2차 자료 기반)

실제 Spotify 개발자 앱·내보내기 파일·로그인된 Chrome(`127.0.0.1:9222` 미응답)은 이 세션에 없어 문서 기준으로 먼저 확정하고, 실측이 필요한 항목은 아래 13장에 남겼다. 상세와 출처는 [docs/services/spotify.md](../services/spotify.md)에 기록했다.

- **Spotify 개발자 앱·OAuth**: 개발 모드 앱 소유자는 **활성 Spotify Premium 구독** 필수, 허용 사용자는 소유자 포함 **최대 5명**. 리다이렉트 URI에 `localhost`는 금지되며 `http://127.0.0.1:<포트>/callback`을 쓴다(PKCE는 경로 일치 시 동적 포트 허용으로 문서화됨).
- **Spotify Web API (2026년 2월 변경 반영)**:
  - 좋아요 읽기: `GET /v1/me/tracks`(`limit` 최대 50, `user-library-read`).
  - 좋아요 저장: **`PUT /v1/me/library?uris=...`**(쿼리 파라미터, 최대 **40개**, `204 No Content`, `user-library-modify`). 구 `PUT /v1/me/tracks` 대체.
  - 플레이리스트 목록: `GET /v1/me/playlists`(`playlist-read-private`, `playlist-read-collaborative`). 요약의 항목 필드는 `items`(구 `tracks`와 호환 파싱).
  - 플레이리스트 생성: **`POST /v1/me/playlists`**(`playlist-modify-private`). 구 `POST /v1/users/{user_id}/playlists` 제거.
  - 플레이리스트 항목 읽기: **`GET /v1/playlists/{id}/items`**(`limit` 최대 50). 항목 내부 곡 필드는 `item`(구 `track`과 호환 파싱). 구 `/tracks` 경로는 개발 모드에서 `403`.
  - 플레이리스트 항목 추가: **`POST /v1/playlists/{id}/items`**(JSON `uris`, 최대 100개, `playlist-modify-private`).
  - 검색: `GET /v1/search?q=...&type=track&limit=10`(개발 모드 최대 **`limit=10`**, `isrc:`·`track:`·`artist:` 필터 지원).
  - 에디토리얼·알고리즘 플레이리스트(`Discover Weekly`, `Today's Top Hits` 등)는 개발 모드 앱에서 `404` 반환(2024년 11월 변경) → 해당 플레이리스트만 건너뛰고 사유를 남긴다.
  - `429`는 `Retry-After` 헤더를 따른다.
- **Spotify Developer Terms/Policy**: 다른 서비스로의 데이터 이전은 원칙적으로 금지되나 사용자 주도 본인 데이터/플레이리스트 메타데이터 이전 예외가 있다. AI/ML 학습 금지, 최소 보관·삭제 제공(`stk purge`) 필요.
- **Spotify 계정 데이터 내보내기 구조(2차 자료 기준)**: `YourLibrary.json`(`tracks[]`: `artist`, `album`, `track`, `uri`), `Playlist*.json`(`playlists[]`: `name`, `lastModifiedDate`, `description`, `items[]`: `track.{trackName,artistName,albumName,trackUri}`, `episode`, `audiobook`, `localTrack`, `addedDate`). `duration_ms`·`isrc` 없음.
- **`music.youtube.com` 내부 엔드포인트(2차 자료 기준)**: 기존 `src/browser/page.rs`와 같은 `window.ytcfg` + `SAPISIDHASH` 방식을 `origin: https://music.youtube.com`, `clientName: WEB_REMIX`로 쓸 수 있다. `browseId`: `FEmusic_liked_videos`(좋아요 곡), `FEmusic_liked_playlists`(플레이리스트). 검색: `POST /youtubei/v1/search` (`params` 필터와 정확한 응답 필드는 실세션 확인 필요).
- **A3(API 쓰기가 YouTube Music에 보임)**: 문서상 YouTube Music은 동일 YouTube 계정의 `videoId`·좋아요(`videos.rate`)·비공개 플레이리스트를 공유한다. 단, 실계정 확인은 아직 미실행이므로 T11 소량 쓰기 전 사용자와 확인한다(O2).
- **D1~D5 영향**: 확정 사항·범위 변경 없음. 구현 진행 가능.

## 4. 용어

| 용어 | 뜻 |
| --- | --- |
| 서비스 | `spotify` 또는 `ytmusic` |
| 방향 | 원본 서비스 → 대상 서비스. `--to`로 대상을 지정하면 원본은 나머지 서비스다 |
| 곡 키 | `spotify:<track id>` 또는 `ytmusic:<video id>` |
| 라이브러리 스냅샷 | 한 서비스에서 읽은 좋아요 곡과 플레이리스트 |
| 후보 | 대상 서비스 검색 결과 중 한 곡 |
| 쌍 | 같은 곡으로 확정한 Spotify 곡 키와 YouTube Music 곡 키. 방향과 무관하게 재사용한다 |
| 검토 항목 | 자동 확정하지 못해 외부 판정을 기다리는 원본 곡과 후보 목록 |

## 5. 처리 단계

방향 하나의 전체 흐름이다. 각 단계는 독립 명령이며 파일로 이어진다. 한 명령은 서비스마다 하나의 백엔드만 쓴다(AGENTS.md 2장의 API 경로·브라우저 경로 분리).

| 단계 | 하는 일 | Spotify → YouTube Music | YouTube Music → Spotify |
| --- | --- | --- | --- |
| 1. `pull` | 원본 라이브러리를 읽어 스냅샷 저장 | Spotify Web API 또는 내보내기 파일 | 브라우저 세션 |
| 2. `match` | 쌍이 없는 원본 곡마다 대상 후보를 점수화. 대상 라이브러리 스냅샷이 있으면 그 안에서 먼저 자동 확정하고, 남은 곡만 원격 검색한다 | 로컬 YouTube Music 스냅샷 → 브라우저 세션(YouTube Music 검색) | 로컬 Spotify 스냅샷 → Spotify Web API(검색) |
| 3. `review` | 검토 항목 내보내기, 판정 파일 반영 | 네트워크 없음 | 네트워크 없음 |
| 4. `plan` | 확정 쌍과 대상의 현재 상태를 비교해 쓰기 액션 계산. 쓰기 없음 | YouTube Data API 읽기 | Spotify Web API 읽기 |
| 5. `push` | 액션 실행, journal 기록 | YouTube Data API 쓰기(쿼터 장부) | Spotify Web API 쓰기 |

- 단계는 앞 단계 산출물이 없으면 종료 코드 1과 함께 필요한 명령을 안내한다.
- `plan`·`push`는 확정 쌍이 있는 곡만 다룬다. 검토 대기·매칭 없음 곡은 건너뛰고 건수를 보고한다.
- 어느 단계든 중단 후 같은 명령을 다시 실행하면 이어서 진행한다.

## 6. 명령 계약 (초안, A1)

```text
stk music auth login [--client-id <id>] [--no-browser]     Spotify 로그인(PKCE)
stk music auth status [--json]
stk music auth logout

stk music pull --from <spotify|ytmusic> [--export <dir|zip>] [--port 9222] [--json]
stk music match --to <spotify|ytmusic> [--port 9222] [--query-hints <path>] [--limit N] [--delay-ms N] [--jitter-ms N] [--json]
stk music review list --to <spotify|ytmusic> [--json]
stk music review apply --file <path|->  [--json]
stk music plan --to <spotify|ytmusic> [--types likes,playlists] [--playlist <id|제목>]... [--account target] [--via api|browser] [--json]
stk music push --to <spotify|ytmusic> [--types likes,playlists] [--playlist <id|제목>]... [--limit N] [--budget N] [--account target] [--via api|browser] [--port 9222] [--delay-ms 3000] [--jitter-ms 1500] [--dry-run] [--yes] [--json]
stk music status [--json]
```

공통 규칙:

- 기존 규칙을 그대로 따른다: stdout은 데이터/JSON, stderr는 진행률·로그·오류. 쓰기 전 확인을 받고 `--yes`로 생략하며, 표준 입력이 TTY가 아니면 `--yes`가 필수다(없으면 종료 코드 2).
- 종료 코드는 기존 표(`docs/usage.md`)를 재사용한다: 0 성공(건너뜀·검토 대기 포함), 1 일반 오류, 2 사용법 오류, 3 인증 문제(Spotify 토큰 없음·만료, 브라우저 미로그인 포함), 4 YouTube 쿼터 예산 소진, 5 부분 실패 또는 재시도 필요(Spotify `429`가 재시도 후에도 지속되는 경우 포함).
- `pull --from spotify`는 `--export`가 있으면 파일만 읽고 네트워크를 쓰지 않는다. 없으면 Web API를 쓴다.
- `pull --from ytmusic`과 `match --to ytmusic`은 `--port`의 Chrome 세션이 필요하다. 페이싱은 기존 브라우저 경로의 `--delay-ms`·`--jitter-ms`·재시도 규칙을 따르고 탐지 회피는 넣지 않는다.
- `match`는 검색만 하고 계정에 쓰지 않는다. `--limit`은 이번 실행에서 검색할 곡 수 상한이다. `--query-hints <path>`는 외부 에이전트가 만든 JSON(`{"schema_version":1,"hints":[{"source":"spotify:...","queries":["..."],"titles":["..."],"artists":["..."]}]}`)의 로컬라이즈 검색어·별칭을 해당 곡에 적용한다. 프로그램 안에서 LLM을 호출하지 않는다.
- `push --to ytmusic`은 기존 쿼터 장부(`data/quota.json`)와 `--budget`을 공유한다. 좋아요·플레이리스트 생성·항목 추가는 각 50 units다. YouTube Data API 검색(`search.list`, 100 units)은 쓰지 않는다.
- `--via browser`는 `--to ytmusic`에서만 지원한다. 대상 상태는 저장된 YouTube Music 스냅샷(`pull --from ytmusic`)으로 계산하고(`plan`의 `quota`는 생략), 쓰기는 로그인된 Chrome 세션의 Innertube 요청으로 수행하며 쿼터 장부·`--budget`을 쓰지 않는다. 기본 페이싱은 3초 + 0~1.5초 지터다. 브라우저 프로필에 계정이 여러 개면 요청에 `X-Goog-AuthUser`(현재 세션 인덱스)를 붙이고 Studio 확인도 `?authuser=<인덱스>`로 연다.
- `--json` 출력의 최상위에는 `schema_version`(정수)을 둔다. 필드 정의는 구현과 함께 `docs/usage.md`에 문서화한다.

### `--json` 요약 필드(최소)

- `match`: `searched`, `auto_matched`, `review`, `unmatched`, `already_paired`, `remaining`.
- `plan`: `likes_to_add`, `playlists_to_create`, `items_to_add`, `skipped_no_pair`, `skipped_review`, (ytmusic) `quota.estimated_units`, `quota.estimated_days`.
- `push`: 유형별 `success`, `skipped`, `failed`, `limit_reached`.
- `status`: 방향별 곡 수(`total`, `paired`, `review`, `unmatched`, `unsearched`)와 남은 쓰기 수.

## 7. 매칭

### 7.1 곡 모델

스냅샷과 후보가 공유하는 필드: `key`, `title`, `artists`(배열), `album`, `duration_ms`, `isrc`, `kind`(`song`·`video`·`episode`·`local`·`unknown`), `added_at`. 없는 값은 생략한다. 내보내기 파일에서 온 곡은 `duration_ms`·`isrc`가 없을 수 있다.

- `kind`가 `episode`·`local`인 원본 항목은 매칭하지 않고 `unsupported`로 집계한다.
- ISRC는 YouTube Music에서 조회할 수 없으므로 점수의 근거가 아니다. Spotify 검색(`isrc:` 필터)에 쓸 수 있을 때만 쓰고, 그 밖에는 중복 제거 보조 정보로만 둔다.

### 7.2 정규화 (순수 함수)

- 유니코드 호환 정규화(NFKC), 소문자화, 구두점·중복 공백 제거, `&`/`and`/`,`/`x`/`feat.`/`ft.`/`with`로 이어진 아티스트 분리.
- 제목에서 괄호·대시 뒤 수식어를 본제목과 분리한다: `(feat. X)`, `- Remastered 2011`, `(Official Video)`, `[MV]`, `(Live at …)` 등.
- 수식어에서 버전 태그 집합을 뽑는다: `live`, `remix`, `acoustic`, `instrumental`, `karaoke`, `cover`, `sped_up`, `slowed`, `remaster`, `demo`, `edit`(radio edit 등). `remaster`와 영상 표기(`official video`, `mv`, `audio`, `lyrics`)는 같은 녹음으로 취급해 감점하지 않는다.
- YouTube 영상형 결과의 `아티스트 - 제목` 형태 제목과 채널명 접미사(` - Topic`, `VEVO`)를 처리한다.

### 7.3 점수 (0.0~1.0, 순수 함수)

| 신호 | 가중 | 기준 |
| --- | --- | --- |
| 본제목 유사도 | 0.40 | 정규화한 본제목의 토큰 집합 유사도와 편집 거리 유사도 중 큰 값 |
| 아티스트 일치 | 0.30 | 원본 아티스트 중 후보에 있는 비율. 첫 번째(대표) 아티스트가 일치하면 최소 0.7 |
| 재생 길이 | 0.20 | 차이 ≤ 3초 1.0, ≤ 10초 0.6, ≤ 30초 0.2, 초과 0.0. 한쪽 길이가 없으면 이 신호를 빼고 나머지를 재정규화 |
| 앨범 유사도 | 0.10 | 정규화한 앨범명 유사도. 한쪽이 없으면 빼고 재정규화 |

보정:

- 버전 태그가 다르면(예: 원본 스튜디오 / 후보 `live`) 0.5를 곱한다.
- 후보 `kind`가 `song`이 아니면 0.9를 곱한다.
- 각 후보에는 사람이 읽을 근거(`reasons`: 신호별 값과 적용한 보정)를 붙인다. 검토 목록에 그대로 나간다.

### 7.4 판정

| 결과 | 조건(초깃값, A6) | 처리 |
| --- | --- | --- |
| 자동 확정 | 1위 점수 ≥ 0.85 그리고 (2위와의 차 ≥ 0.05 또는 후보가 하나) | 쌍으로 저장(`decided_by: heuristic`) |
| 검토 | 1위 점수 ≥ 0.50이지만 자동 확정 조건 미달 | 상위 후보(최대 5개)와 근거를 검토 항목으로 저장 |
| 매칭 없음 | 후보 없음 또는 1위 점수 < 0.50 | 검토 항목으로 저장하되 `candidates`가 비거나 낮은 점수임을 표시. 외부 판정으로 대상 곡 키를 직접 지정할 수 있다 |

- 임계값과 가중은 한 곳의 상수로 둔다. 설정 파일·옵션으로 노출하지 않는다(필요해지면 추가).
- 대상 스냅샷(같은 서비스의 `library.json`)이 있으면 원본 곡의 본제목 토큰이 겹치는 대상 곡을 로컬 후보로 먼저 점수화한다. 자동 확정 조건을 만족하면 원격 검색 없이 쌍으로 저장한다(`local_matched`로 집계). 그 밖에는 원격 검색 결과와 로컬 후보를 합쳐 판정한다. 이렇게 하면 이미 대상에 있는 곡을 다시 찾거나 다시 쓰는 작업을 줄인다.
- 대상 검색어는 `대표 아티스트 + 본제목`을 기본으로 하고, 결과가 없으면 `본제목`만으로 한 번 더 검색한다. `--query-hints`의 힌트 쿼리가 있으면 합쳐 중복 제거 후 곡당 최대 3회 검색한다. Spotify 검색은 원본에 ISRC가 있으면 `isrc:` 조회를 먼저 한다(YouTube Music 원본에는 ISRC가 없으므로 실제로는 대부분 건너뛴다).
- YouTube Music 검색 응답은 UI와 같은 필터 없는 응답과 `노래`(Songs) 필터 응답을 함께 받아 `videoId` 기준으로 병합한다. 한쪽 응답에만 있는 공식 곡도 후보로 남기고, 같은 `videoId`는 `Song`(`MUSIC_VIDEO_TYPE_ATV`)과 더 풍부한 메타데이터를 보존한다. 최상단 카드(`musicCardShelfRenderer`)의 `videoId`·`musicVideoType`은 `title.runs`뿐 아니라 `onTap`·`navigationEndpoint`·`overlay`에서도 읽는다.
- 검색 쿼리별 후보는 `videoId` 기준으로 합치고, 자동 확정이 확보된 경우에만 다음 쿼리 검색을 조기 종료한다. 첫 쿼리가 무관한 결과만 반환해도 다음 쿼리를 실행한다.
- 검색만으로 자동 확정되지 않으면 같은 응답의 앨범 카드(`MPREb...`) 중 원본 앨범·아티스트와 일치하는 공식 앨범(최대 2개, 노래방·트리뷰트 제외)을 `browse`해 수록곡을 후보에 병합한다. 앨범 행에 아티스트/앨범이 비어 있으면 헤더·카드 메타데이터로 채운다.
- 검색 힌트의 제목·아티스트 별칭은 원본 메타데이터를 지우지 않고 괄호 별칭으로 함께 보존한다. 점수 계산은 원본/별칭 중 일치하는 쪽의 최댓값을 쓴다.
- 이미 쌍이 있거나 판정이 끝난(거절 포함) 원본 곡은 다시 검색하지 않는다.

### 7.5 검토 계약

`stk music review list --to <대상> --json` 출력(요지):

```json
{
  "schema_version": 1,
  "to": "ytmusic",
  "items": [
    {
      "source": { "key": "spotify:TRACK_ID", "title": "…", "artists": ["…"], "album": "…", "duration_ms": 215000 },
      "state": "review",
      "candidates": [
        { "key": "ytmusic:VIDEO_ID", "title": "…", "artists": ["…"], "album": "…", "duration_ms": 214000, "kind": "song", "score": 0.78, "reasons": ["title 0.92", "artist 1.00", "duration 1.00", "version: live ×0.5"] }
      ]
    }
  ]
}
```

`stk music review apply --file <path|->` 입력:

```json
{
  "schema_version": 1,
  "decisions": [
    { "source": "spotify:TRACK_ID", "action": "accept", "target": "ytmusic:VIDEO_ID" },
    { "source": "spotify:OTHER_ID", "action": "reject" }
  ]
}
```

- `accept`는 쌍을 저장한다(`decided_by: review`). `target`은 후보 목록에 없는 곡 키여도 된다. 형식(서비스 접두사, ID 문자 집합)만 검증한다.
- `reject`는 "대응 곡 없음"으로 기록한다. 이후 `match`가 다시 검색하지 않고 `plan`·`push`가 건너뛴다.
- 알 수 없는 `source`, 형식 오류, 방향이 맞지 않는 `target`은 그 항목만 거부하고 결과에 사유를 싣는다. 하나라도 거부되면 종료 코드 5, 유효한 판정은 반영한다.
- 같은 파일을 다시 적용해도 결과가 같다(멱등).
- 한글·영문 표기 차이(예: 같은 아티스트의 현지어/로마자 이름)처럼 휴리스틱이 풀 수 없는 경우가 이 흐름의 주 대상이다.

## 8. 계획과 쓰기

- **좋아요**: 원본 좋아요 곡 중 쌍이 있고 대상에 아직 없는 곡을 추가한다. 원본의 추가 시각 오름차순으로 써서 대상에서도 최근 순서가 유지되게 한다. YouTube API의 좋아요 조회는 최근 1,000개까지만 보이므로, 그보다 오래된 기존 좋아요는 journal로만 중복을 막는다(journal이 없으면 이미 좋아요한 곡에 50 units를 다시 쓸 수 있고 결과는 무해하다).
- **플레이리스트**: 대상 플레이리스트는 (1) journal에 기록된 원본→대상 ID 매핑, (2) 없으면 제목이 정확히 같은 내 플레이리스트 순으로 찾고, 없으면 비공개로 만든다. 곡은 원본 순서대로 뒤에 추가한다. 이미 있는 곡은 추가하지 않는다. 재사용한 플레이리스트의 기존 순서는 바꾸지 않는다.
- **journal 키**(기존 `data/journal.jsonl` 공유, 기존 키와 충돌하지 않는 접두사):
  - `music:<대상>:like:<대상 곡 ID>`
  - `music:<대상>:playlist:<원본 플레이리스트 키>` (`detail`에 대상 플레이리스트 ID)
  - `music:<대상>:playlist-item:<원본 플레이리스트 키>:<대상 곡 ID>`
- 성공·건너뜀은 즉시 기록하고, 실패는 다음 실행에서 재시도한다(기존 7장 멱등성 규칙과 같음).
- **YouTube 쪽 오류**: 기존 오류 매핑을 그대로 따른다(`quotaExceeded` 중단·종료 코드 4, `videoNotFound` 건너뜀, `playlistContainsMaximumNumberOfVideos` 남은 항목 건너뜀 등).
- **Spotify 쪽 오류**: `401`은 토큰 1회 갱신 후 재시도·실패 시 종료 코드 3, `429`는 `Retry-After`만큼 기다려 최대 3회 재시도 후 종료 코드 5, `404`(곡·플레이리스트 없음)는 건너뜀, `5xx`는 지수 백오프 3회 후 실패(종료 코드 1). 오류 메시지는 한국어로 쓰고 원인 코드를 그대로 포함한다.
- 기존 `stk status`·`stk plan`·`stk push`·`stk migrate`의 출력과 집계는 `music:` 키 때문에 달라지면 안 된다.

## 9. 저장 데이터와 보안

기본 루트(`STK_HOME`) 아래:

```text
tokens/spotify.json                Spotify 토큰(0600). client_id, refresh token, access token, 만료 시각
data/music/spotify/library.json    Spotify 라이브러리 스냅샷
data/music/ytmusic/library.json    YouTube Music 라이브러리 스냅샷
data/music/pairs.json              확정 쌍과 거절 판정
data/music/review.json             검토 항목(후보·점수·근거 포함)
data/journal.jsonl, data/quota.json  기존 파일 공유
```

- Spotify 인증은 PKCE를 쓰므로 client secret을 저장하지 않는다. `client_id`는 `--client-id` 또는 저장된 토큰 파일에서 읽는다. 코드에 하드코딩하지 않는다.
- 파일·디렉터리 권한, 원자적 쓰기, 동시 실행 잠금(`data/.lock`)은 기존 `Paths` 규칙을 따른다.
- 보관(A7): 스냅샷과 검토 항목(후보 메타데이터 포함)은 30일이 지나면 다음 실행에서 삭제하고 다시 읽게 한다. 확정 쌍과 거절 판정은 곡 키와 판정 정보(`decided_by`, 시각, 점수)만 보관하고 제목 등 메타데이터는 넣지 않는다.
- `stk purge`는 `data/music/` 전체를 지우고, `stk purge --tokens`는 `tokens/spotify.json`도 지운다.
- 로그에 토큰, 이메일, 전체 응답을 남기지 않는다. 스냅샷·쌍·검토 파일, Spotify 내보내기 원본은 커밋하지 않는다. 픽스처는 가공한 곡 정보만 쓴다.
- 브라우저 경로의 약관·계정 위험은 [docs/browser-mode.md](../browser-mode.md)의 경계와 같다. `music.youtube.com`에 대한 내용을 그 문서에 추가한다.

## 10. 영향받는 코드와 의존 관계

현재 구조 기준이다. 줄 번호는 작성 시점 값이므로 작업 전에 다시 확인한다.

| 대상 | 변경 | 주의할 회귀 |
| --- | --- | --- |
| `src/music/`(신규) | 곡 모델, 정규화, 점수·판정, 쌍·검토 저장소, 계획. 순수 로직과 I/O 분리 | - |
| `src/spotify/`(신규) | `SpotifyApi` trait, HTTP 클라이언트, 모델, 오류 매핑, 내보내기 파서 | - |
| `src/cli.rs` | `Command`에 `Music` 추가와 라우팅만. 처리 로직은 `music` 모듈에 둔다(`cli.rs`는 이미 1,900줄). `purge_command`(1834행 부근)에 `data/music/`·Spotify 토큰 추가 | 기존 명령 도움말·purge 동작(`tests/cli.rs`) |
| `src/lib.rs` | 모듈 등록 | - |
| `src/paths.rs` | 음악 데이터·Spotify 토큰 경로 | 권한·레이아웃 테스트 |
| `src/error.rs` | Spotify 오류의 종료 코드 매핑. `AppError::Api`는 YouTube `ApiError` 전용이다 | `exit_codes_match_contract` |
| `src/auth/oauth.rs`, `src/auth/store.rs` | 루프백 콜백·브라우저 열기·PKCE 재사용. `Account`(`source`/`target`)는 YouTube 전용이므로 Spotify 토큰은 별도 파일·타입으로 둔다 | `tests/auth.rs`, YouTube 로그인 흐름 |
| `src/youtube/mod.rs` | `YouTubeApi`의 기존 메서드(`list_liked_videos`, `list_playlists`, `list_playlist_items`, `create_playlist`, `add_playlist_item`, `like`)로 충분하다. 검색 메서드를 추가하지 않는다 | `tests/http_contract.rs`, `tests/support` 가짜 구현 |
| `src/browser/`(`cdp.rs`, `page.rs`, `music.rs`, `music_write.rs`) | `music.youtube.com` 검색·라이브러리 읽기 스크립트와 응답 파서, `www.youtube.com` Innertube 쓰기 클라이언트(`CdpYtMusicWriter`), `X-Goog-AuthUser` 헤더, Studio `authuser` 계정 확인 | `tests/browser_cdp.rs`, `tests/browser_music_cdp.rs`, 기존 `browser` 명령 |
| `src/music/push_ytmusic_browser.rs` | 브라우저 쓰기 인터페이스(`YtMusicBrowserWriter`), 스냅샷→대상 상태 변환, journal 기반 실행기 | `tests/music_push_browser.rs` |
| `src/migrate/`(`journal.rs`, `quota.rs`, `executor.rs`, `model.rs`, `status.rs`) | journal·쿼터 장부 재사용. `DataType`·`ActionKind`를 넓히면 `status`·`progress`·`complete_counts`·직렬화에 영향이 가므로, 넓히기 전에 음악 전용 실행 루프가 journal·장부만 공유하는 쪽과 비교해 변경이 작은 쪽을 고른다 | `tests/executor.rs`, `tests/likes.rs`, `tests/playlists.rs`, `tests/subscriptions.rs`, `stk status` 출력 |
| `Cargo.toml` | 새 의존성 후보: 유니코드 정규화(`unicode-normalization`), 문자열 유사도(`strsim`). AGENTS.md 3장 조건을 확인하고 커밋 본문에 이유를 적는다. 유사도는 직접 구현이 짧으면 의존성을 넣지 않는다 | `Cargo.lock` 동기화, `--locked` 빌드 |
| 문서 | `docs/usage.md`, `docs/setup.md`, `docs/browser-mode.md`, `docs/services/README.md`, 신규 `docs/services/spotify.md`, `README.md`(주요 명령·구조·문서 표), `AGENTS.md`(2·8장 표현이 구현과 어긋나면) | 상대 링크 유효성 |

의존 관계: 매칭 순수 로직 → (Spotify 인증 → Spotify 클라이언트), (브라우저 YouTube Music 읽기·검색) → `pull`/`match`/`review` → `plan`/`push` → 상태·정리 → 문서·버전.

## 11. 회귀 검증

- 진입점: `./build.sh test --platform <현재 호스트>`. 변경 전 기준 결과를 먼저 기록하고, 작업마다 다시 실행한다.
- 실제 네트워크를 쓰지 않는다. Spotify HTTP는 wiremock, 브라우저는 기존 가짜 WebSocket 서버(`tests/browser_cdp.rs`) 방식, 내보내기 파일은 `tests/fixtures/spotify/`의 가공 픽스처, 매칭은 `tests/fixtures/music/`의 골든 픽스처를 쓴다.
- 골든 픽스처: 원본 곡과 후보 목록, 기대 판정(자동 확정/검토/매칭 없음, 기대 1위)을 담는다. 최소 포함 사례: 동일 곡, 리마스터 표기, `feat.` 표기 차이, 라이브 vs 스튜디오, 리믹스, 커버·노래방, 같은 제목 다른 아티스트, 영상형 결과(`아티스트 - 제목 (Official Video)`), ` - Topic` 채널, 한글/로마자 아티스트 표기 차이(검토로 가야 함), 길이 없는 원본(내보내기 파일).
- 시간은 주입한다(`now`). 페이싱 지터는 시드를 고정한다. `STK_HOME`은 임시 디렉터리로 둔다.
- 기존 기능 보호: `music:` journal 키가 섞인 상태에서 `stk status`·`stk plan`·`stk push`의 출력과 집계가 변하지 않음을 테스트로 확인한다. `stk purge` 기존 동작도 유지한다.
- 실제 계정 확인(자동 테스트 아님): 브라우저 경로를 바꿨으므로 `stk browser check --port <포트>`와 소량(`--limit` 한 자릿수) 실행을 한다. 로그인된 Chrome이나 Spotify 앱이 없으면 미실행 사유를 작업 보드에 남긴다. 실제 계정에 쓰는 실행은 사용자 확인을 받은 뒤에만 한다.
- 브라우저 쓰기 경로는 가짜 CDP·가짜 `YtMusicBrowserWriter`로 likes/playlist 생성/항목 추가, `--limit`, journal 재개·매핑 재사용, 건너뜀·실패·인증(종료 코드 3)·재생목록 상한을 검증한다(`tests/browser_music_cdp.rs`, `tests/music_push_browser.rs`). `--via browser` 계획·dry-run이 CDP나 쿼터 없이 동작하는지도 CLI 테스트로 확인한다.

## 12. 수용 기준

1. `./build.sh test --platform <현재 호스트>`가 통과하고 기존 테스트가 삭제·약화·제외되지 않았다.
2. `stk music auth login` 후 `stk music auth status --json`이 로그인 상태를 보여주고, 토큰이 없을 때 음악 명령은 종료 코드 3과 재로그인 안내를 낸다.
3. `stk music pull --from spotify`가 Web API(wiremock)와 `--export`(픽스처) 두 입력에서 같은 구조의 스냅샷을 만든다. 에피소드·로컬 파일은 `unsupported`로 집계된다.
4. `stk music pull --from ytmusic --port <포트>`가 가짜 CDP 서버 응답에서 좋아요 곡과 플레이리스트 스냅샷을 만든다.
5. 골든 픽스처의 모든 사례가 기대 판정과 일치한다. 라이브·리믹스·커버가 스튜디오 원곡으로 자동 확정되는 사례가 없다.
6. `stk music match`를 두 번 실행하면 두 번째 실행의 검색 요청이 0건이다.
7. `stk music review list --json` 출력으로 만든 판정 파일을 `review apply`에 넣으면 `accept`는 쌍으로, `reject`는 거절로 저장되고, 같은 파일을 다시 넣어도 상태가 같다. 잘못된 항목이 섞이면 종료 코드 5와 항목별 사유가 나오고 유효한 항목은 반영된다.
8. `stk music plan --to <대상> --json`은 쓰기 요청을 보내지 않고, 대상에 이미 있는 곡과 쌍이 없는 곡을 뺀 액션 수를 낸다.
9. `stk music push --to ytmusic --yes`는 좋아요·플레이리스트 생성·항목 추가를 수행하고, 다시 실행하면 쓰기 0건이다. `--budget 50`에서 두 번째 쓰기는 종료 코드 4로 멈추고 journal에는 첫 액션만 남는다.
10. `stk music push --to spotify --yes`는 곡 저장·플레이리스트 생성·항목 추가를 수행하고, 다시 실행하면 쓰기 0건이다. `429`는 `Retry-After`를 따른다.
11. 어떤 음악 명령도 대상·원본 계정에서 삭제 요청을 보내지 않는다(테스트에서 요청 메서드·경로로 확인).
12. `stk purge --yes` 뒤 `data/music/`이 없고, `--tokens`를 주면 `tokens/spotify.json`도 없다. 기존 YouTube 토큰·데이터 삭제 동작은 그대로다.
13. 음악 기능을 쓰지 않는 기존 명령의 출력·종료 코드가 변경 전과 같다.
14. `docs/usage.md`, `docs/setup.md`, `docs/browser-mode.md`, `docs/services/spotify.md`, `docs/services/README.md`, `README.md`가 갱신됐고 상대 링크가 모두 유효하다. `docs/usage.md`에 외부 에이전트가 따라 할 단계별 실행 순서와 JSON 스키마가 있다.
15. `Cargo.toml` 개발 버전이 마이너로 한 번 올랐고 `Cargo.lock`이 동기화됐다.
16. `stk music pull --from ytmusic`으로 저장한 대상 라이브러리를 `match`가 먼저 사용하고(검색 0회로 자동 확정), `plan`/`push --via browser`가 CDP·스냅샷만으로 동작하며 journal 밖의 YouTube API 쓰기·쿼터 소모가 없다.

## 13. 미결 사항

| # | 쟁점 | 현재 처리 | 결정 주체 |
| --- | --- | --- | --- |
| O1 | 실세션·실제 파일 확인(Spotify 앱 등록/응답 필드 `item` vs `track`, 실제 내보내기 JSON, `music.youtube.com` 검색 `params` 및 응답 구조) | 2026-12-20 실계정 확인: Spotify OAuth·Web API pull(좋아요 777·플레이리스트 13) 성공, YouTube Music 라이브러리 CDP pull(좋아요 771·플레이리스트 16) 성공. 다중 계정 Chrome 프로필에서는 `X-Goog-AuthUser`(SESSION_INDEX) 헤더가 필요함을 확인해 반영했다. 실제 Spotify 개발 모드 refresh token 7일 만료·내보내기 실파일은 미확인 | 실행 세션 |
| O2 | A3가 실제 계정에서도 참인지(문서상 참) | 실제 계정 소량 쓰기 전 사용자 확인 필요 | 사용자 |
| O3 | 자동 확정 임계값(0.85/0.05/0.50)의 적정성 | 골든 픽스처와 실제 라이브러리 소량 실행으로 보정 | 실행 세션 |
| O4 | 팔로우한 타인 플레이리스트를 기본 포함할지(A5) | 기본 포함, `--playlist`로 선택 | 사용자(이견 있으면) |
| O5 | 확정 쌍의 장기 보관이 YouTube·Spotify 정책에 맞는지(A7) | ID와 판정 정보만 보관 | T0 확인 후 실행 세션 |
| O6 | 제목이 같은 플레이리스트가 대상에 여러 개일 때 | 가장 먼저 조회된 하나를 재사용하고 경고 | 실행 세션 |
