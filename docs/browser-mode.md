# 브라우저 세션 실행(CDP)

`stk browser`는 OAuth API 대신 **사용자가 직접 로그인한 Chrome**에 DevTools Protocol(CDP)로 붙어, 동기화 요청을 페이지 컨텍스트에서 실행하는 별도 백엔드다. 기존 OAuth 경로(`stk plan`/`stk push`/`stk migrate`)는 그대로 동작하며 서로 독립적이다.

## 경계와 위험

- 이 모드는 YouTube 웹앱이 쓰는 내부 엔드포인트를 호출한다. YouTube 서비스 약관은 자동화된 접근을 금지하고, 공식 자동화 경로는 YouTube Data API(OAuth)다. **약관 위반과 계정 제재 위험은 사용자 몫**이며, 대상 계정에는 일회용 계정을 쓰는 편이 안전하다.
- 지문 위장, 자동화 탐지 우회, 사람처럼 보이는 행동 위장은 구현하지 않는다. 실제 Chrome에 그대로 붙어 요청만 자동화한다.
- 과도한 요청을 피하기 위한 페이싱만 넣었다. 액션 간격은 `--delay-ms`(기본 3000ms)에 `--jitter-ms`(기본 1500ms) 범위의 무작위 지터를 더해 요청이 일정 간격으로 몰리지 않게 한다. 429/5xx는 5s·10s·20s로 재시도한다. 이는 속도 제한 완화용이며, 지문·행동 위장은 하지 않는다.

## 준비

1. **별도 프로필**로 Chrome을 실행한다(평소 프로필과 섞지 않는다). 저장소의 도우미 스크립트를 쓰면 경로·포트·프로필이 고정된다.

```bash
scripts/browser-chrome.sh              # 포트 9222, 프로필 ~/.config/subscription-toolkit/chrome-target
PORT=9223 scripts/browser-chrome.sh    # 원본 계정용 등 다른 포트
```

직접 실행하려면:

```bash
"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" \
  --remote-debugging-port=9222 \
  --user-data-dir="$HOME/.config/subscription-toolkit/chrome-target" \
  --no-first-run
```

2. 열린 Chrome에서 **대상 계정으로 직접 로그인**하고 탭을 하나 열어 둔다.
3. 같은 방식으로 원본 계정용 Chrome을 다른 포트(예: 9223)와 다른 프로필로 띄울 수 있다. `browser sync`에는 대상 포트만 필요하다.
4. 포트는 `127.0.0.1`에만 열린다. 외부에 노출하지 말고, 사용이 끝나면 Chrome을 종료한다.

## 확인

```bash
stk browser check --port 9222
stk browser check --port 9222 --expect-channel UCVxgiGLgVg7dHfz36aMRqRg
```

- 출력: `브라우저 확인: 채널 UC... · 로그인됨 · 세션 0`
- 로그인하지 않았으면 종료 코드 3과 함께 재로그인 안내가 나온다.
- `--expect-channel`을 주면 다른 계정에 로그인한 경우 중단한다.
- 채널 ID는 `studio.youtube.com`(채널 단위 페이지)에서 확인한 뒤, 요청 실행을 위해 `www.youtube.com`으로 돌아온다. 일반 시청 페이지의 `ytcfg`에는 `CHANNEL_ID`가 없기 때문이다.
- Electron 앱(예: Obsidian)의 DevTools 포트에 붙으면 "Electron 앱입니다"로 즉시 실패한다.

## 실행

계획은 기존 읽기 경로로 만든다(원본 데이터는 OAuth 또는 이후 Takeout 경로).

```bash
stk plan                          # 차이/예상 쿼터 계산 (API 읽기)
stk browser sync subscriptions --port 9222 --dry-run
stk browser sync subscriptions --port 9222 --limit 20 --yes
stk browser sync playlists    --port 9222 --delay-ms 3000 --jitter-ms 1500 --limit 50 --yes
stk browser sync playlists     --port 9222 --yes
stk browser sync likes         --port 9222 --limit 50 --yes
```

