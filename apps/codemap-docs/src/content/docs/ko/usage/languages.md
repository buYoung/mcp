---
title: 지원 언어 및 색인 규칙
description: 확장자별 색인 대상과 선택형 언어 그룹, 파일 제외 규칙, 자동 색인 한도를 확인합니다.
---

`search`는 색인에서 검색합니다. 색인에 없는 파일은 [find, grep, read](/ko/usage/tools/)로 디스크에서 직접 찾거나 읽으세요.

## 프로그래밍 언어

| 언어 | 확장자 |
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

## 데이터, 마크업, 컴포넌트

| 형식 | 확장자 | 색인 대상 |
|---|---|---|
| JSON / JSONC | `.json`, `.jsonc` | 키, 중첩 키 경로, 텍스트 값 |
| TOML | `.toml` | 키, 중첩 키 경로, 텍스트 값 |
| YAML | `.yaml`, `.yml` | 키, 중첩 키 경로, 텍스트 값 |
| HTML | `.html`, `.htm` | 태그, `id`, `class` |
| XML과 파생 형식 | `.xml`, `.xsd`, `.xsl`, `.xslt`, `.plist`, `.csproj`, `.props`, `.targets` | XML 태그와 속성 |
| CSS | `.css` | 선택자, 사용자 정의 속성, 키프레임 이름 |
| Less | `.less` | 스타일 규칙과 믹스인(`#identifier(...)`) |
| Sass | `.sass` | 들여쓰기 Sass 규칙 |
| Vue / Astro / Svelte | `.vue`, `.astro`, `.svelte` | 마크업과 내장 JS/TS, CSS/Sass/Less |

JSON5와 SCSS는 색인하지 않습니다.

## 선택형 언어 그룹

아래 그룹은 기본적으로 색인하지 않습니다. 예를 들어 Markdown과 MDX를 색인하려면 `.codemap/config.toml`에서 문서 지원을 켜세요.

```toml
[index.language_support]
is_document_support_enabled = true
```

| 키 | 확장자 / 파일명 |
|---|---|
| `is_document_support_enabled` | `.md`, `.mdx` |
| `is_shell_support_enabled` | `.sh`, `.bash`, `.zsh` |
| `is_infrastructure_support_enabled` | `.hcl`, `.tf`, `.tfvars`, `Dockerfile`, `.nix` |
| `is_interface_support_enabled` | `.proto`, `.graphql`, `.gql` |
| `is_build_support_enabled` | `Makefile`, `.mk`, `CMakeLists.txt`, `.cmake`, `BUILD`, `BUILD.bazel`, `.bzl` |

## 제외 파일과 색인 한도

아래 확장자와 패턴은 항상 색인에서 제외됩니다.

| 구분 | 확장자 / 패턴 |
|---|---|
| 일반 텍스트 | `.txt` 중 `CMakeLists.txt`(선택형 빌드 그룹)를 제외한 파일 |
| 인증정보 | `auth.toml` |
| 잠금 파일 | `*.lock`, `package-lock.json`, `npm-shrinkwrap.json`, `pnpm-lock.yaml`, `yarn.lock`, `bun.lock`, `bun.lockb`, `Cargo.lock`, `Gemfile.lock`, `composer.lock`, `poetry.lock`, `Pipfile.lock` |
| 소스 맵 | `*.map` |
| 축소 파일(Minified) | `*.min.js`, `*.min.mjs`, `*.min.cjs`, `*.min.css`, `*.min.html` |
| 번들 | `*.bundle.js`, `*.bundle.mjs`, `*.bundle.cjs`, `*.bundle.css` |

**디렉터리 제외**: `excluded_directories`를 지정하지 않으면 서버가 기본 목록을 씁니다. 서버가 `.codemap/config.toml`을 처음 만들 때는 감지한 프로젝트에 맞춰 [디렉터리 제외 패턴](/ko/configuration/#디렉터리-제외-규칙)을 기록합니다. 설정에 목록이 있으면 기본 목록 대신 그 목록을 씁니다.

**무시 규칙**: 서버는 `.gitignore`와 전역 gitignore를 따릅니다. `.git/info/exclude`도 기본으로 적용합니다(`[index.exclude]`의 `use_git_exclude = true`). 더 제외할 경로는 저장소 루트의 `.codemapignore`에 gitignore 문법으로 적으세요.

`find`와 `grep`에 `include_ignored: true`를 넘기면 위 규칙을 건너뜁니다. 단, 이 옵션을 켜거나 제외 목록을 비워도 버전 관리 도구의 내부 폴더와 `.codemap`, `.codemap-index`, 설정한 색인 폴더는 순회하지 않습니다.

**MCP 색인 한도**: `.codemap/config.toml`의 `[index]`에서 서버가 언제 어떤 파일을 색인할지 정합니다.

- 기본값인 `mode = "auto"`는 Git, Mercurial, Jujutsu 저장소(`.git`, `.hg`, `.jj`)에서 동작합니다. 서버 시작 시 기존 색인을 불러오지 못하면 색인이 필요한 첫 요청에서 파일 수를 확인하고 색인을 시작합니다.
- `auto_max_files`의 기본값은 색인 대상 파일 `50,000`개입니다. 이보다 크면 한도를 높이거나 `mode = "on"`으로 바꾼 뒤 서버를 다시 시작하세요. `mode = "off"`여도 `find`, `grep`, `read`는 쓸 수 있습니다.
- `max_file_bytes`(기본 `1 MiB`)보다 큰 파일은 색인하지 않습니다.

POSIX 셸에서 다음과 같이 실행하면 상세 진단 로그가 `stderr`로 나옵니다.

```sh
RUST_LOG=debug codemap-search mcp
```
