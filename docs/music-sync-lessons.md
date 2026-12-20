# 음악 동기화 작업 기록 및 Lessons & Learnings

Spotify → YouTube Music(CDP 브라우저 백엔드) 실제 이전 작업(고유 1,030곡, 좋아요 777곡, 플레이리스트 13개)을 수행하면서 확인한 장애 원인, 코드·프로세스 개선 사항, 향후 비슷한 작업에서 재사용할 진단 절차를 정리한다.

> 보안 원칙: 실제 이메일, API 키, OAuth 토큰, 계정 식별자, 개인 데이터 원본은 기록하지 않는다.

## 1. 작업 경과 요약

| 단계 | 확정 쌍 / 전체 | 거절 | 주요 원인 및 조치 |
| --- | --- | --- | --- |
| 초기 매칭 + 힌트 적용 | 930 / 1,030 (90.3%) | 100 | `UNFILTERED` 폐기, 힌트가 원본 아티스트를 덮어씀, 첫 쿼리 노이즈 시 조기 종료, 파싱 결함, 오역 힌트 |
| 핵심 버그 5건 수정 후 재매칭 (`667dc3c`, `6259752`) | 982 / 1,030 (95.3%) | 48 | 유명 공식 곡(`Mariah Carey`, `Sia`, `IU`, `JENNIE`, `Michael Jackson` 등) 대거 복구 |
| 앨범 카드 `browse` 폴백 + 48곡 전수 검증 (`4d9f3a1`, `bea8a10`) | **1,002 / 1,030 (97.3%)** | **28** | 검색 응답에 이미 있던 `MPREb...` 앨범 카드 12곳 이상 `browse`로 20곡 추가 복구(`status=OK`, ±0~2초). 남은 28곡은 `UNPLAYABLE`/미등록/버전 불일치 확인 |
| 실계정 재수집(`pull --from ytmusic`) + 최종 반영 | `plan --via browser`: `0 / 0 / 0` | 28 | 최신 스냅샷 기준 누락 1건(`SoundHound` 1곡) 추가 `push --yes` 완료 |

- 플레이리스트 13개 중 9개 100% 매칭 완료, 4개 플레이리스트의 미매칭 항목은 모두 거절 28곡 안에 포함된다(이 중 18곡이 `투유 프로젝트 - 슈가맨2`).
- 이 문서 작성 시점의 후속 코드 반영:
  - `src/browser/music.rs`: `MUSIC_ITEM_RENDERER_DISPLAY_POLICY_GREY_OUT`(재생 불가 회색 처리 트랙) 제외, 이중 검색 응답용 `MAX_BODY_CHARS` 4MB 상향
  - `src/music/status.rs`: `remaining_writes` 계산을 `build_music_plan` + `target_state_from_snapshot` 기반으로 통일해 기존 대상 라이브러리 곡을 쓰기 대기에서 제외

## 2. 확인된 원인과 해결책

### 2.1 YouTube Music Innertube 검색·파싱

