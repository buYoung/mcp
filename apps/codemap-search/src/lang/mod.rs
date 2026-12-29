//! Parser-side language knowledge: one [`LanguageSpec`] per supported language, plus a
//! static registry resolving a source extension to its spec.
//!
//! ## Why this module exists
//! The tree-sitter extraction in [`crate::parser`] is a single generic tree-walk. Every
//! place where the walk needs language-specific behavior — grammar/query selection, the
//! `is_test`/`is_exported`/`is_deprecated` flags, docstring promotion, owner (enclosing
//! type) resolution, and the C-family/ASM name-extraction cluster — is expressed as a hook
//! on the [`LanguageSpec`] trait. Each language file states only its differences; the trait
//! default implementations encode the common (TypeScript-family) behavior.
//!
//! ## Add-a-language recipe
//! To support a new tree-sitter language:
//! 1. Add the grammar crate to `apps/codemap-search/Cargo.toml` (one Cargo dependency).
//! 2. Add one file `lang/<name>.rs` with a `struct <Name>Spec;` implementing
//!    [`LanguageSpec`] — its query string, compiled-query getter (lazy `OnceLock`), its
//!    [`LanguageSpec::extensions`] list, and the hooks whose behavior differs from the
//!    defaults (e.g. [`LanguageSpec::qualified_name_separator`],
//!    [`LanguageSpec::is_import_line`]).
//! 3. Add one registry entry in [`spec_for_ext`] mapping the file extension(s) to a
//!    `&'static <Name>Spec`, and one entry in [`ALL_SPECS`] so the new extensions join the
//!    [`source_extensions`] allowlist.
//!
//! No edits to [`crate::parser`], `crate::callers`, or `crate::workspace` are needed: the
//! generic walk resolves the spec from the registry and calls the hooks, the extension
//! allowlist is derived from [`ALL_SPECS`], and `callers` delegates separators / import-line
//! detection to the spec.

mod asm;
mod bash;
pub(crate) mod bundled_grammars;
pub(crate) mod c_family;
mod cmake;
mod component;
mod containerfile;
mod csharp;
mod css;
mod dart;
mod format_support;
mod go;
mod graphql;
mod groovy;
mod hcl;
mod html;
mod java;
mod javascript;
mod json;
mod kotlin;
mod less;
mod lua;
mod make;
mod markdown;
mod nix;
mod php;
mod powershell;
mod proto;
mod python;
mod ruby;
mod rust;
mod scala;
mod sql;
mod starlark;
mod swift;
mod toml;
mod typescript;
mod xml;
mod yaml;
mod zsh;

use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;
use tree_sitter::{Language, Node, Query};

/// Outcome of the C-family/ASM accept-and-name cluster: either skip this query match
/// entirely (preserving the original `continue` semantics) or accept it with a name.
pub(crate) enum NameDecision {
    /// Discard this match (the walk's `continue`).
    Skip,
    /// Accept this match with the resolved symbol name.
    Name(String),
}

/// Per-language behavior for the generic extraction walk in [`crate::parser`]. Default
/// implementations encode the common (TypeScript-family) behavior; each language file
/// overrides only the hooks where it differs.
pub(crate) trait LanguageSpec: Sync {
    /// Stable language label used by ranking and language hints.
    fn language_name(&self) -> &'static str;

    /// The tree-sitter grammar for `ext`. One spec may serve multiple dialect extensions
    /// backed by the same grammar (TypeScript: ts/mts/cts; JavaScript: js/jsx/mjs/cjs).
    fn grammar(&self, ext: &str) -> Language;

    /// The compiled query for `ext` (lazy, compiled once per grammar via `OnceLock`).
    fn query(&self, ext: &str) -> &'static Query;