- 실행 전 브라우저 세션의 채널이 계획의 대상 채널과 같은지 자동 확인한다(`--skip-account-check`로 생략 가능, 권장하지 않음).
- 성공·건너뜀은 기존 journal(`data/journal.jsonl`)에 같은 키로 기록되므로, 이후 `stk status`와 `stk push`가 그대로 이어받는다. **한 번 실행한 액션은 다시 요청하지 않는다.**
- 플레이리스트 생성 응답의 `playlistId`를 즉시 매핑에 넣어, 같은 실행에서 항목 추가가 이어진다.
- 쿼터 장부(`data/quota.json`)는 쓰지 않는다. 브라우저 모드는 Google Cloud 쿼터를 소비하지 않는다.
- 진행률은 TTY에서 요약만 출력하고, 완료 후 `stk status`로 확인한다.

## 브라우저 기준 조정(reconcile)

API의 대상 상태는 브라우저로 만든 좋아요·구독을 늦게 반영하거나 일부만 반영한다. 이때 계획(`stk plan`) 기반 sync는 실제로는 이미 있는 항목을 다시 쓰려 하고, 빠진 항목은 놓친다. `browser reconcile`은 두 세션에서 직접 읽어 집합을 비교한다.

```bash
# 원본 목록은 저장된 계획(API로 읽은 스냅샷)을 기본으로 쓴다
stk browser reconcile --target-port 9222 --dry-run
stk browser reconcile --target-port 9222 --types subscriptions --yes

# 원본 브라우저 세션이 있으면 그쪽에서 직접 읽을 수도 있다
stk browser reconcile --source-port 9223 --target-port 9222 --dry-run
```

- `--source-port`를 생략하면 `stk plan --refresh`로 저장한 원본 스냅샷(구독·좋아요)을 쓴다. API 읽기만 필요하고, 원본 브라우저 로그인 없이 동작한다. 스냅샷이 없으면 사용법 오류로 중단한다.
- `--via api`를 주면 대상 읽기는 브라우저로 하되, 쓰기는 YouTube Data API로 한다. 브라우저가 성공 응답만 돌려주고 목록에 게시하지 않는 경우(플랫폼 스로틀)의 대체 경로다. 쿼터를 쓰므로 `--budget`(기본 9500)과 `--write-cost`가 적용된다.

```bash
stk browser reconcile --types likes --via api --dry-run
stk browser reconcile --types likes --via api --budget 9500 --yes
```

- 좋아요는 `browse(VLLL)`, 구독은 `browse(FEchannels)`로 읽고, 빠진 항목만 `/like/like`·`/subscription/subscribe`로 추가한다.
- journal 키는 `like:{video_id}`, `subscription:{channel_id}`로 계획 기반 실행과 공유하되, **대상 실측을 우선**한다(이전 성공 기록이 있어도 대상에 없으면 다시 시도).
- 대상에만 있는 항목은 건드리지 않는다. 즉 결과는 "대상 ⊇ 원본"이다. 완전 동일로 만들려면 별도의 취소·해지 기능이 필요하다(현재 미지원).
- 읽기 한계: 좋아요 목록 헤더의 개수는 비공개·삭제 영상까지 포함하므로 실제 조회 가능한 수와 다르다(예: 832 표시 vs 721 조회).

## 재생목록 복제(제목 기준)

API 계획은 대상 채널 하나에 묶여 있어 다른 대상으로 같은 원본을 복제할 때 쓸 수 없다. `browser playlists copy`는 원본 재생목록(계획 스냅샷)과 **대상의 재생목록 제목**만 비교해, 없는 제목만 새로 만들고 항목을 채운다.

```bash
stk browser playlists --port 9224 --dry-run
stk browser playlists --port 9224 --yes
```

- 같은 제목이 이미 있으면 내용도 같다고 보고 건너뛴다(원본 계정에서 복제된 목록이므로). 제목이 우연히 같고 내용이 다른 목록은 복제되지 않는다.
- 항목은 원본 순서대로 추가하고, 중복 videoId는 한 번만 넣는다.
- journal을 쓰지 않고 대상 제목을 기준으로 판단하므로 다른 대상 채널에도 반복 실행할 수 있다(재실행 시 새로 만든 제목은 건너뜀).

## 시청기록 재현

시청기록 자체는 API·브라우저 어느 쪽으로도 계정에 쓸 수 없다. Takeout으로 가져온 기록을 **비공개 재생목록**으로 재현하는 것이 유일한 방법이다. API 경로(`stk history playlist`)는 항목당 50 units를 쓰므로, CDP 경로를 따로 제공한다.

