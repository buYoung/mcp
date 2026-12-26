---
title: 탐색 도구 사용
description: 파일과 심볼 찾기, 소스 읽기, 사용 이력 분석에 맞는 MCP 도구를 고릅니다.
---

## 도구 요약

| 도구 | 용도 | 주요 인자 |
|---|---|---|
| [`initial_instructions`](#initial_instructions) | 탐색 안내와 모노레포 범위 조회 | `task` ([Jev 필터](/ko/configuration/#jev-필터)를 켜고 `scope`가 비어 있지 않을 때만 필수) |
| [`search`](#search) | 색인된 심볼·문서 주석·리터럴을 BM25로 검색 | `query`, `workspace_scope`, `language_hint`, `extension_hint`, `caller_context`, `include_seen` |
| [`find`](#find) | 파일·디렉터리 경로 찾기(최근 수정 순) | `pattern`, `path`, `include_ignored`, `entry_type`, `max_depth`, `pattern_type` |
| [`grep`](#grep) | 디스크에 저장된 파일에서 정규식으로 검색 | `pattern`, `path`, `glob`, `output_mode`, `view`, `expand` |
| [`read`](#read) | 소스 코드 일부 읽기 또는 선언 목록 조회 | `file_path`, `offset`, `limit`, `ranges`, `view`, `expand`, `include_seen` |
| [`analyze`](#analyze) | 색인 용량과 읽기 이력 JSON 집계 | `target`, `limit`, `offset`, `sort`, `filter`, `view`, `days`, `tool` |
| [`synonyms`](#synonyms) (선택) | 관련 영어 용어 찾기 | `terms`(단어나 짧은 기술 용어 1~16개) |

[설정별 출력 차이](/ko/configuration/#설정-옵션에-따른-출력-차이)를 비교하거나 [설정 플레이그라운드](/ko/playground/)에서 응답 예시를 미리 보세요.

## 도구별 사용 예시 (`grafana/grafana`)

요청 예시는 MCP `tools/call`의 `params` 객체이고, 응답은 일부만 발췌했습니다. 다른 저장소에서는 경로와 심볼을 해당 저장소에 맞게 바꾸세요.

### `initial_instructions`

세션을 시작할 때는 기본적으로 `arguments`에 빈 객체를 넘깁니다. `[output.jev]`에서 `enabled = true`이고 `scope`에 도구가 하나 이상 있을 때만 도구 스키마에 `task`가 필수 인자로 나타납니다. 이때는 `arguments.task`에 요청 전문을 넣고 작업이 바뀔 때마다 갱신하세요.

```json
{ "name": "initial_instructions", "arguments": {} }
```

모노레포라면 응답의 `Workspace Scopes`에서 검색 범위를 확인하세요. 아래처럼 색인 준비 중이라는 안내가 나와도 `find`, `grep`, `read`는 바로 쓸 수 있습니다.

```text
Codemap is warming up (initial background indexing in progress). Retry shortly, or use find/grep/read for live results.
```

### `search`

`query`에 심볼 이름이나 찾으려는 동작을 적으세요. 아래 예시는 `grafana/grafana` 루트에서 `workspace_scope`를 `pkg`로 좁혀 검색합니다. 이 위치에서 `workspace_scope`를 생략하면 모노레포 전체를 검색합니다.

```json
{
  "name": "search",
  "arguments": {
    "query": "SaveDashboard",
    "workspace_scope": "pkg"
  }
}
```

````markdown
_Workspace scope: `pkg`. Pass `workspace_scope: "all"` for repo-wide search._

# codemap-search

## 1. pkg/services/dashboards/service/dashboard_service.go

### results
```
142→func (dr *DashboardServiceImpl) SaveDashboard(ctx context.Context, dto *dashboards.SaveDashboardDTO, allowUiUpdate bool) (*dashboards.Dashboard, error) {
143→    cmd, err := dr.buildSaveDashboardCommand(ctx, dto, allowUiUpdate)
144→    if err != nil {
145→        return nil, err
146→    }
147→    return dr.store.SaveDashboard(ctx, *cmd)
148→}
```
````

### `grep`

식별자나 오류 이름, 방금 저장한 코드를 찾습니다. 정규식 특수문자를 문자 그대로 찾으려면 `pattern`에서 이스케이프하세요.

```json
{
  "name": "grep",
  "arguments": {
    "pattern": "ErrDashboardVersionMismatch",
    "path": "pkg",
    "view": "source_grouped",
    "expand": "none"
  }
}
```

```markdown
# codemap-search

## 1. pkg/services/dashboards/models.go
48:var ErrDashboardVersionMismatch = errors.New("the dashboard has been changed by someone else")

## 2. pkg/api/dashboard.go
334:    if errors.Is(err, dashboards.ErrDashboardVersionMismatch) {
```

### `find`

경로는 glob으로 찾습니다. 파일명에 정규식을 적용하려면 `pattern_type`을 `"regex"`로 지정하세요. 기본값은 디렉터리를 제외한 파일만 반환합니다.

```json
{
  "name": "find",
  "arguments": {
    "pattern": "*dashboard*service*.go",
    "path": "pkg/services"
  }
}
```

```text
pkg/services/dashboards/service/dashboard_service.go
pkg/services/dashboards/service/dashboard_service_test.go
```

### `read`

한 구간은 `file_path`와 함께 `offset`·`limit` 또는 `start_line`·`end_line`으로 지정합니다. 줄 번호는 1부터 시작하며 끝 줄도 포함합니다. 여러 구간은 최상위 `file_path` 대신 `ranges`에 최대 20개까지 넣으세요. 응답은 `Range 1`, `Range 2` 순으로 나옵니다.

```json
{
  "name": "read",
  "arguments": {
    "ranges": [
      { "file_path": "pkg/api/dashboard.go", "offset": 315, "limit": 8 },
      { "file_path": "pkg/services/dashboards/models.go", "offset": 46, "limit": 5 }
    ],
    "view": "source"
  }
}
```

### `analyze`

색인 용량은 `target: "index"`로, [읽기 이력](/ko/usage/cli-and-analysis/)은 `target: "reads"`로 확인합니다. 아래 요청은 원본 크기가 가장 큰 Go 파일 두 개를 찾습니다.

```json
{
  "name": "analyze",
  "arguments": { "target": "index", "language": "go", "sort": "size", "limit": 2 }
}
```

`files.rows`의 각 배열은 `files.columns`의 열 순서대로 읽으세요. 아래는 응답에서 열 이름과 다음 페이지 위치를 발췌한 예시입니다.

```json
{
  "target": "index",
  "status": "ok",
  "index_state": "ready",
  "page": { "next_offset": 2 },
  "files": {
    "columns": [
      "size_bytes", "lines", "symbols", "literals",
      "max_literal_bytes", "stored_json_bytes", "state", "path"
    ]
  }
}
```

### `synonyms`

`.codemap/config.toml`의 `[related_terms]`에서 `enabled = true`로 설정하세요. `DashboardQuota` 같은 복합 식별자는 `["dashboard", "quota"]`로 나누고, `"rate limit"`처럼 한 개념을 가리키는 용어는 그대로 넣으세요.

```json
{ "name": "synonyms", "arguments": { "terms": ["quota"] } }
```

```text
Direct (showing 3 of 3; 3 in code): "allowance", "limit", "threshold"
```
