# Spotify 서비스 문서

`stk music`의 Spotify 연동 전처리·한도·인증·쿼터·오류·수용 기준을 정리한다. 공통 규칙(설치, 보관 정책, 보안, 자동화)은 [AGENTS.md](../../AGENTS.md), [사용법](../usage.md), [음악 동기화 스펙](../specs/music-sync.md)을 따른다.

> 상태: 구현 완료(T0~T9 기준, 2026-12-20). 실제 Spotify 개발자 앱 OAuth 로그인과 Web API 읽기(`stk music pull --from spotify`: 좋아요 777·플레이리스트 13)는 확인했다. 계정 내보내기 실파일 종단간 검증은 스펙 13장에 미결로 남아 있다.

## 1. 전처리

- Spotify Developer Dashboard에서 본인 계정의 앱을 생성하고 `client_id`를 확보한다. PKCE를 쓰므로 `client_secret`은 사용하지 않는다.
- 개발 모드(Development Mode) 앱 소유자는 **활성 Spotify Premium 구독**이 필요하며, 허용 사용자는 소유자를 포함해 **최대 5명**이다.
- 리다이렉트 URI에는 `localhost`를 쓸 수 없다. `http://127.0.0.1:<포트>/callback`처럼 루프백 IP를 명시해 등록한다(PKCE에서는 경로가 일치하면 `127.0.0.1`의 동적 포트를 허용하는 것으로 문서화되어 있으나 앱 등록 화면에서 재확인한다).
- API 없이 읽을 때는 Spotify 계정 개인정보 설정에서 계정 데이터 내보내기(ZIP)를 요청해 `YourLibrary.json`·`Playlist*.json`을 확보한다.

## 2. 한도

2026년 2월 Spotify Web API 변경을 반영한 기준이다.

| 항목 | 엔드포인트 / 입력 | 한도·제약 |
| --- | --- | --- |
| 좋아요 곡 읽기 | `GET /v1/me/tracks` | `limit` 최대 50, `offset`/`next` 페이지네이션 |
| 좋아요 곡 저장 | `PUT /v1/me/library?uris=...` | 쿼리 파라미터 1회 최대 **40개** URI, 성공 시 `204 No Content` (구 `PUT /v1/me/tracks` 대체) |
| 플레이리스트 목록 | `GET /v1/me/playlists` | 응답 요약의 항목 필드는 `items`로 개명(구 `tracks`와 호환 파싱) |
| 플레이리스트 생성 | `POST /v1/me/playlists` | 비공개 생성 시 `public: false` (구 `POST /v1/users/{user_id}/playlists` 제거) |
| 플레이리스트 항목 읽기 | `GET /v1/playlists/{id}/items` | `limit` 최대 50, `next` 페이지네이션. 항목 내부 곡 객체는 `item`(구 `track`과 호환 파싱). 구 `/tracks` 경로는 개발 모드에서 `403` |
| 플레이리스트 항목 추가 | `POST /v1/playlists/{id}/items` | JSON 본문 `uris` 배열, 1회 최대 100개 |
| 곡 검색 | `GET /v1/search?q=...&type=track&limit=10` | 개발 모드에서 `limit` 최대 **10**. `isrc:`·`track:`·`artist:` 필터 지원 |
| 에디토리얼·알고리즘 플레이리스트 | `Discover Weekly`, `Today's Top Hits` 등 | 개발 모드 앱에서 `404` 반환(2024년 11월 정책 변경). 건너뛰고 사유를 기록한다 |
| 내보내기 파일 | `YourLibrary.json`, `Playlist*.json` | `duration_ms`·`isrc`·좋아요 `added_at` 없음. 팟캐스트·로컬 파일은 `unsupported`로 집계 |

### 약관과 보관 위험