```bash
stk history import --takeout takeout/takeout-XXXX.zip
stk history report --top 10
stk browser history --port 9222 --dry-run
stk browser history --port 9222 --yes
```

- 최신순·중복 제거·5,000개 상한(`--limit`으로 축소)은 `history_video_ids` 규칙을 그대로 쓴다.
- 재생목록은 나중에 추가한 항목이 위로 오므로 **오래된 항목부터** 넣어 최신순 표시를 맞춘다.
- 같은 이름의 재생목록이 있으면 재사용하고 빠진 항목만 채운다(이름 기준).
- 설명은 `Google Takeout 시청기록에서 생성`, 공개 범위는 비공개다.
- 재생목록이 5,000개 상한에 도달하면 더 넣지 않고 "상한 도달"로 정상 종료한다.
- **알려진 한계**: 5,000개 규모 재생목록의 기존 항목을 브라우저로 읽을 때 첫 100건만 정확히 읽힌다(재개 시 중복 위험). 대량 재현이 중단되면 재개보다 재생목록을 삭제하고 다시 만드는 편이 안전하다. 또한 삭제·비공개된 영상은 항목 수에서 제외되어 계획 수보다 적게 표시될 수 있다.

## Watch Later(나중에 볼 동영상)

API와 Takeout에서 빠지는 항목이라 브라우저 세션으로만 동기화한다. 검증된 동작:

| 동작 | 요청 | 결과 |
| --- | --- | --- |
| 조회 | `browse(browseId=VLWL)` | `playlistVideoRenderer.videoId` 목록(continuation 지원) |
| 추가 | `browse/edit_playlist` + `playlistId=WL`, `ACTION_ADD_VIDEO` | `STATUS_SUCCEEDED` |
| 삭제 | `ACTION_REMOVE_VIDEO_BY_VIDEO_ID` | `STATUS_SUCCEEDED` |

```bash
# 원본 계정 Chrome(다른 포트/프로필)에서 로그인 후
stk browser watch-later export --port 9223
stk browser watch-later sync --port 9222 --dry-run
stk browser watch-later sync --port 9222 --yes
stk browser watch-later sync --port 9222 --prune --yes   # 대상 전용 항목 삭제
```

- `export`는 기본적으로 계획의 원본 채널과 세션이 일치하는지 확인한다. 다른 계정에서 내보내려면 `--expect-channel`을 지정한다.
- 추가는 원본의 오래된 항목부터 수행해 최신순 표시를 맞춘다. Watch Later에는 위치 지정 API가 없어 부분 동기화 후 순서는 완전히 같지 않을 수 있다.
- `--prune`은 원본에 없는 대상 항목을 삭제한다. 내보낸 파일이 비어 있으면 안전을 위해 실행하지 않는다.
- journal 키는 `watch-later:{video_id}`, 삭제는 `watch-later-remove:{video_id}`로 기록되어 재실행 시 중복 작업을 하지 않는다.

## 제약

- 원본 데이터 읽기는 아직 OAuth/Takeout 경로만 지원한다. 브라우저로 원본 구독/재생목록을 직접 읽는 기능은 없다.
- 시청기록은 API/브라우저로 옮길 수 없어 Takeout 기반(`stk history`)만 지원한다.
- Watch Later는 브라우저 모드에서만 지원한다(API·Takeout 불가).
- 재생 순서 보정은 하지 않는다. 계획 순서대로 추가만 하며, 재생목록 UI에서 수동 확인이 필요하다.
- 좋아요/구독의 UI 반영은 페이지 새로고침 후 확인된다.
- 페이지 구조나 내부 엔드포인트가 바뀌면 실패할 수 있다. 실패 시 journal에는 아무 것도 기록되지 않으므로, 원인을 고친 뒤 같은 명령을 다시 실행하면 된다.
- 생성(`playlist/create`)은 성공했지만 응답 해석 실패 등으로 journal에 기록되지 않을 수 있다. 이때는 `stk plan`을 다시 실행해 계획을 갱신하면, 제목이 같은 대상 플레이리스트를 재사용하므로 중복 생성되지 않는다(이 문서의 복구 절차).

## 문제 해결

