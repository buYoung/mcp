---
title: MCP Tools
description: Choose an MCP tool for file lookup, symbol search, source reading, or usage analysis.
---

## Tools summary

| Tool | Use | Main arguments |
|---|---|---|
| [`initial_instructions`](#initial_instructions) | Get navigation guidance and monorepo scopes | `task` (required only when [Jev](/configuration/#jev-filter) is enabled and `scope` is nonempty) |
| [`search`](#search) | Rank indexed symbols, docstrings, and literals with BM25 | `query`, `workspace_scope`, `language_hint`, `extension_hint`, `caller_context`, `include_seen` |
| [`find`](#find) | Match file or directory paths, newest first | `pattern`, `path`, `include_ignored`, `entry_type`, `max_depth`, `pattern_type` |
| [`grep`](#grep) | Match text in files on disk with a regex | `pattern`, `path`, `glob`, `output_mode`, `view`, `expand` |
| [`read`](#read) | Read source lines or list declarations | `file_path`, `offset`, `limit`, `ranges`, `view`, `expand`, `include_seen` |
| [`analyze`](#analyze) | Inspect index size or reading activity as JSON | `target`, `limit`, `offset`, `sort`, `filter`, `view`, `days`, `tool` |
| [`synonyms`](#synonyms) (opt-in) | Find related English terms | `terms` (1–16 words or short technical phrases) |

Compare [output by setting](/configuration/#output-differences-by-option) or preview sample responses in the [Configuration Playground](/playground/).

## Tool examples (`grafana/grafana`)

Each request shows the `params` object for MCP `tools/call`. Responses are excerpts. For another repository, replace the paths and symbols with your own.

### `initial_instructions`

Start a session with empty `arguments` by default. The tool schema lists `task` as a required argument only when `[output.jev]` has `enabled = true` and `scope` contains at least one tool. In that case, pass the full request as `arguments.task` and update it when the task changes.

```json
{ "name": "initial_instructions", "arguments": {} }
```

In a monorepo, look for `Workspace Scopes` in the response. If the index is still warming up, you can use `find`, `grep`, and `read` right away.

```text
Codemap is warming up (initial background indexing in progress). Retry shortly, or use find/grep/read for live results.
```

### `search`

Use `query` to find a symbol or behavior. This example starts at the root of `grafana/grafana` and sets `workspace_scope` to `pkg`. Omit `workspace_scope` here to search the entire monorepo.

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

Find an identifier, error name, or edit saved to disk. Escape regex metacharacters in `pattern` to match them literally.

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

Match paths with a glob or set `pattern_type` to `"regex"` to match basenames. By default, only files are returned.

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

For one window, use `file_path` with `offset` and `limit`, or `start_line` and `end_line` (1-based, inclusive). For up to 20 windows, use `ranges` instead of a top-level `file_path`. The response labels them `Range 1`, `Range 2`, and so on.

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

Use `target: "index"` for index size or `target: "reads"` for [recorded reading activity](/usage/cli-and-analysis/). This request lists the two largest Go files by source size.

```json
{
  "name": "analyze",
  "arguments": { "target": "index", "language": "go", "sort": "size", "limit": 2 }
}
```

Read each array in `files.rows` in the order given by `files.columns`. This excerpt shows the columns and the offset for the next page:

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

In `.codemap/config.toml`, set `enabled = true` under `[related_terms]`. Split compound identifiers such as `DashboardQuota` into `["dashboard", "quota"]`. Keep a phrase like `"rate limit"` together when it names one concept.

```json
{ "name": "synonyms", "arguments": { "terms": ["quota"] } }
```

```text
Direct (showing 3 of 3; 3 in code): "allowance", "limit", "threshold"
```