    /// Optional tags-only auxiliary query for `ext`, compiled against the same grammar as
    /// [`Self::query`]. `None` keeps indexing auxiliary text empty for languages that do
    /// not ship a `queries/<lang>/tags.scm` hook.
    fn tags_query(&self, _ext: &str) -> Option<&'static Query> {
        None
    }

    /// Optional query for statically identifiable collection write/read endpoints.
    fn static_collection_query(&self, _ext: &str) -> Option<&'static Query> {
        None
    }

    /// The source-file extensions this spec serves (no leading dot). Unioned across all
    /// specs in [`ALL_SPECS`] to derive the source-extension allowlist
    /// ([`source_extensions`]) consumed by `workspace::is_source_extension`.
    fn extensions(&self) -> &'static [&'static str];

    /// Additional accepted language-hint spellings that are not file extensions.
    fn aliases(&self) -> &'static [&'static str] {
        &[]
    }

    /// Exact basenames served by this spec when extension matching is insufficient.
    fn exact_names(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether approximate caller scanning is meaningful for this language.
    fn caller_scan_enabled(&self) -> bool {
        true
    }

    /// Reject a query capture whose nearest declaration boundary contains tree-sitter recovery
    /// nodes. Ordinary programming-language specs accept captures by default.
    fn capture_is_valid(&self, _capture_name: &str, _node: Node<'_>, _source: &[u8]) -> bool {
        true
    }

    /// Optional format-specific import conversion for a granular `@nav.import` capture. `None`
    /// delegates to the programming-language import decoder in the shared parser.
    fn import_entries_for_capture(
        &self,
        _node: Node<'_>,
        _source: &[u8],
    ) -> Option<Vec<crate::parser::ImportEntry>> {
        None
    }

    /// Optional format-specific call conversion for a granular `@nav.call` capture. `None`
    /// delegates to the shared programming-language call decoder.
    fn call_sites_for_capture(
        &self,
        _node: Node<'_>,
        _source: &[u8],
    ) -> Option<Vec<crate::parser::CallSite>> {
        None
    }

    /// Optional format-specific local-binding conversion for a granular `@local.scope`
    /// capture. `None` delegates to the shared programming-language binding decoder.
    fn local_bindings_for_capture(
        &self,
        _node: Node<'_>,
        _source: &[u8],
    ) -> Option<Vec<crate::parser::LocalBinding>> {
        None
    }

    /// Optional format-specific reference conversion for a granular `@local.reference` capture.
    /// `None` delegates to the shared parser's ordinary identifier conversion.
    fn reference_sites_for_capture(
        &self,
        _node: Node<'_>,
        _source: &[u8],
    ) -> Option<Vec<crate::parser::ReferenceSite>> {
        None
    }

    /// Structured formats keep AST dependency references independently of the optional source
    /// navigation-reference setting used by programming languages.
    fn always_store_references(&self, _ext: &str) -> bool {
        false
    }

    /// Whether the full source participates in the bounded format-text search field.
    fn indexes_format_text(&self) -> bool {
        false
    }

    /// Whether this spec's runtime query includes `@nav.*` / `@local.*` captures. `false`
    /// means `ExtractedFile.navigation` stays `None`; `true` means extraction ran and may
    /// produce `Some(NavigationFile { calls: vec![], .. })`.
    fn navigation_enabled(&self, _ext: &str) -> bool {
        false
    }

    /// The separator between an owning type and a member in a qualified symbol name
    /// (`callers` annotation display). Default `"."` matches every class-nested language;
    /// only Rust overrides to `"::"`.
    fn qualified_name_separator(&self) -> &'static str {
        "."
    }

    /// Whether `line` (already trimmed by the caller via `trim_start`) is an import/use
    /// statement in this language, so a name appearing there is excluded from
    /// non-call-reference reporting. Default encodes the TypeScript-family rule
    /// (`import` / `require(`); each language file overrides with its own construct.
    fn is_import_line(&self, line: &str) -> bool {
        let trimmed = line.trim_start();
        trimmed.starts_with("import ")
            || trimmed.starts_with("require(")
            || trimmed.contains("require(")
    }

    /// Pre-pass collecting file-wide exported symbol names before the match loop (TS
    /// `export { ... }` specifiers; ASM `.globl`/`.global` directives). Default: no-op.
    fn collect_exported_names(&self, _root: Node, _source: &[u8], _out: &mut HashSet<String>) {}

    /// Exports that rename a declaration or binding (TS/JS `export { name as alias }`, with or
    /// without `from`): the alias as the local name, the original as the imported name.
    /// Default: none.
    fn renamed_exports(&self, _root: Node, _source: &[u8]) -> Vec<crate::parser::ImportEntry> {
        Vec::new()
    }

    /// Refine a single-capture symbol kind that depends on the node itself (Go `type_spec`,
    /// Kotlin `class`/`interface`). `capture_name` is the query capture; `kind` is the
    /// already-resolved static kind. Default: return `kind` unchanged.
    fn refine_kind(&self, _capture_name: &str, _node: Node, kind: &'static str) -> &'static str {
        kind
    }

    /// Resolve a final symbol kind when it depends on source text rather than node shape alone.
    fn symbol_kind_for_capture(
        &self,
        capture_name: &str,
        node: Node<'_>,
        _source: &[u8],
        default_kind: &'static str,
    ) -> String {
        self.refine_kind(capture_name, node, default_kind)
            .to_string()
    }

    /// Additional names represented by the same granular query capture.
    fn additional_symbol_names_for_capture(
        &self,
        _capture_name: &str,
        _node: Node<'_>,
        _source: &[u8],
        _primary_name: &str,
    ) -> Vec<String> {
        Vec::new()
    }

    /// The C-family/ASM accept-and-name cluster: filter out non-symbol matches and extract
    /// the symbol name from the declarator chain / label / macro. Returns `None` when this
    /// language has no special handling for `capture_name` (the walk then uses the generic
    /// `symbol_name`/`find_name` path). Default: `None`.
    fn name_for_capture(
        &self,
        _capture_name: &str,
        _node: Node,
        _kind: &str,
        _ext: &str,
        _source: &[u8],
        _asm_meta_kind_text: &Option<String>,
    ) -> Option<NameDecision> {
        None
    }

    /// Adjust the start node for the preceding-comment walk (Python `decorated_definition`,
    /// TS `export_statement`, Go outer declaration). Default: the node itself.
    fn docstring_anchor<'a>(&self, node: Node<'a>) -> Node<'a> {
        node
    }

    /// Language-specific docstring fallback when the comment-promotion path yields `None`
    /// (Python inline `"""` docstrings, Go plain `//` doc comments). Default: `None`.
    fn docstring_fallback(
        &self,
        _node: Node,
        _source: &[u8],
        _comments: &[String],
    ) -> Option<String> {
        None
    }

    /// Whether the symbol at `node` is a test. Default encodes the TypeScript-family rule:
    /// a path-indicated test file or a `test`-kind call expression.
    fn is_test(
        &self,
        node: Node,
        _name: &str,
        kind: &str,
        file_path: &str,
        _source: &[u8],
        _comments_text: &str,
    ) -> bool {
        let _ = node;
        let is_test_call = kind == "test";
        path_indicates_test(file_path) || is_test_call
    }

    /// Whether the symbol at `node` is part of the public API. Default encodes the
    /// TypeScript-family rule: an `export` ancestor or a name in the exported-names set.
    fn is_exported(
        &self,
        node: Node,
        name: &str,
        _kind: &str,
        _source: &[u8],
        exported_names: &HashSet<String>,
    ) -> bool {
        has_ancestor_export(node) || exported_names.contains(name)
    }

    /// Whether the symbol at `node` is deprecated. Default: a `@deprecated` marker in the
    /// docstring (no attribute parsing).
    fn is_deprecated(
        &self,
        _node: Node,
        _source: &[u8],
        docstring: &Option<String>,
        _comments_text: &str,
    ) -> bool {
        docstring
            .as_ref()
            .is_some_and(|d| d.contains("@deprecated"))
    }

    /// Resolve the enclosing *type* (owner) of the symbol at `node`, or `None`. Default
    /// implementation performs the generic ancestor walk using the owner-kind tables.
    fn find_owner(&self, node: Node, ext: &str, source: &[u8]) -> Option<String> {
        generic_find_owner(self, node, ext, source)
    }

    /// Node kinds that terminate the owner ancestor-walk with `None`.
    fn owner_stop_kinds(&self, _ext: &str) -> &'static [&'static str] {
        &[]
    }

    /// Named type-container node kinds whose `name` is the owner of a member inside them.
    fn owner_type_container_kinds(&self, _ext: &str) -> &'static [&'static str] {
        &[]
    }

    /// Container node kinds transparent to ownership (a member inside belongs to the next
    /// enclosing named type).
    fn owner_passthrough_kinds(&self, _ext: &str) -> &'static [&'static str] {
        &[]
    }

    /// Owner resolution for an in-loop named type container, given the language can refine
    /// it (Rust `impl_item`/`trait_item`/`enum_item`, Go `type_spec`). Returns `Some(result)`
    /// to short-circuit the walk with that result, or `None` to fall through to the generic
    /// type-container/passthrough handling. Default: `None`.
    fn owner_for_container<'a>(
        &self,
        _current: Node<'a>,
        _source: &[u8],
    ) -> Option<Option<String>> {
        None
    }
}