| 증상 | 실제 원인 | 해결 |
| --- | --- | --- |
| 유명 공식 곡(`All I Want for Christmas Is You`, `Snowman`, `The Way You Make Me Feel`, `Seven`, `I Wish` 등)이 후보에서 사라짐 | `ytmusic_search_js`가 필터 없는 첫 요청(`UNFILTERED`)에서 `songsParams`만 뽑고 본문을 버렸으며, 동적 `songsParams` 꼬리 바이트가 호출마다 달라져 `SONGS_ONLY` 응답이 비결정적으로 공식 곡을 누락함 | 추가 네트워크 호출 없이 `UNFILTERED`와 `SONGS_ONLY`를 함께 반환(`__stk_dual_search`)하고 `videoId` 기준으로 병합하며, `MAX_BODY_CHARS`를 4MB로 여유 있게 둠 |
| 최상단 공식 카드가 파싱에서 빠짐 | `musicCardShelfRenderer`의 `videoId`·`musicVideoType`이 `title.runs` 밖(`onTap`, `navigationEndpoint`, `overlay`)에 올 수 있음 | `parse_card_shelf_track`에서 `onTap`, `navigationEndpoint`, `overlay`를 함께 전달 |
| 아티스트 목록에 `"및"`이 섞여 들어감 | `is_artist_separator`에 한국어 구분자 `"및"` 누락 | `"및"` 추가 |
| 재생수 문자열(`"26억회 재생"`, `"1.4천회 재생"`)이 앨범/아티스트로 누수됨 | `is_stats_token`이 `"재생 "`(뒤 공백 필수)만 검사함 | `"회 재생"`, `ends_with("재생")` 추가 |
| 번역/부제목 곡 검색은 빗나가지만 공식 앨범은 검색 결과에 있음 | 검색 응답의 `MPREb...` 앨범 카드를 무시하고 `browse`하지 않음 | 자동 확정 실패 시에만 매칭 앨범 카드(최대 2개, 노래방·트리뷰트 제외)를 `browse`하고, 행의 빈 아티스트/앨범을 헤더(`musicResponsiveHeaderRenderer.straplineTextOne`)·카드 정보로 보완 |
| 재생 불가능한 트랙이 후보에 섞임 | 앨범 `browse` 응답에서 지역 제한·라이선스 만료 곡이 `musicItemRendererDisplayPolicy: "MUSIC_ITEM_RENDERER_DISPLAY_POLICY_GREY_OUT"`으로 표시됨 | 추가 `/youtubei/v1/player` 호출 없이 `is_greyed_out_track`로 제외 |
| 최신 반영 후에도 실계정 `videoId` 비교에서 차이 발생 | YouTube Music이 OMV/ATV 대체 `videoId`를 연결해 반환함(예: `멜론 주간 TOP 100` 101곡이 실제로는 모두 존재하나 6곡 ID 상이, 좋아요 37건은 journal 성공 기록 + 17건 동일 제목 대체 ID 존재) | `videoId` 단순 diff만으로 누락을 단정하지 않고 `journal`과 제목/아티스트 대조를 함께 확인 |

### 2.2 매칭 알고리즘·외부 힌트 워크플로우

1. **원본 메타데이터 덮어쓰기 금지**
   - `apply_query_hint`가 `out.artists = hint.artists.clone()`로 원본 영문 아티스트를 지워 `Kotaro Oshio`, `Ryuichi Sakamoto`, `JENNIE`, `IU` 등이 `artist 0.00`으로 폭락했다.
   - 교훈: 힌트는 항상 **원본과 병존하는 별칭**으로 추가하고, 점수 계산은 원본·별칭 중 최댓값을 취해야 한다.
2. **첫 쿼리 결과만으로 조기 종료 금지**
   - `if !found.is_empty() { break; }`는 노이즈 곡 1개만 나와도 원본 영어 쿼리를 아예 생략하게 만든다.
   - 교훈: 자동 확정(`Decision::AutoMatched`)에 도달했을 때만 조기 종료하고, 그 외에는 힌트·원본 쿼리와 앨범 폴백 결과를 모두 병합한다.
3. **LLM이 생성한 번역 힌트를 무검증으로 신뢰하지 말 것**
   - 실제 오역 사례:
     - `Sung Si Kyung - The Road to Me` → `나에게로의 여행`(오역) / 실제 `내게 오는 길`
     - `Noel - That's You` → `That's You` 유지 / 실제 `그 사람이 너야`
     - `Kim Na Young - There For You` → `There For You` 유지 / 실제 `이별후회`
     - `Kim Kyung Hee - Red String of Fate` → `인연`(오역) / 실제 `우리가 다시 만날 수밖에 없는 이유`
     - `Mose - It's love` → `사랑이야`(오역) / 실제 `사랑인걸`
     - `Urban Zakapa - Beautiful My Love` → `아름다운 내 사랑`(오역) / 실제 `그대 고운 내사랑`
     - `BROWN EYED SOUL - You` → `You` 유지 / 실제 `너를`
     - `EXID - Now Hips` → `이제 엉덩이`(오역) / 실제 `엉덩이`
   - 교훈: **제목 번역보다 앨범(`MPREb...`) `browse` + 재생 길이(±3초) 매칭이 훨씬 신뢰도가 높다.**
