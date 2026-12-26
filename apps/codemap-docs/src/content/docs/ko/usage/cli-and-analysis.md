---
title: CLI 및 색인·읽기 분석
description: CLI로 저장소를 색인하고 심볼을 검색한 뒤 색인 용량과 MCP 읽기 이력을 확인합니다.
---

## CLI 서브커맨드

저장소 루트에서 색인을 만드세요. `Indexed directory .`가 나오면 검색할 수 있습니다.

```sh
codemap-search index .
```

같은 폴더에서 `SaveDashboard`를 [색인 대상 파일](/ko/usage/languages/)에 있는 심볼 이름으로 바꿔 실행하세요. 검색 결과는 한 줄에 파일 경로 하나씩 나옵니다.

```sh
codemap-search search SaveDashboard
```

| 명령 | 용도 |
|---|---|
| `codemap-search index [dir]` | 폴더 색인(기본값 `.`) |
| `codemap-search search <query> [-l N]` | 최대 `N`개 검색(기본값 `10`). `--language-hint`나 `--extension-hint`로 검색 순위 조정 |
| `codemap-search codemap [--path P]` | 저장소·폴더·파일 구조 확인. 루트 요약은 `--path` 없이 `--format llms-txt` 사용 |
| `codemap-search parse <file>` | 추출한 심볼을 JSON으로 출력 |
| `codemap-search tokenize <ident>` | 식별자를 토큰으로 분리 |
| `codemap-search mcp [--no-call-log]` | [MCP 클라이언트](/ko/getting-started/client-setup/)용 stdio 서버 시작 |
| `codemap-search codex-config [--server-name NAME]` | 클라이언트 파일을 수정하지 않고 Codex 출력 설정 표시 |
| `codemap-search analyze index [--path DIR]` | 기존 색인 분석 |
| `codemap-search analyze reads [--path DIR]` | 기록된 MCP 호출 집계 |
| `codemap-search benchmark --queries <file> [--dir D]` | 질의 목록을 담은 JSON 파일로 기준 검색과 BM25 검색 비교 |

## 색인·읽기 분석 (`analyze`)

저장소에서 실행하거나 `--path DIR`로 경로를 지정하세요. 색인을 다시 만들지 않고 원본 크기가 가장 큰 파일 10개를 보려면 다음 명령을 실행하세요.

```sh
codemap-search analyze index --sort size --limit 10
```

경로에 `src/`가 들어가는 Rust 파일만 보려면 언어와 경로를 지정하세요.

```sh
codemap-search analyze index --path . --language rust --filter src/
```

MCP `read`·`search`·`grep`이 반환한 원문 바이트 수가 많은 파일부터 보려면 다음과 같이 정렬하세요.

```sh
codemap-search analyze reads --sort bytes --limit 20
```

최근 14일 동안 경로에 `src/`가 들어가는 파일을 반환한 MCP `search` 호출만 조회할 수도 있습니다.

```sh
codemap-search analyze reads --days 14 --tool search --filter src/
```

파일 목록 대신 도구별 합계를 JSON으로 보려면 `summary`를 쓰세요.

```sh
codemap-search analyze reads --view summary --format json
```

JSON 응답의 `status`가 `index_missing`이면 저장된 색인이 없고, `no_records`이면 호출 기록이 아직 없습니다. CLI 검색은 MCP 호출로 집계하지 않습니다.

| 옵션 | 대상 | 설명 |
|---|---|---|
| `--path DIR` | 공통 | 분석할 저장소 디렉터리 |
| `--limit N`, `-n N` | 공통 | 페이지당 파일 행 수(기본 `20`, `0`이면 전체) |
| `--offset N` | 공통 | 페이지 이동 시 건너뛸 파일 행 수 |
| `--sort KEY`, `-s KEY` | `index` | `stored`(압축 전 추출 JSON 바이트 수, 기본), `size`(원본 크기), `lines`, `symbols`, `literals`, `path` |
| `--sort KEY`, `-s KEY` | `reads` | `reads`(조회 수, 기본), `bytes`(`Results` 바이트 수), `size`(원본 크기), `last`(최근 조회 시각), `path` |
| `--order asc\|desc` | 공통 | 기본값은 `path` 오름차순, 나머지 키 내림차순 |
| `--filter TEXT`, `-f TEXT` | 공통 | 대소문자 구분 경로 부분 문자열 필터(glob 아님) |
| `--view summary\|files\|full` | 공통 | `summary`(합계와 언어·도구별 집계), `files`(합계와 파일 목록), `full`(전체 섹션, 기본) 선택 |
| `--format table\|json` | 공통 | 표(기본) 또는 압축 JSON 출력 |
| `--language NAME`, `-l NAME` | `index` | 색인된 언어로 필터링 |
| `--days N`, `-d N` | `reads` | 최근 `1–30`일 조회 기간(기본 `7`일) |
| `--tool read\|search\|grep`, `-t NAME` | `reads` | 특정 도구 호출만 집계 |
| `--no-compare` | `reads` | 직전 동일 기간과의 비교 생략. 보관 기간이 30일이므로 조회 기간이 `1–15`일일 때만 비교 가능 |

## MCP `analyze` 도구

MCP `analyze`는 현재 작업공간을 분석합니다. 기본값은 `view: "files"`, `limit: 10`(범위 `1–100`)입니다. `reads`의 기본 정렬 기준은 MCP에서는 `bytes`, CLI에서는 `reads`입니다.

```json
{"name":"analyze","arguments":{"target":"reads","sort":"bytes","limit":10}}
```

`page.next_offset`이 숫자라면 필터와 정렬을 유지한 채 그 값을 `offset`으로 넘기세요. [색인 분석 응답 예시](/ko/usage/tools/#analyze)에서 형식을 볼 수 있습니다.

## 보고서 항목과 지표

| 섹션 | 표시 내용 |
|---|---|
| 색인 용량 (`index`) | 색인한 파일·세그먼트 수, 색인의 디스크 사용량, 압축 전 추출 JSON 바이트 수, 호출·참조 수 |
| 언어와 심볼 (`index`) | 언어별 파일, 줄, 심볼, 공개 심볼, 리터럴, 문서 문자열 수 |
| 파일과 최신성 (`index`) | 색인된 파일의 경로, 원본 파일 크기, 심볼·리터럴 수, 수정·삭제 여부 |
| 현재/직전 기간 (`reads`) | 호출·오류 수, 고유 파일, `Reads`, `Response`/`Results` 바이트, 직전 기간 대비 증감 |
| 도구와 일별 추이 (`reads`) | 도구별 호출·오류·처리 시간과 UTC 일별 추이 |
| 파일별 읽기 (`reads`) | 파일별 `Reads`, `Results` 바이트, 마지막 조회 시각, 재조회(`Reads` 2회 이상) 횟수 |

- **`Reads`**: 원문 줄이나 검색 발췌를 반환한 성공 응답마다 파일당 1회로 셉니다.
- **`Results`와 `Response`**: `Results`는 전달된 파일별 원문·발췌의 UTF-8 바이트 수이고, `Response`는 제목·선언·생략 안내까지 포함한 전체 응답 텍스트의 UTF-8 바이트 수입니다.

서버는 질의어와 소스 원문을 제외한 호출 메타데이터를 `.codemap/analysis.sqlite3`에 저장합니다. `codemap-search mcp --no-call-log`로 실행하면 새 호출을 기록하지 않습니다. 기존 기록의 보관 기간은 호출일 기준 30일로 유지됩니다.
