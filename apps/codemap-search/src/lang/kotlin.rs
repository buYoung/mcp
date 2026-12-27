//! Kotlin language spec: query, compiled query, and the Kotlin-specific extraction hooks.

use std::sync::OnceLock;
use tree_sitter::{Language, Node, Query};

use super::{
    annotation_subtree_contains, generic_find_owner, has_annotation, is_inside_function,
    LanguageSpec, NameDecision,
};

// Kotlin: `class` and `interface` share the `class_declaration` node; the concrete
// kind is resolved in code from the presence of an `interface` keyword child (see the
// `symbol.ktclass` arm).
const KOTLIN_QUERY_STR: &str = concat!(
    include_str!("../../queries/kotlin/symbols.scm"),
    "\n",
    include_str!("../../queries/kotlin/navigation.scm")
);

const KOTLIN_TAGS_QUERY_STR: &str = include_str!("../../queries/kotlin/tags.scm");
const KOTLIN_STATIC_COLLECTION_QUERY_STR: &str =
    include_str!("../../queries/kotlin/static_collection_edges.scm");

fn get_kotlin_query() -> &'static Query {
    static KOTLIN_QUERY: OnceLock<Query> = OnceLock::new();
    KOTLIN_QUERY.get_or_init(|| {
        Query::new(&super::bundled_grammars::KOTLIN.into(), KOTLIN_QUERY_STR)
            .expect("Failed to compile Kotlin query")
    })
}

fn get_kotlin_tags_query() -> &'static Query {
    static KOTLIN_TAGS_QUERY: OnceLock<Query> = OnceLock::new();
    KOTLIN_TAGS_QUERY.get_or_init(|| {
        Query::new(
            &super::bundled_grammars::KOTLIN.into(),
            KOTLIN_TAGS_QUERY_STR,
        )
        .expect("Failed to compile Kotlin tags query")
    })
}

fn get_kotlin_static_collection_query() -> &'static Query {
    static QUERY: OnceLock<Query> = OnceLock::new();
    QUERY.get_or_init(|| {
        Query::new(
            &super::bundled_grammars::KOTLIN.into(),
            KOTLIN_STATIC_COLLECTION_QUERY_STR,
        )
        .expect("Failed to compile Kotlin static collection query")
    })
}

/// Kotlin annotation lookup. Like [`super::has_annotation`], but also recovers
/// tree-sitter-kotlin-ng's quirk where a *top-level* annotation carrying arguments
/// (`@Deprecated("msg")`) parses as a detached `annotated_expression` sibling instead of the
/// following declaration's modifier.
fn kotlin_has_annotation(node: Node, target: &str, source: &[u8]) -> bool {
    if has_annotation(node, target, source) {
        return true;
    }
    let mut sibling = node.prev_sibling();
    while let Some(current) = sibling {
        match current.kind() {
            "annotated_expression" | "annotation" => {
                if annotation_subtree_contains(current, target, source) {
                    return true;
                }
                sibling = current.prev_sibling();
            }
            "comment" | "line_comment" | "block_comment" => sibling = current.prev_sibling(),
            _ => break,
        }
    }
    false
}

/// Kotlin: members are public by default, so a declaration is exported unless it carries
/// a `private` / `internal` / `protected` visibility modifier — or is a function-local
/// declaration (local `val`/`var`/`fun`), which is never public API.
fn kotlin_is_exported(node: Node, source: &[u8]) -> bool {
    if is_inside_function(node, &["function_declaration", "anonymous_function"]) {
        return false;
    }
    for i in 0..node.child_count() {
        let child = node.child(i).unwrap();
        if child.kind() == "modifiers" {
            for j in 0..child.child_count() {
                let modifier = child.child(j).unwrap();
                if modifier.kind() == "visibility_modifier" {
                    if let Ok(text) = modifier.utf8_text(source) {
                        return text.trim() == "public";
                    }
                }
            }
        }
    }
    true
}

/// Kotlin: `class` and `interface` are both `class_declaration`; disambiguate via the
/// presence of an `interface` keyword child token.
fn kotlin_class_kind(node: Node) -> &'static str {
    for i in 0..node.child_count() {
        if node.child(i).unwrap().kind() == "interface" {
            return "interface";
        }
    }
    "class"
}

pub(crate) struct KotlinSpec;

impl LanguageSpec for KotlinSpec {
    fn language_name(&self) -> &'static str {
        "kotlin"
    }

    fn grammar(&self, _ext: &str) -> Language {
        super::bundled_grammars::KOTLIN.into()
    }

    fn query(&self, _ext: &str) -> &'static Query {
        get_kotlin_query()
    }

    fn tags_query(&self, _ext: &str) -> Option<&'static Query> {
        Some(get_kotlin_tags_query())
    }

    fn static_collection_query(&self, _ext: &str) -> Option<&'static Query> {
        Some(get_kotlin_static_collection_query())
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["kt", "kts"]
    }

    fn navigation_enabled(&self, _ext: &str) -> bool {
        true
    }

    fn is_import_line(&self, line: &str) -> bool {
        line.trim_start().starts_with("import ")
    }

    fn name_for_capture(
        &self,
        capture_name: &str,
        node: Node,
        _kind: &str,
        _ext: &str,
        _source: &[u8],
        _asm_meta_kind_text: &Option<String>,
    ) -> Option<NameDecision> {
        if capture_name == "symbol.property"
            && is_inside_function(
                node,
                &["function_declaration", "anonymous_function", "lambda_literal"],
            )
        {
            return Some(NameDecision::Skip);
        }
        None
    }

    fn refine_kind(&self, capture_name: &str, node: Node, kind: &'static str) -> &'static str {
        if capture_name == "symbol.ktclass" {
            kotlin_class_kind(node)
        } else {
            kind
        }
    }

    fn is_test(
        &self,
        node: Node,
        _name: &str,
        _kind: &str,
        file_path: &str,
        source: &[u8],
        _comments_text: &str,
    ) -> bool {
        super::path_indicates_test(file_path) || kotlin_has_annotation(node, "Test", source)
    }

    fn is_exported(
        &self,
        node: Node,
        _name: &str,
        _kind: &str,
        source: &[u8],
        _exported_names: &std::collections::HashSet<String>,
    ) -> bool {
        kotlin_is_exported(node, source)
    }

    fn is_deprecated(
        &self,
        node: Node,
        source: &[u8],
        _docstring: &Option<String>,
        _comments_text: &str,
    ) -> bool {
        kotlin_has_annotation(node, "Deprecated", source)
    }

    fn find_owner(&self, node: Node, ext: &str, source: &[u8]) -> Option<String> {
        generic_find_owner(self, node, ext, source)
    }

    fn owner_stop_kinds(&self, _ext: &str) -> &'static [&'static str] {
        &[
            "function_declaration",
            "anonymous_function",
            "lambda_literal",
            // anonymous object expression: `object { ... }`
            "object_literal",
        ]
    }

    fn owner_type_container_kinds(&self, _ext: &str) -> &'static [&'static str] {
        &["class_declaration", "object_declaration"]
    }

    fn owner_passthrough_kinds(&self, _ext: &str) -> &'static [&'static str] {
        &["class_body", "companion_object", "enum_class_body"]
    }
}