4. **중복 원본 ID 함께 처리**
   - 같은 곡이 서로 다른 Spotify ID로 중복 저장될 수 있다(예: `Wild Flower` 3건, `This Song` 2건).
5. **상태 보고 지표 일관성**
   - `stk music status`의 `remaining_writes`가 `journal`만 확인해 기존 YouTube Music 곡까지 쓰기 대기로 집계(실제 `plan`은 `0`인데 `789`로 표시)했다.
   - 교훈: 진행률·잔여 작업 수 집계는 실행 계획(`build_music_plan`)과 **동일한 함수**를 재사용한다.

### 2.3 에이전트·도구 운영

1. **인증 오류를 쿼터/키 문제로 단정하기 전 실제 저장소·로그 확인**
   - `omp`의 `Header 'Authorization' has invalid value` 오류는 새 키 문제가 아니라, `agent.db`의 `auth_credentials`에 과거 오입력(한글 텍스트) 레코드가 남아 있고 `session:sticky` 캐시가 그 `credentialId`에 고정돼 있었기 때문이다.
   - 클라이언트 측 `TypeError`는 서버 `401` 차단(`auth_credential_blocks`)을 타지 않아 페일오버도 일어나지 않는다.
   - 교훈: 자격 증명 교체 후에도 실패하면 **저장된 레코드 개수·형식(비-ASCII/공백)·sticky 캐시**를 먼저 확인한다.
2. **"모델 한계"로 넘기기 전에 데이터·응답 원문 비교**
   - 에이전트가 증상 하나씩 6번 패치하며 100건을 "공식 음원 없음"으로 남겼지만, **유명 곡 몇 개만 원시 `/youtubei/v1/search` 응답과 대조**하자마자 `UNFILTERED` 폐기·`GREY_OUT`·앨범 카드 미사용이라는 결정적 코드 버그가 즉시 드러났다.
   - 교훈: 재시도를 늘리기 전에 실패 표본 5~10건을 직접 재현하고, 에이전트에 지시할 때는 **파일 경로·정확한 원인·개별 검증 대상·근거 보고 조건**을 명시한다.

## 3. 향후 유사 작업 진단 체크리스트

1. **인증 점검:** 오류 문구가 HTTP `401`인지 클라이언트 헤더 `TypeError`인지 구분하고, 누적 자격 증명과 sticky 세션을 먼저 점검한다.
2. **원시 응답 대조:** 실패 곡 중 가장 유명한 곡 5건을 골라 `UNFILTERED` 응답, `SONGS_ONLY` 응답, 실제 브라우저 UI 렌더링, `stk` 파서 출력을 1:1 비교한다.
3. **파싱 위생:** 지역화 구분자(`및`), 재생수/조회수 토큰(`회 재생`), 최상단 카드(`musicCardShelfRenderer`)의 `onTap`/`overlay`, 회색 비활성(`GREY_OUT`) 플래그를 확인한다.
4. **쿼리·힌트·폴백:** 힌트는 원본과 병존, 노이즈 결과에는 조기 종료 금지, 자동 확정 실패 시 `MPREb...` 앨범 `browse` 폴백(헤더 아티스트 보완)을 적용한다.
5. **대량 거절 검증:** 특정 앨범/시리즈가 몰려 있으면(예: `슈가맨2`) 몇 곡만 `browse`·`GREY_OUT`·`/youtubei/v1/player`로 지역 제한/라이선스 만료 여부를 먼저 판별한다.
6. **최종 완료 판정:** `push` 후에는 반드시 대상 계정 `pull`을 다시 수행해 최신 스냅샷 기준으로 `plan --via browser` `0 / 0 / 0`을 확인하고, `videoId` 차이는 `journal`과 대체 ID(OMV/ATV)로 교차 확인한다.
