use std::collections::HashSet;
use std::sync::OnceLock;

use tree_sitter::{Language, Node, Query};

use super::{
    generic_find_owner, has_annotation, is_inside_function, path_indicates_test, LanguageSpec,
    NameDecision,
};
use crate::parser::{CodeRange, ImportEntry, ImportKind};

const QUERY_STR: &str = concat!(
    include_str!("../../queries/swift/symbols.scm"),
    "\n",
    include_str!("../../queries/swift/navigation.scm")
);
const TAGS_QUERY_STR: &str = include_str!("../../queries/swift/tags.scm");

fn query() -> &'static Query {
    static QUERY: OnceLock<Query> = OnceLock::new();
    QUERY.get_or_init(|| {
        Query::new(&tree_sitter_swift::LANGUAGE.into(), QUERY_STR)
            .expect("Failed to compile Swift query")
    })
}

fn tags_query() -> &'static Query {
    static QUERY: OnceLock<Query> = OnceLock::new();
    QUERY.get_or_init(|| {
        Query::new(&tree_sitter_swift::LANGUAGE.into(), TAGS_QUERY_STR)
            .expect("Failed to compile Swift tags query")
    })
}

fn range_for_node(node: Node<'_>) -> CodeRange {
    let start = node.start_position();
    let end = node.end_position();
    CodeRange {
        start_line: start.row + 1,
        start_col: start.column + 1,
        end_line: end.row + 1,
        end_col: end.column + 1,
    }
}

fn declaration_text<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    node.utf8_text(source).unwrap_or_default()
}

fn declaration_header<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    let start = node.start_byte();
    let end = node
        .child_by_field_name("body")
        .or_else(|| {
            let mut cursor = node.walk();
            let found = node.named_children(&mut cursor).find(|c| {
                matches!(
                    c.kind(),
                    "function_body"
                        | "class_body"
                        | "enum_class_body"
                        | "protocol_body"
                        | "computed_property"
                )
            });
            found
        })
        .map_or(node.end_byte(), |body| body.start_byte());
    source
        .get(start..end)
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .unwrap_or_default()
}

pub(crate) struct SwiftSpec;

impl LanguageSpec for SwiftSpec {
    fn language_name(&self) -> &'static str {
        "swift"
    }

    fn grammar(&self, _ext: &str) -> Language {
        tree_sitter_swift::LANGUAGE.into()
    }

    fn query(&self, _ext: &str) -> &'static Query {
        query()
    }

    fn tags_query(&self, _ext: &str) -> Option<&'static Query> {
        Some(tags_query())
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["swift"]
    }

    fn navigation_enabled(&self, _ext: &str) -> bool {
        true
    }

    fn name_for_capture(
        &self,
        capture_name: &str,
        node: Node<'_>,
        _kind: &str,
        _ext: &str,
        _source: &[u8],
        _asm_meta_kind_text: &Option<String>,
    ) -> Option<NameDecision> {
        if capture_name == "symbol.property"
            && is_inside_function(
                node,
                &["function_declaration", "init_declaration", "lambda_literal"],
            )
        {
            return Some(NameDecision::Skip);
        }
        None
    }

    fn refine_kind(&self, capture_name: &str, node: Node<'_>, kind: &'static str) -> &'static str {
        if capture_name != "symbol.swift_type" {
            return kind;
        }
        match node
            .child_by_field_name("declaration_kind")
            .map(|child| child.kind())
        {
            Some("struct") => "struct",
            Some("enum") => "enum",
            Some("actor") => "class",
            Some("extension") => "type",
            _ => "class",
        }
    }

    fn import_entries_for_capture(
        &self,
        node: Node<'_>,
        source: &[u8],
    ) -> Option<Vec<ImportEntry>> {
        let text = declaration_text(node, source).trim();
        let (_, after_import) = text.split_once("import ")?;
        let body = after_import.trim();
        let body = [
            "typealias ",
            "struct ",
            "class ",
            "enum ",
            "protocol ",
            "let ",
            "var ",
            "func ",
        ]
        .iter()
        .find_map(|prefix| body.strip_prefix(prefix))
        .unwrap_or(body);
        if body.is_empty() {
            return Some(Vec::new());
        }
        let module = body.split('.').next()?.trim();
        Some(vec![ImportEntry {
            local_name: module.to_string(),
            imported_name: None,
            source: Some(body.to_string()),
            kind: ImportKind::Namespace,
            range: range_for_node(node),
        }])
    }

    fn is_import_line(&self, line: &str) -> bool {
        let trimmed = line.trim_start();
        trimmed.starts_with("import ")
            || trimmed.starts_with("@testable import ")
            || trimmed.starts_with("public import ")
            || trimmed.starts_with("internal import ")
            || trimmed.starts_with("package import ")
            || trimmed.starts_with("private import ")
            || trimmed.starts_with("fileprivate import ")
    }

    fn is_test(
        &self,
        node: Node<'_>,
        name: &str,
        _kind: &str,
        file_path: &str,
        source: &[u8],
        _comments_text: &str,
    ) -> bool {
        path_indicates_test(file_path)
            || file_path.contains("Tests/")
            || has_annotation(node, "Test", source)
            || (name.starts_with("test")
                && name.len() > 4
                && name.as_bytes()[4].is_ascii_uppercase()
                && file_path.ends_with("Tests.swift"))
    }

    fn is_exported(
        &self,
        node: Node<'_>,
        _name: &str,
        _kind: &str,
        source: &[u8],
        _exported_names: &HashSet<String>,
    ) -> bool {
        let header = declaration_header(node, source);
        header
            .split(|character: char| character.is_whitespace() || character == '(')
            .any(|token| matches!(token, "public" | "open"))
    }

    fn is_deprecated(
        &self,
        node: Node<'_>,
        source: &[u8],
        docstring: &Option<String>,
        _comments_text: &str,
    ) -> bool {
        let header = declaration_header(node, source).to_ascii_lowercase();
        (header.contains("@available") && header.contains("deprecated"))
            || docstring
                .as_ref()
                .is_some_and(|docstring| docstring.contains("@deprecated"))
    }

    fn find_owner(&self, node: Node<'_>, ext: &str, source: &[u8]) -> Option<String> {
        generic_find_owner(self, node, ext, source)
    }

    fn owner_stop_kinds(&self, _ext: &str) -> &'static [&'static str] {
        &["function_declaration", "lambda_literal"]
    }

    fn owner_type_container_kinds(&self, _ext: &str) -> &'static [&'static str] {
        &["class_declaration", "protocol_declaration"]
    }

    fn owner_passthrough_kinds(&self, _ext: &str) -> &'static [&'static str] {
        &["class_body", "enum_class_body", "protocol_body"]
    }
}