- Spotify Developer Terms/Policy는 기본적으로 다른 서비스로의 데이터/콘텐츠 이전을 금지하지만, 사용자가 직접 요청·승인한 본인 개인 데이터 및 본인 플레이리스트 메타데이터 이전 예외가 있다.
- 개인 계정·본인 앱에서 사용자가 직접 실행하는 추가 전용 복사만 지원하며, AI/ML 학습 목적 활용과 제3자 재배포는 하지 않는다(프로그램 내부 LLM 배선 없음).
- 수집 데이터는 목적 달성 후 최소 보관 원칙을 따른다. 스냅샷·검토 항목은 30일 후 자동 정리하고 `stk purge`로 즉시 삭제할 수 있다. 확정 쌍(`pairs.json`)의 장기 보관(곡 키·판정 정보만 보관) 적정성은 스펙 13장 O5에 미결로 남긴다.

## 3. 인증

- OAuth 2.0 Authorization Code + PKCE(S256), `state` 검증, 루프백 리다이렉트(`http://127.0.0.1:<포트>/callback`).
- 요청 스코프:
  - 읽기: `user-library-read`, `playlist-read-private`, `playlist-read-collaborative`
  - 쓰기: `user-library-modify`, `playlist-modify-private`
- 토큰 저장: `STK_HOME/tokens/spotify.json`(권한 `0600`). `client_id`, `refresh_token`, `access_token`, 만료 시각을 저장한다. `client_secret`과 `client_id` 하드코딩은 없다.
- YouTube `Account`(`source`/`target`)와 분리된 타입으로 관리한다.

## 4. 쿼터

- YouTube와 같은 일일 쿼터 장부(`data/quota.json`)는 두지 않는다.
- 속도 제한(`429 Too Many Requests`) 응답의 `Retry-After` 헤더를 따라 대기 후 재시도한다.
- 대량 쓰기 시 배치 한도(라이브러리 저장 40개, 플레이리스트 항목 추가 100개)를 지켜 요청 수를 줄인다.

## 5. 오류

| HTTP | 처리 | 종료 코드 |
| --- | --- | --- |
| `401` | 토큰 1회 갱신 후 재시도, 실패 시 중단 | `3` |
| `403` | 스코프·권한·비소유 플레이리스트 오류 안내. 플레이리스트 읽기 시 건너뛰고 사유 기록 | `3`(인증/스코프) 또는 건너뜀 |
| `404` | 곡·플레이리스트 없음(에디토리얼/알고리즘 포함) — 건너뜀 | `0`(항목 건너뜀) |
| `429` | `Retry-After` 대기 후 최대 3회 재시도, 지속 시 중단 | `5` |
| `5xx` | 지수 백오프 최대 3회 재시도 후 실패 | `1` |

오류 메시지는 한국어로 작성하되 HTTP 상태 코드와 API 원인 코드/메시지를 그대로 포함한다.

## 6. 수용 기준

1. `stk music auth login` 후 `stk music auth status --json`이 로그인 상태를 표시하고, 토큰이 없을 때 음악 명령이 종료 코드 `3`을 반환한다.
2. wiremock 계약 테스트가 `/v1/me/tracks`, `/v1/me/library`, `/v1/me/playlists`, `/v1/playlists/{id}/items`, `/v1/search`의 경로·쿼리·본문·배치 한도·페이지네이션·오류 처리를 검증한다.
3. `tests/fixtures/spotify/` 가공 픽스처로 `YourLibrary.json`·`Playlist*.json` 파싱(정상·빈 파일·알 수 없는 필드·URI 누락·에피소드/로컬 항목)을 검증한다.
4. `stk music push --to spotify --yes` 재실행 시 쓰기 요청이 0건이며, 삭제 요청(`DELETE`)을 보내지 않는다.
5. `stk purge --yes`로 `data/music/`이, `--tokens`로 `tokens/spotify.json`이 삭제된다.

## 출처

- [Spotify Web API Changes (February 2026)](https://developer.spotify.com/documentation/web-api)
- [Spotify Save Items to Library (`PUT /v1/me/library`)](https://developer.spotify.com/documentation/web-api/reference/save-library-items)
- [Spotify Get Playlist Items (`GET /v1/playlists/{playlist_id}/items`)](https://developer.spotify.com/documentation/web-api/reference/get-playlists-items)
- [Spotify Developer Policy](https://developer.spotify.com/policy)
- [Spotify OAuth Redirect URIs](https://developer.spotify.com/documentation/web-api/concepts/redirect_uri)