| 증상 | 원인 | 해결 |
| --- | --- | --- |
| `DevTools 엔드포인트에 연결할 수 없습니다` | Chrome을 디버깅 포트로 띄우지 않음 | `--remote-debugging-port=<포트>`로 실행 |
| `이 포트는 Chrome이 아니라 Electron 앱입니다` | 다른 앱의 DevTools 포트 | Chrome 포트를 지정 |
| `웹 페이지 탭을 찾지 못했습니다` | 탭이 없음 | Chrome 창에 탭을 하나 연다 |
| `브라우저에 YouTube 로그인이 필요합니다` | 로그아웃 상태 | 해당 Chrome에서 로그인 |
| `브라우저 세션의 채널이 다릅니다` | 다른 계정 로그인 | 계정을 바꾸거나 다른 프로필 사용 |
| `요청이 제한되었습니다(HTTP 429)` | 요청 과다 | `--delay-ms`·`--jitter-ms`를 늘리고 시간을 두고 재실행 |
| `CDP 응답 시간 초과` | 페이지가 멈춤 | 탭을 새로고침하고 재실행 |

## YouTube Music (`stk music`)

음악 라이브러리 동기화(`stk music`)는 브라우저 세션에서 `music.youtube.com`의 내부 엔드포인트(`/youtubei/v1/search`, `/youtubei/v1/browse`)로 읽기·검색하고, `--via browser`를 주면 `www.youtube.com`의 Innertube 쓰기(`/youtubei/v1/like/like`, `/youtubei/v1/playlist/create`, `/youtubei/v1/browse/edit_playlist`)로 좋아요·플레이리스트 추가를 수행한다.

```bash
# 1) 기존 YouTube Music 라이브러리 읽기(좋아요·플레이리스트)
stk music pull --from ytmusic --port 9222 --json
# 2) 먼저 저장된 YouTube Music 라이브러리에서 후보를 찾고, 없는 곡만 검색
stk music match --to ytmusic --port 9222 --json
# 3) 쓰기 없이 계획 확인 → 브라우저 세션으로 실행(YouTube API 쿼터 미사용)
stk music plan --to ytmusic --via browser --json
stk music push --to ytmusic --via browser --port 9222 --delay-ms 3000 --jitter-ms 1500 --yes --json
```

- `window.ytcfg`와 `SAPISIDHASH`, `X-Goog-AuthUser`(`SESSION_INDEX`) 방식을 쓴다. Chrome 프로필에 여러 Google 계정이 로그인돼 있으면 요청마다 현재 세션 인덱스를 헤더로 보내 UI에서 보고 있는 계정으로 동작하게 한다. 계정 확인(`verify_account`)도 `studio.youtube.com/?authuser=<세션 인덱스>`를 연다. 지문 위장이나 탐지 회피는 넣지 않고 페이싱·지터·429/5xx 재시도(최대 3회)만 적용한다.
- `--via browser`는 대상 상태를 저장된 YouTube Music 스냅샷(`data/music/ytmusic/library.json`, 최대 30일)에서 읽는다. 스냅샷이 없거나 낡았으면 먼저 `stk music pull --from ytmusic`를 실행한다. 실행 전 Google 대상 토큰의 채널과 브라우저 세션 채널이 같은지 확인한다(`--account`에 해당하는 토큰이 있으면).
- 쓰기에는 YouTube Data API 하루 쿼터를 쓰지 않는다. 대신 journal(`data/journal.jsonl`의 `music:ytmusic:...` 키)로 중복·재실행을 막는다. 기본 페이싱은 요청 사이 3초 + 0~1.5초 지터다.
- `YTMUSIC_SONGS_SEARCH_PARAMS`와 실제 응답 필드는 로그인된 Chrome 세션으로 확인했다(2026-12-20, WEB_REMIX `search` 응답의 `musicShelfRenderer` 항목). 브라우저 백엔드는 OAuth API 경로(`--via api`, 기본)와 별도이며, 약관·계정 제재 위험은 이 문서의 경계와 같다.

## 참고

- [Chrome DevTools Protocol](https://chromedevtools.github.io/devtools-protocol/)
- [YouTube 서비스 약관](https://www.youtube.com/t/terms)
- [YouTube API Services Developer Policies](https://developers.google.com/youtube/terms/developer-policies)