/// Resolve a source extension to its [`LanguageSpec`], or `None` for an unsupported
/// extension (the walk then returns an empty `ExtractedFile`).
pub(crate) fn spec_for_ext(ext: &str) -> Option<&'static dyn LanguageSpec> {
    match ext {
        "rs" => Some(&rust::RustSpec),
        "py" => Some(&python::PythonSpec),
        "ts" | "tsx" | "mts" | "cts" => Some(&typescript::TypeScriptSpec),
        "js" | "jsx" | "mjs" | "cjs" => Some(&javascript::JavaScriptSpec),
        "go" => Some(&go::GoSpec),
        "java" => Some(&java::JavaSpec),
        "cs" => Some(&csharp::CsharpSpec),
        "php" => Some(&php::PhpSpec),
        "rb" => Some(&ruby::RubySpec),
        "lua" => Some(&lua::LuaSpec),
        "kt" | "kts" => Some(&kotlin::KotlinSpec),
        "swift" => Some(&swift::SwiftSpec),
        "dart" => Some(&dart::DartSpec),
        "scala" | "sc" => Some(&scala::ScalaSpec),
        "groovy" | "gradle" => Some(&groovy::GroovySpec),
        "ps1" | "psm1" => Some(&powershell::PowerShellSpec),
        "c" => Some(&c_family::c::CSpec),
        "h" | "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => Some(&c_family::cpp::CppSpec),
        "s" | "S" | "asm" => Some(&asm::AsmSpec),
        "sql" => Some(&sql::SqlSpec),
        "json" | "jsonc" => Some(&json::JsonSpec),
        "toml" => Some(&toml::TomlSpec),
        "yaml" | "yml" => Some(&yaml::YamlSpec),
        "html" | "htm" => Some(&html::HtmlSpec),
        "xml" | "xsd" | "xsl" | "xslt" | "plist" | "csproj" | "props" | "targets" => {
            Some(&xml::XmlSpec)
        }
        "css" => Some(&css::CssSpec),
        "less" => Some(&less::LessSpec),
        "vue" => Some(&component::VueSpec),
        "astro" => Some(&component::AstroSpec),
        "svelte" => Some(&component::SvelteSpec),
        "sh" | "bash" => Some(&bash::BashSpec),
        "zsh" => Some(&zsh::ZshSpec),
        "hcl" | "tf" | "tfvars" => Some(&hcl::HclSpec),
        "proto" => Some(&proto::ProtoSpec),
        "graphql" | "gql" => Some(&graphql::GraphqlSpec),
        "mk" => Some(&make::MakeSpec),
        "cmake" => Some(&cmake::CmakeSpec),
        "bzl" => Some(&starlark::StarlarkSpec),
        "nix" => Some(&nix::NixSpec),
        "md" | "mdx" => Some(&markdown::MarkdownSpec),
        _ => None,
    }
}

