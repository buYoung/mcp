---
title: Supported Languages & Indexing
description: Supported programming languages, data and markup formats, optional language groups, excluded files, and indexing limits.
---

The index powers `search`. To look up a file that isn't indexed, use [find, grep, or read](/usage/tools/) on disk.

## Programming languages

| Language | Extensions |
|---|---|
| Rust | `.rs` |
| Python | `.py` |
| TypeScript / TSX | `.ts`, `.tsx`, `.mts`, `.cts` |
| JavaScript / JSX | `.js`, `.jsx`, `.mjs`, `.cjs` |
| Go | `.go` |
| Java | `.java` |
| Kotlin | `.kt`, `.kts` |
| C | `.c` |
| C++ | `.h`, `.cpp`, `.cc`, `.cxx`, `.hpp`, `.hh`, `.hxx` |
| C# | `.cs` |
| PHP | `.php` |
| Ruby | `.rb` |
| Lua | `.lua` |
| Assembly / GAS | `.s`, `.S`, `.asm` |
| Swift | `.swift` |
| Dart | `.dart` |
| Scala | `.scala`, `.sc` |
| Groovy / Gradle | `.groovy`, `.gradle` |
| PowerShell | `.ps1`, `.psm1` |
| SQL | `.sql` |

## Data, markup, and components

| Format | Extensions | Indexed structure |
|---|---|---|
| JSON / JSONC | `.json`, `.jsonc` | Keys, nested key paths, and text values |
| TOML | `.toml` | Keys, nested key paths, and text values |
| YAML | `.yaml`, `.yml` | Keys, nested key paths, and text values |
| HTML | `.html`, `.htm` | Tags, `id`, and `class` |
| XML and derivatives | `.xml`, `.xsd`, `.xsl`, `.xslt`, `.plist`, `.csproj`, `.props`, `.targets` | XML tags and attributes |
| CSS | `.css` | Selectors, custom properties, and keyframe names |
| Less | `.less` | Rules and mixins (`#identifier(...)`) |
| Sass | `.sass` | Indented Sass rules |
| Vue / Astro / Svelte | `.vue`, `.astro`, `.svelte` | Markup plus embedded JS/TS and CSS/Sass/Less |

JSON5 and SCSS are not indexed.

## Optional language groups

These groups are off by default. To include Markdown and MDX in the index, set the document key to `true` in `.codemap/config.toml`:

```toml
[index.language_support]
is_document_support_enabled = true
```

| Key | Extensions / filenames |
|---|---|
| `is_document_support_enabled` | `.md`, `.mdx` |
| `is_shell_support_enabled` | `.sh`, `.bash`, `.zsh` |
| `is_infrastructure_support_enabled` | `.hcl`, `.tf`, `.tfvars`, `Dockerfile`, `.nix` |
| `is_interface_support_enabled` | `.proto`, `.graphql`, `.gql` |
| `is_build_support_enabled` | `Makefile`, `.mk`, `CMakeLists.txt`, `.cmake`, `BUILD`, `BUILD.bazel`, `.bzl` |

## Excluded files and indexing limits

The following extensions and patterns are always skipped during indexing:

| Category | Extensions / patterns |
|---|---|
| Plain text | `.txt` except `CMakeLists.txt` (optional build group) |
| Credentials | `auth.toml` |
| Lockfiles | `*.lock`, `package-lock.json`, `npm-shrinkwrap.json`, `pnpm-lock.yaml`, `yarn.lock`, `bun.lock`, `bun.lockb`, `Cargo.lock`, `Gemfile.lock`, `composer.lock`, `poetry.lock`, `Pipfile.lock` |
| Source maps | `*.map` |
| Minified files | `*.min.js`, `*.min.mjs`, `*.min.cjs`, `*.min.css`, `*.min.html` |
| Bundles | `*.bundle.js`, `*.bundle.mjs`, `*.bundle.cjs`, `*.bundle.css` |

**Directory exclusions.** Without an `excluded_directories` setting, the server uses a built-in list. When it creates `.codemap/config.toml`, it writes [directory patterns](/configuration/#directory-exclusions) based on the projects it detects. A configured list replaces the built-in list.

**Ignore files.** The server respects `.gitignore`, global gitignore, and by default `.git/info/exclude` (`use_git_exclude = true` under `[index.exclude]`). To skip additional paths, add Git-style patterns to `.codemapignore` in the repository root.

For `find` and `grep`, `include_ignored: true` bypasses those exclusions. Even with that option or an empty directory list, walks still skip VCS internals, `.codemap`, `.codemap-index`, and the configured index directory.

**MCP indexing limits.** In `.codemap/config.toml`, the `[index]` settings control when and what the server indexes:

- `mode = "auto"` requires a Git, Mercurial, or Jujutsu repository (`.git`, `.hg`, `.jj`). The server can load an existing index at startup. Otherwise, the first index-backed request triggers the size check and initial indexing.
- `auto_max_files` defaults to `50,000` indexable files. If the repository exceeds the limit, raise it or set `mode = "on"` and restart the server. With `mode = "off"`, `find`, `grep`, and `read` still work.
- Files larger than `max_file_bytes` (default `1 MiB`) are not indexed.

To send detailed diagnostics to `stderr` in a POSIX shell:

```sh
RUST_LOG=debug codemap-search mcp
```
