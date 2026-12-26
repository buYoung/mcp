---
title: CLI & Analysis
description: Build an index, search for symbols, and inspect index size and MCP reading activity.
---

## CLI subcommands

From the repository root, build the index. Wait for `Indexed directory .` before searching.

```sh
codemap-search index .
```

In the same directory, replace `SaveDashboard` with a symbol from a [supported file](/usage/languages/). The CLI prints matching file paths, one per line.

```sh
codemap-search search SaveDashboard
```

| Command | Purpose |
|---|---|
| `codemap-search index [dir]` | Index a directory (default `.`) |
| `codemap-search search <query> [-l N]` | Return up to `N` matches (default `10`); use `--language-hint` or `--extension-hint` to influence ranking |
| `codemap-search codemap [--path P]` | Map the repository, a folder, or a file. For a compact root map, use `--format llms-txt` without `--path` |
| `codemap-search parse <file>` | Print extracted symbols as JSON |
| `codemap-search tokenize <ident>` | Split an identifier into tokens |
| `codemap-search mcp [--no-call-log]` | Start the stdio server for an [MCP client](/getting-started/client-setup/) |
| `codemap-search codex-config [--server-name NAME]` | Print Codex output settings without editing the client configuration |
| `codemap-search analyze index [--path DIR]` | Inspect an existing index |
| `codemap-search analyze reads [--path DIR]` | Summarize recorded MCP activity |
| `codemap-search benchmark --queries <file> [--dir D]` | Compare baseline and BM25 search using a JSON file of queries |

## Index and read analysis (`analyze`)

Run inside the repository or pass `--path DIR`. To list the ten largest source files in the index without rebuilding it:

```sh
codemap-search analyze index --sort size --limit 10
```

To limit the report to Rust files with `src/` in their path:

```sh
codemap-search analyze index --path . --language rust --filter src/
```

To see which files returned the most source bytes through MCP `read`, `search`, and `grep`:

```sh
codemap-search analyze reads --sort bytes --limit 20
```

To inspect only MCP `search` calls that returned files with `src/` in their path over the last 14 days:

```sh
codemap-search analyze reads --days 14 --tool search --filter src/
```

For totals by tool instead of file rows:

```sh
codemap-search analyze reads --view summary --format json
```

In JSON, `status: "index_missing"` means there's no saved index yet. `status: "no_records"` means there's no activity log yet. CLI searches don't count as MCP calls.

| Option | Target | Description |
|---|---|---|
| `--path DIR` | Both | Repository directory to inspect |
| `--limit N`, `-n N` | Both | File rows per page (default `20`; `0` returns all) |
| `--offset N` | Both | File rows to skip for pagination |
| `--sort KEY`, `-s KEY` | `index` | `stored` (uncompressed extraction JSON bytes, default), `size` (source file bytes), `lines`, `symbols`, `literals`, `path` |
| `--sort KEY`, `-s KEY` | `reads` | `reads` (count, default), `bytes` (`Results` bytes), `size` (source file bytes), `last`, `path` |
| `--order asc\|desc` | Both | Ascending for `path` by default, descending for other keys |
| `--filter TEXT`, `-f TEXT` | Both | Case-sensitive path substring filter (literal, not glob) |
| `--view summary\|files\|full` | Both | `summary` (totals and per-language/tool breakdowns), `files` (totals and file rows), or `full` (all sections, default) |
| `--format table\|json` | Both | Human-readable tables (default) or compact JSON |
| `--language NAME`, `-l NAME` | `index` | Filter by indexed language |
| `--days N`, `-d N` | `reads` | Rolling `1–30` day window (default `7`) |
| `--tool read\|search\|grep`, `-t NAME` | `reads` | Filter to a single tool |
| `--no-compare` | `reads` | Skip comparison with the preceding window. Comparison is available only for `1–15` days because retention is 30 days |

## MCP `analyze` tool

The MCP `analyze` tool uses the active workspace and defaults to `view: "files"` and `limit: 10` (range `1–100`). For `reads`, MCP sorts by `bytes` by default, while the CLI sorts by `reads`.

```json
{"name":"analyze","arguments":{"target":"reads","sort":"bytes","limit":10}}
```

If `page.next_offset` is a number, pass it as `offset` with the same filters and sort order. See the [index response example](/usage/tools/#analyze).

## Report sections and metrics

| Section | Contents |
|---|---|
| Index footprint (`index`) | Indexed files, segments, index size on disk, uncompressed extraction JSON bytes, and call/reference counts |
| Languages and symbols (`index`) | Files, lines, symbols, exported symbols, literals, and docstrings per language |
| Files and freshness (`index`) | Indexed files with disk size, symbol/literal counts, and modified/missing status |
| Current/previous window (`reads`) | Calls, errors, unique files, `Reads`, `Response`/`Results` bytes, and delta vs previous window |
| Tool and daily activity (`reads`) | Per-tool calls, errors, latency, and UTC daily breakdown |
| Returned files (`reads`) | Per-file `Reads`, `Results` bytes, last seen timestamp, and repeat reads (2+ responses) |

- **`Reads`**: One count per file for each successful response that returned source lines or search snippets.
- **`Results` vs `Response`**: `Results` measures UTF-8 bytes of delivered file source and snippets; `Response` measures the full MCP response text, including headings, declarations, and omission notes.

The server stores call metadata in `.codemap/analysis.sqlite3` without queries or source text. Start it with `codemap-search mcp --no-call-log` to stop recording new calls. Existing records retain their 30-day window from the time of each call.