pub(crate) fn language_name_for_extension(ext: &str) -> Option<&'static str> {
    let normalized = ext.to_ascii_lowercase();
    spec_for_ext(&normalized)
        .map(LanguageSpec::language_name)
        .or(match normalized.as_str() {
            "sass" => Some("sass"),
            _ => None,
        })
}

/// Resolve ordinary extensions and exact basenames through the shared language registry.
pub(crate) fn spec_for_path(path: &Path) -> Option<&'static dyn LanguageSpec> {
    let exact = path.file_name().and_then(|name| name.to_str());
    ALL_SPECS
        .iter()
        .copied()
        .find(|spec| exact.is_some_and(|name| spec.exact_names().contains(&name)))
        .or_else(|| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref()
                .and_then(spec_for_ext)
        })
}

pub(crate) fn language_name_for_path(path: &Path) -> Option<&'static str> {
    spec_for_path(path)
        .map(LanguageSpec::language_name)
        .or_else(|| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .and_then(language_name_for_extension)
        })
}

/// Optional, noise-prone language families that are parsed on explicit requests but only
/// participate in index-backed and default filesystem-tool discovery when enabled in config.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OptionalLanguageGroup {
    Document,
    Shell,
    Infrastructure,
    Interface,
    Build,
}

/// Classify optional formats from the canonical language registry so extension and exact-name
/// exceptions stay owned by their `LanguageSpec`:
/// - infrastructure includes HCL/Terraform, Dockerfile, and Nix;
/// - build includes Makefile/`.mk`, CMakeLists.txt/`.cmake`, and BUILD/BUILD.bazel/`.bzl`.
pub(crate) fn optional_language_group_for_path(path: &Path) -> Option<OptionalLanguageGroup> {
    match spec_for_path(path)?.language_name() {
        "document" => Some(OptionalLanguageGroup::Document),
        "bash" | "zsh" => Some(OptionalLanguageGroup::Shell),
        "hcl" | "dockerfile" | "nix" => Some(OptionalLanguageGroup::Infrastructure),
        "proto" | "graphql" => Some(OptionalLanguageGroup::Interface),
        "make" | "cmake" | "starlark" => Some(OptionalLanguageGroup::Build),
        _ => None,
    }
}

pub(crate) fn is_supported_source_path(path: &Path) -> bool {
    spec_for_path(path).is_some()
        || path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(is_non_tree_sitter_extension)
}

/// Only tree-sitter languages/composite components participate in approximate caller scans.
pub(crate) fn supports_caller_scan(path: &Path) -> bool {
    spec_for_path(path).is_some_and(LanguageSpec::caller_scan_enabled)
        || path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(is_composite_extension)
}

pub(crate) fn normalize_language_hint(hint: &str) -> Option<&'static str> {
    let normalized = hint.trim().trim_start_matches('.').to_ascii_lowercase();
    ALL_SPECS
        .iter()
        .copied()
        .find(|spec| {
            spec.language_name() == normalized
                || spec.extensions().contains(&normalized.as_str())
                || spec.aliases().contains(&normalized.as_str())
        })
        .map(LanguageSpec::language_name)
        .or((normalized == "sass").then_some("sass"))
}

