# Zed v1 다중 크레이트 아키텍처 라우트 데이터셋 (`zed-routes-v1`)

고정 소스: `zed-industries/zed` @ `985bbf42e684ef5b5a9312a6abf075aeafbaf5b9` (`2026-11-11 02:53:31 +0000`). revision `2`, 3문항, 핵심 21개, 확장 15개, 고유 프로덕션 `.rs` 파일 `51`개, 발췌 `115`개.
중립 워밍업 프로브: `crates/line_ending_selector/src/line_ending_selector.rs` (모든 문항의 근거 파일과 완전히 분리됨).

| ID | 도입 시점 | 크레이트 | 파일 | 핵심 | 확장 | 질문 |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| `agent-sandbox-isolation` | Zed v1.14 (2026-08) | 9 | 21 | 7 | 5 | 에이전트가 터미널 명령이나 외부 요청을 실행할 때 샌드박스로 파일 쓰기와 네트워크를 격리하고 권한을 확장하는 흐름을 다 확인해줘. |
| `branch-diff-and-gutter-base` | Zed v1.29 (2026-11) | 8 | 15 | 7 | 5 | 깃 패널이나 변경 비교 화면에서 기준 브랜치와 현재 작업 내용을 함께 비교하고 편집기 여백 표시까지 이어지는 흐름을 다 확인해줘. |
| `lsp-call-hierarchy` | Zed v1.19 (2026-09) | 10 | 15 | 7 | 5 | 편집기에서 함수의 호출 계층을 조회해 방향을 바꾸고 단계적으로 펼치며 이동하는 흐름을 원격 언어 서버 처리까지 다 확인해줘. |

## 출처 및 기준

- 모든 3문항은 2026-07-01 이후 도입된 순수 Rust IDE 다중 크레이트 아키텍처이며, 테스트·벤치마크·예제·생성 파일과 셰이더 파일을 제외했다.
- 근거 파일과 발췌는 고정 커밋 `985bbf42e684ef5b5a9312a6abf075aeafbaf5b9`의 원본 바이트 SHA-256, Git blob SHA-1, 발췌 SHA-256으로 검증했다.
- 로컬 클론(`/Volumes/Samsung_990_PRO/tmp/zed`)은 shallow(`--depth 1`)이므로, 도입 시점은 저장소 내 `crates/migrator/src/migrations/m_2026_*` 및 공식 `zed.dev/releases` 릴리스 이력으로 교차 검증했다.
- 채점 모델 계약: `gpt-6.2-astra` (`reasoning_effort: high`).

## 파일과 채점

`questions.json`만 풀이에 제공한다. `dataset.json`, `evidence.json`, `grading.json`, `manifest.json`은 비공개 정답 자료다. `SHA256SUMS`는 자기 자신을 제외한 6파일을 고정한다.

각 fact의 `required_links`를 모두 만족하면 `correct=true`다. `RLn 대체:`는 n번째 연결만 대체한다. `supported`는 답변이 인용한 경로와 위치(행 또는 심볼)가 그 연결을 입증하는지 독립 판정한다. 모든 core가 `fulfilled`일 때만 `core_complete`다. 확장 사실은 진단 전용이며 핵심 분모에 더하지 않는다. `context_notes`는 방해 요소와 전제 교정 설명이며 필수 사실이 아니다.