pub(crate) fn normalize_extension_hint(hint: &str) -> Option<String> {
    let normalized = hint.trim().trim_start_matches('.').to_ascii_lowercase();
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

/// Every registered [`LanguageSpec`], one per supported language. The source-extension
/// allowlist ([`source_extensions`]) is the union of each spec's [`LanguageSpec::extensions`].
/// Adding a language appends one entry here (alongside the one [`spec_for_ext`] arm).
static ALL_SPECS: &[&dyn LanguageSpec] = &[
    &rust::RustSpec,
    &python::PythonSpec,
    &typescript::TypeScriptSpec,
    &javascript::JavaScriptSpec,
    &go::GoSpec,
    &java::JavaSpec,
    &csharp::CsharpSpec,
    &php::PhpSpec,
    &ruby::RubySpec,
    &lua::LuaSpec,
    &kotlin::KotlinSpec,
    &swift::SwiftSpec,
    &dart::DartSpec,
    &scala::ScalaSpec,
    &groovy::GroovySpec,
    &powershell::PowerShellSpec,
    &c_family::c::CSpec,
    &c_family::cpp::CppSpec,
    &asm::AsmSpec,
    &sql::SqlSpec,
    &json::JsonSpec,
    &toml::TomlSpec,
    &yaml::YamlSpec,
    &html::HtmlSpec,
    &xml::XmlSpec,
    &css::CssSpec,
    &less::LessSpec,
    &component::VueSpec,
    &component::AstroSpec,
    &component::SvelteSpec,
    &bash::BashSpec,
    &zsh::ZshSpec,
    &hcl::HclSpec,
    &containerfile::ContainerfileSpec,
    &proto::ProtoSpec,
    &graphql::GraphqlSpec,
    &make::MakeSpec,
    &markdown::MarkdownSpec,
    &cmake::CmakeSpec,
    &starlark::StarlarkSpec,
    &nix::NixSpec,
];

/// Composite component formats combine a dedicated outer tree-sitter grammar with embedded
/// JavaScript/TypeScript and style grammars. Keep their eligibility in this registry module so
/// workspace walking and ranking remain centralized.
const COMPOSITE_SOURCE_EXTENSIONS: &[&str] = &["vue", "astro", "svelte"];
const NON_TREE_SITTER_SOURCE_EXTENSIONS: &[&str] = &["sass"];

pub(crate) fn is_composite_extension(ext: &str) -> bool {
    COMPOSITE_SOURCE_EXTENSIONS.contains(&ext)
}

pub(crate) fn is_non_tree_sitter_extension(ext: &str) -> bool {
    NON_TREE_SITTER_SOURCE_EXTENSIONS.contains(&ext)
}

pub(crate) fn is_known_language(language: &str) -> bool {
    ALL_SPECS
        .iter()
        .any(|spec| spec.language_name() == language)
}

/// The source-file extensions codemap-search understands, derived once as the union of
/// every spec's [`LanguageSpec::extensions`] in [`ALL_SPECS`]. Replaces the former
/// hand-maintained `workspace::SOURCE_EXTENSIONS` literal so adding a language never edits
/// `workspace.rs`. Membership-only (a `HashSet`); no caller depends on ordering.
pub fn source_extensions() -> &'static HashSet<&'static str> {
    static SOURCE_EXTENSIONS: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SOURCE_EXTENSIONS.get_or_init(|| {
        ALL_SPECS
            .iter()
            .flat_map(|spec| spec.extensions().iter().copied())
            .chain(COMPOSITE_SOURCE_EXTENSIONS.iter().copied())
            .chain(NON_TREE_SITTER_SOURCE_EXTENSIONS.iter().copied())
            .collect()
    })
}

// ---------------------------------------------------------------------------
// Shared helpers used by default trait impls and/or by more than one language file.
// Moved verbatim from parser/mod.rs.
// ---------------------------------------------------------------------------

pub(crate) fn contains_case_insensitive(text: &str, pattern: &str) -> bool {
    text.to_ascii_lowercase()
        .contains(&pattern.to_ascii_lowercase())
}

fn strip_rust_raw_string(s: &str) -> Option<String> {
    if !s.starts_with('r') {
        return None;
    }
    let mut hash_count = 0;
    let chars: Vec<char> = s.chars().collect();
    if chars.len() < 2 {
        return None;
    }
    let mut idx = 1;
    while idx < chars.len() && chars[idx] == '#' {
        hash_count += 1;
        idx += 1;
    }
    if idx < chars.len() && chars[idx] == '"' {
        let start_len = 1 + hash_count + 1;
        if s.len() >= start_len * 2 - 1 {
            let suffix_starts = s.len() - (1 + hash_count);
            if s.as_bytes()[suffix_starts] == b'"' {
                let mut valid_end = true;
                for i in 0..hash_count {
                    if s.as_bytes()[suffix_starts + 1 + i] != b'#' {
                        valid_end = false;
                        break;
                    }
                }
                if valid_end {
                    return Some(s[start_len..suffix_starts].to_string());
                }
            }
        }
    }
    None
}

pub(crate) fn strip_quotes(s: &str) -> String {
    let trimmed = s.trim();
    if let Some(stripped) = strip_rust_raw_string(trimmed) {
        return stripped;
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let mut quote_idx = 0;
    while quote_idx < chars.len() {
        let c = chars[quote_idx];
        if c == '"' || c == '\'' || c == '`' {
            break;
        }
        let c_lower = c.to_ascii_lowercase();
        if c_lower == 'r' || c_lower == 'f' || c_lower == 'b' || c_lower == 'u' {
            quote_idx += 1;
        } else {
            break;
        }
    }
    let has_prefixed_quote = quote_idx > 0
        && chars
            .get(quote_idx)
            .is_some_and(|character| matches!(character, '"' | '\'' | '`'));
    let mut s_stripped = if has_prefixed_quote {
        &trimmed[quote_idx..]
    } else {
        trimmed
    };
    // The `"""` and `'''` branches strip 3 chars identically by design; merging them is
    // extraction semantics frozen by the packaging brief (Child 03 owns this), so suppress
    // rather than refactor.
    #[allow(clippy::if_same_then_else)]
    if s_stripped.starts_with("\"\"\"") && s_stripped.ends_with("\"\"\"") && s_stripped.len() >= 6 {
        s_stripped = &s_stripped[3..s_stripped.len() - 3];
    } else if s_stripped.starts_with("'''") && s_stripped.ends_with("'''") && s_stripped.len() >= 6
    {
        s_stripped = &s_stripped[3..s_stripped.len() - 3];
    } else if ((s_stripped.starts_with('"') && s_stripped.ends_with('"'))
        || (s_stripped.starts_with('\'') && s_stripped.ends_with('\''))
        || (s_stripped.starts_with('`') && s_stripped.ends_with('`')))
        && s_stripped.len() >= 2
    {
        s_stripped = &s_stripped[1..s_stripped.len() - 1];
    }
    s_stripped.to_string()
}

pub(crate) fn clean_docstring(comments: &[String]) -> Option<String> {
    if comments.is_empty() {
        return None;
    }
    let mut cleaned_lines = Vec::new();
    let mut comments_ordered = comments.to_vec();
    comments_ordered.reverse();

    // Only doc-comments become docstrings. Plain `//` / `#` line comments and
    // non-doc `/* */` blocks are NOT promoted (Child 03 — they leaked before).
    // Python `"""` docstrings are handled separately by get_python_inline_docstring.
    for comment in comments_ordered {
        let trimmed = comment.trim();
        if trimmed.starts_with("///") {
            cleaned_lines.push(trimmed.trim_start_matches("///").trim().to_string());
        } else if trimmed.starts_with("//!") {
            cleaned_lines.push(trimmed.trim_start_matches("//!").trim().to_string());
        } else if trimmed.starts_with("/**") {
            // rustdoc / JSDoc block comment.
            let content = trimmed
                .trim_start_matches("/**")
                .trim_end_matches("*/")
                .trim();
            for line in content.lines() {
                let line_trimmed = line
                    .trim()
                    .trim_start_matches('*')
                    .trim()
                    .trim_end_matches('*')
                    .trim();
                cleaned_lines.push(line_trimmed.to_string());
            }
        }
        // Anything else (plain `//`, `#`, non-doc `/* */`) is intentionally skipped.
    }

    let joined = cleaned_lines.join("\n").trim().to_string();
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

/// Does the path indicate a test file, using segment/suffix boundaries rather than a
/// raw `contains("test")` (which false-matches `attestation.rs`, `latest.rs`, `contest.rs`).
pub(crate) fn path_indicates_test(file_path: &str) -> bool {
    let path = file_path.to_lowercase();
    let file_name = path.rsplit(['/', '\\']).next().unwrap_or(&path);
    path.contains("/tests/")
        || path.starts_with("tests/")
        || path.contains("/test/")
        || path.starts_with("test/")
        || path.contains("/__tests__/")
        || path.starts_with("__tests__/")
        || file_name.starts_with("test_")
        || file_name.contains("_test.")
        || file_name.contains(".test.")
        || file_name.contains("_spec.")
        || file_name.contains(".spec.")
}

/// True if `node` is lexically inside one of `fn_kinds` (a function/method/closure body),
/// i.e. a function-local declaration — never public API regardless of name or default
/// visibility. The Go uppercase-name and Kotlin default-public export rules must defer to
/// this so a local `val`/`var` isn't reported as exported. Unknown kinds in `fn_kinds`
/// simply never match, so over-listing is safe.
/// Whether tree-sitter recovery left a capture usable, for the languages that reject recovered
/// captures. A declaration (`symbol.*`) is kept when its recovery nodes all lie inside its
/// `body`: one unparsed statement must not remove the enclosing method, class and namespace.
/// Every other capture, and a declaration without a `body`, is rejected on any recovery node.
pub(crate) fn is_capture_intact(capture_name: &str, node: Node<'_>) -> bool {
    if !node.has_error() {
        return true;
    }
    let body = capture_name
        .starts_with("symbol.")
        .then(|| node.child_by_field_name("body"))
        .flatten();
    let Some(body) = body else {
        return false;
    };
    (0..node.child_count())
        .filter_map(|index| node.child(index))
        .all(|child| child.id() == body.id() || !(child.has_error() || child.is_missing()))
}

pub(crate) fn is_inside_function(node: Node, fn_kinds: &[&str]) -> bool {
    crate::parser::ancestors(node).any(|current| fn_kinds.contains(&current.kind()))
}

fn has_ancestor_export(node: Node) -> bool {
    crate::parser::ancestors(node)
        .take(3)
        .any(|n| n.kind() == "export_statement")
}

pub(crate) fn find_name(node: Node, source: &[u8]) -> Option<String> {
    if node.kind() == "identifier"
        || node.kind() == "type_identifier"
        || node.kind() == "field_identifier"
    {
        return Some(node.utf8_text(source).unwrap_or("").to_string());
    }
    if let Some(name_node) = node.child_by_field_name("name") {
        return Some(name_node.utf8_text(source).unwrap_or("").to_string());
    }
    for i in 0..node.child_count() {
        let child = node.child(i).unwrap();
        let k = child.kind();
        if k == "identifier" || k == "type_identifier" || k == "field_identifier" {
            return Some(child.utf8_text(source).unwrap_or("").to_string());
        }
    }
    None
}

/// Java/Kotlin: does the declaration's `modifiers` carry an annotation named `target`?
/// Shared by Java and Kotlin specs.
pub(crate) fn has_annotation(node: Node, target: &str, source: &[u8]) -> bool {
    for i in 0..node.child_count() {
        let child = node.child(i).unwrap();
        if child.kind() == "modifiers" && annotation_subtree_contains(child, target, source) {
            return true;
        }
    }
    false
}

/// The text of a declaration's own `modifiers` child, or empty without one. Shared by the
/// Groovy and Scala specs.
pub(crate) fn modifiers_text<'source>(node: Node, source: &'source [u8]) -> &'source str {
    let mut cursor = node.walk();
    let modifiers = node
        .children(&mut cursor)
        .find(|child| child.kind() == "modifiers");
    modifiers
        .and_then(|modifiers| modifiers.utf8_text(source).ok())
        .unwrap_or_default()
}

/// The literal rest of a sourced script path after its computed leading part, as `lib/x.sh` in
/// `$(dirname "$0")/lib/x.sh` or `..\x.ps1` in `$PSScriptRoot\..\x.ps1`; the whole path when
/// no part is computed. `None` when its last part is computed too, as in `$dir/$name.sh`.
pub(crate) fn literal_path_tail(path: &str) -> Option<&str> {
    if !path.contains(['$', '`']) {
        return Some(path);
    }
    let computed = path.rfind(['$', ')', '}', '`'])?;
    let separator = computed + path[computed..].find(['/', '\\'])?;
    let tail = path[separator + 1..].trim_matches(['"', '\'']);
    (!tail.is_empty()).then_some(tail)
}

/// Recursively: does `node`'s subtree contain a `marker_annotation` / `annotation` whose
/// simple name equals `target`? Compares the simple name so `@org.junit.Test` matches and
/// `@TestFactory` does not. Shared by Java and Kotlin specs.
pub(crate) fn annotation_subtree_contains(node: Node, target: &str, source: &[u8]) -> bool {
    let kind = node.kind();
    if kind == "marker_annotation" || kind == "annotation" {
        if let Ok(text) = node.utf8_text(source) {
            let body = text.trim_start_matches('@').trim();
            let head = body.split('(').next().unwrap_or(body).trim();
            let simple = head.rsplit('.').next().unwrap_or(head).trim();
            if simple == target {
                return true;
            }
        }
    }
    for i in 0..node.child_count() {
        if annotation_subtree_contains(node.child(i).unwrap(), target, source) {
            return true;
        }
    }
    false
}

/// The generic owner ancestor-walk shared by the default [`LanguageSpec::find_owner`].
/// Languages with pre-walk specials (Go receiver, C++ out-of-line) override `find_owner`
/// and call this for the generic tail; in-loop named-container specials are supplied via
/// [`LanguageSpec::owner_for_container`].
pub(crate) fn generic_find_owner<S: LanguageSpec + ?Sized>(
    spec: &S,
    node: Node,
    ext: &str,
    source: &[u8],
) -> Option<String> {
    let stop_kinds = spec.owner_stop_kinds(ext);
    let type_container_kinds = spec.owner_type_container_kinds(ext);
    let passthrough_kinds = spec.owner_passthrough_kinds(ext);

    for current in crate::parser::ancestors(node) {
        let kind = current.kind();

        // Crossed a function/closure/lambda scope or an anonymous-type body before reaching
        // a named type container → the symbol is local, not a member: yield None.
        if stop_kinds.contains(&kind) {
            return None;
        }

        // Language-specific in-loop named containers (Rust impl/trait/enum, Go type_spec).
        if let Some(result) = spec.owner_for_container(current, source) {
            return result;
        }

        // Generic named type containers (class/interface/enum/record/object).
        if type_container_kinds.contains(&kind) {
            let name = current.child_by_field_name("name")?;
            return name.utf8_text(source).ok().map(|t| t.to_string());
        }

        // Module/namespace/companion-object/body containers are transparent — keep walking.
        if passthrough_kinds.contains(&kind) {
            continue;
        }

        // An unrecognized container before any type container: stop conservatively (None)
        // rather than risk attributing a wrong owner across an unmodeled scope.
        return None;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sourced_paths_keep_the_literal_rest_after_a_computed_leading_part() {
        let cases = [
            ("./lib.sh", Some("./lib.sh")),
            ("$(dirname \"$0\")/lib.sh", Some("lib.sh")),
            ("$ROOT/$LIBDIR/core/common.bash", Some("core/common.bash")),
            ("${0:A:h}/lib.zsh", Some("lib.zsh")),
            ("$DIR\"/lib.sh", Some("lib.sh")),
            ("$PSScriptRoot\\..\\src\\lib.ps1", Some("..\\src\\lib.ps1")),
            ("$dir/$name.sh", None),
            ("$module", None),
        ];
        for (path, expected) in cases {
            assert_eq!(literal_path_tail(path), expected, "{path}");
        }
    }

    #[test]
    fn fifth_priority_language_hints_and_extensions_are_registered() {
        let cases = [
            ("cs", "csharp"),
            ("c#", "csharp"),
            ("c-sharp", "csharp"),
            ("csharp", "csharp"),
            ("php", "php"),
            ("rb", "ruby"),
            ("ruby", "ruby"),
            ("lua", "lua"),
        ];
        for (hint, expected) in cases {
            assert_eq!(normalize_language_hint(hint), Some(expected), "{hint}");
        }
        for extension in ["cs", "php", "rb", "lua"] {
            assert!(source_extensions().contains(extension), "{extension}");
        }
    }

    #[test]
    fn fifth_priority_queries_compile_against_their_grammars() {
        for extension in ["cs", "php", "rb", "lua"] {
            let spec = spec_for_ext(extension).expect("language must be registered");
            let _ = spec.grammar(extension);
            let _ = spec.query(extension);
            assert!(spec.tags_query(extension).is_some(), "{extension}");
            assert!(spec.navigation_enabled(extension), "{extension}");
        }
    }

    #[test]
    fn sixth_priority_language_hints_extensions_and_aliases_are_registered() {
        let cases = [
            ("swift", "swift"),
            ("dart", "dart"),
            ("scala", "scala"),
            ("sc", "scala"),
            ("groovy", "groovy"),
            ("gradle", "groovy"),
            ("powershell", "powershell"),
            ("pwsh", "powershell"),
            ("ps1", "powershell"),
            ("psm1", "powershell"),
        ];
        for (hint, expected) in cases {
            assert_eq!(normalize_language_hint(hint), Some(expected), "{hint}");
        }
        for extension in [
            "swift", "dart", "scala", "sc", "groovy", "gradle", "ps1", "psm1",
        ] {
            assert!(source_extensions().contains(extension), "{extension}");
        }
    }

    #[test]
    fn sixth_priority_queries_compile_against_every_registered_extension() {
        for extension in [
            "swift", "dart", "scala", "sc", "groovy", "gradle", "ps1", "psm1",
        ] {
            let spec = spec_for_ext(extension).expect("language must be registered");
            let _ = spec.grammar(extension);
            let _ = spec.query(extension);
            assert!(spec.tags_query(extension).is_some(), "{extension}");
            assert!(spec.navigation_enabled(extension), "{extension}");
        }
    }

    #[test]
    fn seventh_priority_nix_hint_extension_and_queries_are_registered() {
        assert_eq!(normalize_language_hint("nix"), Some("nix"));
        assert_eq!(normalize_language_hint(".nix"), Some("nix"));
        assert!(source_extensions().contains("nix"));
        let spec = spec_for_ext("nix").expect("Nix must be registered");
        let _ = spec.grammar("nix");
        let _ = spec.query("nix");
        assert!(spec.tags_query("nix").is_some());
        assert!(spec.navigation_enabled("nix"));
        assert!(!spec.caller_scan_enabled());
        assert!(spec.always_store_references("nix"));
    }

    #[test]
    fn document_group_hints_extensions_and_queries_are_registered() {
        assert_eq!(normalize_language_hint("document"), Some("document"));
        assert_eq!(normalize_language_hint("markdown"), Some("document"));
        assert_eq!(normalize_language_hint("mdx"), Some("document"));
        for extension in ["md", "mdx"] {
            assert!(source_extensions().contains(extension));
            let spec = spec_for_ext(extension).expect("Markdown must be registered");
            assert_eq!(spec.language_name(), "document");
            let _ = spec.query(extension);
        }
    }
}
