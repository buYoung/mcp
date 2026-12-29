use super::*;
use std::collections::HashMap;

/// The file's type declarations and the typed fields each declares, read on first use.
struct Owners<'a, 'tree> {
    nodes: &'a [(Node<'tree>, usize)],
    fields: HashMap<usize, fields::Fields>,
}

impl Owners<'_, '_> {
    fn field_type(
        &mut self,
        owner: Node<'_>,
        name: &str,
        language: &str,
        source: &[u8],
    ) -> Option<TypeReference> {
        self.fields
            .entry(owner.id())
            .or_insert_with(|| fields::Fields::of(owner, language, source))
            .get(name)
    }
}

fn count_arguments(node: Node<'_>) -> Option<usize> {
    if let Some(suffix) = child(node, &["call_suffix"]) {
        let mut count = child(suffix, &["value_arguments"]).map_or(0, |list| {
            children(list)
                .into_iter()
                .filter(|n| !matches!(n.kind(), "comment" | "line_comment" | "block_comment"))
                .count()
        });
        if child(suffix, &["annotated_lambda", "lambda_literal"]).is_some() {
            count += 1;
        }
        return Some(count);
    }
    node.child_by_field_name("arguments")
        .or_else(|| child(node, &["argument_list", "arguments", "value_arguments"]))
        .map(|list| {
            children(list)
                .into_iter()
                .filter(|node| !matches!(node.kind(), "comment"))
                .count()
        })
}

/// Languages whose bare calls and names reach members of the enclosing type.
fn has_implicit_members(language: &str) -> bool {
    matches!(
        language,
        "java" | "csharp" | "kotlin" | "scala" | "groovy" | "swift" | "cpp" | "ruby" | "dart"
    )
}

/// The field named by a receiver such as `this.f`, `self.f`, `$this->f` or `@f`.
fn self_field<'a>(receiver: &'a str, language: &str) -> Option<&'a str> {
    let field = match language {
        "php" => receiver.strip_prefix("$this->"),
        "cpp" => receiver.strip_prefix("this->"),
        "python" | "swift" => receiver.strip_prefix("self."),
        "ruby" => receiver.strip_prefix('@'),
        "powershell" => receiver.strip_prefix("$this."),
        "rust" | "go" => None,
        _ => receiver.strip_prefix("this."),
    }?;
    let allow_script_field = matches!(language, "typescript" | "javascript");
    (!field.is_empty()
        && field.chars().all(|c| {
            c.is_alphanumeric() || c == '_' || (allow_script_field && matches!(c, '$' | '#'))
        }))
    .then_some(field)
}

/// The receiver without the marks that test or assert that it is not null: `tool?` and
/// `tool!!` in Kotlin, `tool!` in Swift, Dart, C# and TypeScript. The call reaches the same
/// member with or without them.
fn without_null_marks<'a>(receiver: &'a str, language: &str) -> &'a str {
    if matches!(
        language,
        "kotlin" | "swift" | "dart" | "csharp" | "typescript"
    ) {
        receiver.trim_end_matches(['?', '!'])
    } else {
        receiver
    }
}

fn is_base_receiver(receiver: Option<&str>, language: &str) -> bool {
    matches!(
        (language, receiver),
        (
            "java" | "kotlin" | "scala" | "groovy" | "swift" | "dart" | "typescript" | "javascript",
            Some("super")
        ) | ("python", Some("super()"))
            | ("php", Some("parent"))
            | ("csharp", Some("base"))
    )
}

/// The type declaration whose instance `node` runs in: methods nested in methods and
/// JavaScript functions bind another receiver.
fn enclosing_owner<'a>(
    node: Node<'a>,
    owners: &[(Node<'a>, usize)],
    unit: &ImplementationUnit,
) -> Option<(Node<'a>, usize)> {
    let mut crossed_method = false;
    for parent in crate::parser::ancestors(node) {
        if let Some(owner) = owners.iter().find(|(owner, _)| owner.id() == parent.id()) {
            return Some(*owner);
        }
        if is_method(parent) {
            if crossed_method {
                return None;
            }
            crossed_method = true;
        }
        if matches!(
            parent.kind(),
            "function_expression" | "function_declaration"
        ) && matches!(unit.language.as_str(), "typescript" | "javascript")
        {
            return None;
        }
    }
    None
}

fn at_call(mut typ: TypeReference, node: Node<'_>) -> TypeReference {
    typ.range = range(node);
    typ
}

/// The receiver type of a call and how the receiver relates to it.
fn receiver_type(
    tree: &Tree,
    source: &[u8],
    navigation: &NavigationFile,
    call: &crate::parser::CallSite,
    node: Node<'_>,
    owners: &mut Owners<'_, '_>,
    unit: &ImplementationUnit,
) -> Option<(TypeReference, Vec<ReceiverStep>, ReceiverKind)> {
    let language = unit.language.as_str();
    let receiver = call
        .receiver
        .as_deref()
        .map(|receiver| without_null_marks(receiver, language));
    let is_self = matches!(receiver, Some("this" | "self" | "$this"))
        || language == "python" && receiver == Some("cls");
    let is_implicit = receiver.is_none() && has_implicit_members(language);
    if language == "rust" && (is_self || is_implicit) {
        return rust_enclosing_self_type(node, owners, unit, source)
            .map(|typ| (typ, Vec::new(), ReceiverKind::Value));
    }
    // Rust `self.field.method()` / `self.a.b.method()` resolves through the enclosing `impl`
    // owner's indexed fields (even when `struct` and `impl` live in different files).
    if language == "rust" {
        if let Some(rest) = receiver.and_then(|r| r.strip_prefix("self.")) {
            let parts: Vec<&str> = rest.split('.').collect();
            if (1..=2).contains(&parts.len())
                && parts
                    .iter()
                    .all(|p| !p.is_empty() && p.chars().all(|c| c.is_alphanumeric() || c == '_'))
            {
                let typ = rust_enclosing_self_type(node, owners, unit, source)?;
                let steps = parts
                    .into_iter()
                    .map(|p| ReceiverStep::Field(p.to_string()))
                    .collect();
                return Some((typ, steps, ReceiverKind::Value));
            }
        }
    }
    let is_base = is_base_receiver(receiver, language);
    let field = receiver.and_then(|receiver| self_field(receiver, language));
    if is_self || is_implicit || is_base || field.is_some() {
        let Some((owner_node, index)) = enclosing_owner(node, owners.nodes, unit) else {
            if language == "swift" && !is_base {
                let ext = swift_enclosing_extension_type(node, source)?;
                let steps = field
                    .map(|f| vec![ReceiverStep::Field(f.to_string())])
                    .unwrap_or_default();
                return Some((at_call(ext, node), steps, ReceiverKind::Value));
            }
            return None;
        };
        let owner = &unit.types[index];
        let owner_ref = || TypeReference {
            name: owner.qualified_name.clone(),
            arguments: owner.parameters.clone(),
            range: range(node),
            conditions: Vec::new(),
        };
        if let Some(field) = field {
            if let Some(typ) = owners.field_type(owner_node, field, language, source) {
                return Some((at_call(typ, node), Vec::new(), ReceiverKind::Value));
            }
            if owner.is_partial || !owner.bases.is_empty() {
                return Some((
                    owner_ref(),
                    vec![ReceiverStep::Field(field.to_string())],
                    ReceiverKind::Value,
                ));
            }
            return None;
        }
        if is_base {
            if let [base] = owner.bases.as_slice() {
                return Some((at_call(base.clone(), node), Vec::new(), ReceiverKind::Base));
            }
            if !owner.bases.is_empty() {
                return Some((owner_ref(), Vec::new(), ReceiverKind::Base));
            }
            return None;
        }
        // The type's own parameters stand for its arguments inside it.
        return Some((owner_ref(), Vec::new(), ReceiverKind::Value));
    }
    let receiver = receiver?;
    if !receiver
        .chars()
        .all(|c| c.is_alphanumeric() || "_$".contains(c))
    {
        return chained_receiver(tree, source, navigation, receiver, node, owners, unit);
    }
    if let Some(found) = declared_receiver_type(tree, source, navigation, receiver, node) {
        return found.map(|typ| (typ, Vec::new(), ReceiverKind::Value));
    }
    // An undeclared name in a type with implicit members may be one of its fields.
    if has_implicit_members(language) {
        if let Some((owner_node, index)) = enclosing_owner(node, owners.nodes, unit) {
            if let Some(typ) = owners.field_type(owner_node, receiver, language, source) {
                return Some((at_call(typ, node), Vec::new(), ReceiverKind::Value));
            }
            let owner = &unit.types[index];
            if !receiver
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
                && (owner.is_partial || !owner.bases.is_empty())
            {
                return Some((
                    TypeReference {
                        name: owner.qualified_name.clone(),
                        arguments: owner.parameters.clone(),
                        range: range(node),
                        conditions: Vec::new(),
                    },
                    vec![ReceiverStep::Field(receiver.to_string())],
                    ReceiverKind::Value,
                ));
            }
        } else if language == "swift"
            && !receiver
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
        {
            if let Some(ext) = swift_enclosing_extension_type(node, source) {
                return Some((
                    at_call(ext, node),
                    vec![ReceiverStep::Field(receiver.to_string())],
                    ReceiverKind::Value,
                ));
            }
        }
    }
    // A capitalized receiver that no binding declares names a type and its static members.
    // Rust and Go resolve `Type::f` and package members through their module resolver.
    if !matches!(language, "go" | "rust")
        && receiver
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase())
    {
        return Some((
            TypeReference {
                name: receiver.to_string(),
                arguments: Vec::new(),
                range: range(node),
                conditions: Vec::new(),
            },
            Vec::new(),
            ReceiverKind::Type,
        ));
    }
    None
}

fn swift_enclosing_extension_type(node: Node<'_>, source: &[u8]) -> Option<TypeReference> {
    let mut crossed_method = false;
    for parent in crate::parser::ancestors(node) {
        if parent.kind() == "class_declaration" && modifier(parent, "extension", source) {
            return parent
                .child_by_field_name("name")
                .and_then(|name| reference(name, source));
        }
        if is_method(parent) {
            if crossed_method {
                return None;
            }
            crossed_method = true;
        }
    }
    None
}

fn rust_enclosing_self_type(
    node: Node<'_>,
    owners: &Owners<'_, '_>,
    unit: &ImplementationUnit,
    source: &[u8],
) -> Option<TypeReference> {
    let mut crossed_method = false;
    for parent in crate::parser::ancestors(node) {
        if let Some((_, index)) = owners
            .nodes
            .iter()
            .find(|(owner, _)| owner.id() == parent.id())
        {
            let owner = &unit.types[*index];
            return Some(TypeReference {
                name: owner.qualified_name.clone(),
                arguments: owner.parameters.clone(),
                range: range(node),
                conditions: Vec::new(),
            });
        }
        if parent.kind() == "impl_item" {
            return parent
                .child_by_field_name("type")
                .and_then(|typ| reference(typ, source));
        }
        if is_method(parent) {
            if crossed_method {
                return None;
            }
            crossed_method = true;
        }
    }
    None
}

/// Resolves bounded compound receivers:
/// 1. Field chains (`this.a.b.m()`, `x.field.m()`, `x.a.b.m()`, up to 2 field steps).
/// 2. 1-step method-call return receivers (`f().m()`, `this.f().m()`, `x.f().m()`).
fn chained_receiver(
    tree: &Tree,
    source: &[u8],
    navigation: &NavigationFile,
    receiver: &str,
    node: Node<'_>,
    owners: &mut Owners<'_, '_>,
    unit: &ImplementationUnit,
) -> Option<(TypeReference, Vec<ReceiverStep>, ReceiverKind)> {
    let language = unit.language.as_str();
    // 1-step call-return receiver: `f().m()`, `this.f().m()`, `x.f().m()`.
    if let Some(open) = receiver.find('(') {
        if !receiver.ends_with(')') || receiver[..open].contains('(') {
            return None;
        }
        let callee_part = receiver[..open].trim();
        let args_part = receiver[open + 1..receiver.len() - 1].trim();
        let arg_count = if args_part.is_empty() {
            Some(0)
        } else if args_part.contains(['(', '{', '[']) {
            None
        } else {
            Some(args_part.split(',').count())
        };
        let (base_recv, method_name) = split_last_member(callee_part, language);
        if method_name.is_empty() || !method_name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return None;
        }
        let step = ReceiverStep::Call {
            name: method_name.to_string(),
            argument_count: arg_count,
        };
        let mut steps = Vec::new();
        let base_type = match base_recv {
            None if language == "rust" => rust_enclosing_self_type(node, owners, unit, source)?,
            None if has_implicit_members(language) => {
                let (_, index) = enclosing_owner(node, owners.nodes, unit)?;
                let owner = &unit.types[index];
                TypeReference {
                    name: owner.qualified_name.clone(),
                    arguments: owner.parameters.clone(),
                    range: range(node),
                    conditions: Vec::new(),
                }
            }
            Some(base) => {
                if let Some(simple) =
                    resolve_simple_root(tree, source, navigation, base, node, owners, unit)
                {
                    simple
                } else {
                    let (root_base, field_part) = split_last_member(base, language);
                    let root_base = root_base?;
                    let allow_script_field = matches!(language, "typescript" | "javascript");
                    if field_part.is_empty()
                        || !field_part.chars().all(|c| {
                            c.is_alphanumeric()
                                || c == '_'
                                || (allow_script_field && matches!(c, '$' | '#'))
                        })
                    {
                        return None;
                    }
                    let root_ty = resolve_simple_root(
                        tree, source, navigation, root_base, node, owners, unit,
                    )?;
                    steps.push(ReceiverStep::Field(field_part.to_string()));
                    root_ty
                }
            }
            None => return None,
        };
        steps.push(step);
        return Some((base_type, steps, ReceiverKind::Value));
    }
    // Field chains: `a.b`, `this.a.b`, `self.a.b`, `$this->a->b`, `this->a->b` (max 2 field steps).
    let sep = if language == "php" || (language == "cpp" && receiver.contains("->")) {
        "->"
    } else {
        "."
    };
    let raw_parts: Vec<&str> = receiver
        .split(sep)
        .map(|part| without_null_marks(part.trim(), language))
        .collect();
    if raw_parts.len() < 2 || raw_parts.len() > 3 {
        return None;
    }
    let root_part = raw_parts[0];
    let field_parts = &raw_parts[1..];
    let allow_script_field = matches!(language, "typescript" | "javascript");
    if !field_parts.iter().all(|p| {
        !p.is_empty()
            && p.chars().all(|c| {
                c.is_alphanumeric() || c == '_' || (allow_script_field && matches!(c, '$' | '#'))
            })
    }) {
        return None;
    }
    let root_type = resolve_simple_root(tree, source, navigation, root_part, node, owners, unit)?;
    let steps = field_parts
        .iter()
        .map(|f| ReceiverStep::Field((*f).to_string()))
        .collect();
    Some((root_type, steps, ReceiverKind::Value))
}

fn split_last_member<'a>(expr: &'a str, language: &str) -> (Option<&'a str>, &'a str) {
    let expr = expr.trim();
    if matches!(language, "php" | "cpp") {
        if let Some((base, name)) = expr.rsplit_once("->") {
            return (Some(without_null_marks(base.trim(), language)), name.trim());
        }
    }
    if let Some((base, name)) = expr.rsplit_once('.') {
        return (Some(without_null_marks(base.trim(), language)), name.trim());
    }
    (None, expr)
}

fn resolve_simple_root(
    tree: &Tree,
    source: &[u8],
    navigation: &NavigationFile,
    root: &str,
    node: Node<'_>,
    owners: &mut Owners<'_, '_>,
    unit: &ImplementationUnit,
) -> Option<TypeReference> {
    let language = unit.language.as_str();
    let root = without_null_marks(root, language);
    let is_self =
        matches!(root, "this" | "self" | "$this") || (language == "python" && root == "cls");
    if is_self {
        if language == "rust" {
            return rust_enclosing_self_type(node, owners, unit, source);
        }
        let (_, index) = enclosing_owner(node, owners.nodes, unit)?;
        let owner = &unit.types[index];
        return Some(TypeReference {
            name: owner.qualified_name.clone(),
            arguments: owner.parameters.clone(),
            range: range(node),
            conditions: Vec::new(),
        });
    }
    if !root
        .chars()
        .all(|c| c.is_alphanumeric() || "_$".contains(c))
    {
        return None;
    }
    if let Some(found) = declared_receiver_type(tree, source, navigation, root, node) {
        return found;
    }
    if has_implicit_members(language) {
        if let Some((owner_node, _)) = enclosing_owner(node, owners.nodes, unit) {
            if let Some(typ) = owners.field_type(owner_node, root, language, source) {
                return Some(at_call(typ, node));
            }
        }
    }
    None
}

/// The declared type of the nearest local binding or parameter named `receiver`:
/// `Some(None)` when that declaration has no written type, `None` when nothing declares it.
fn declared_receiver_type(
    tree: &Tree,
    source: &[u8],
    navigation: &NavigationFile,
    receiver: &str,
    node: Node<'_>,
) -> Option<Option<TypeReference>> {
    let mut candidates = Vec::new();
    for binding in navigation
        .local_bindings
        .iter()
        .filter(|binding| binding.name == receiver)
    {
        let Some(binding_node) = at(tree, &binding.range) else {
            continue;
        };
        let scope = imports::scope(binding_node);
        if !contains(scope, node) || binding_node.start_byte() > node.start_byte() {
            continue;
        }
        candidates.push((
            scope.end_byte() - scope.start_byte(),
            std::cmp::Reverse(binding_node.start_byte()),
            binding_node,
        ));
    }
    candidates.sort_by_key(|(size, position, _)| (*size, *position));
    if let Some((_, _, binding)) = candidates.first() {
        // A nearest binding without a written type shadows a typed outer binding.
        return Some(
            declarations::parameter_type(*binding).and_then(|typ| fields::declared(typ, source)),
        );
    }
    for parent in crate::parser::ancestors(node) {
        if is_method(parent) || matches!(parent.kind(), "arrow_function" | "lambda_expression") {
            let mut parameters = declarations::parameter_nodes(parent);
            parameters.extend(
                parent
                    .child_by_field_name("receiver")
                    .map(children)
                    .unwrap_or_default(),
            );
            for parameter in parameters {
                if declarations::parameter_name(parameter, source).as_deref() == Some(receiver) {
                    return Some(
                        declarations::parameter_type(parameter)
                            .and_then(|typ| fields::declared(typ, source)),
                    );
                }
            }
        }
    }
    None
}

pub(super) fn collect(
    tree: &Tree,
    source: &[u8],
    symbols: &[ExtractedSymbol],
    navigation: &NavigationFile,
    owners: &[(Node<'_>, usize)],
    unit: &mut ImplementationUnit,
    omitted: &mut usize,
) {
    let mut owners = Owners {
        nodes: owners,
        fields: HashMap::new(),
    };
    for call in &navigation.calls {
        if unit.calls.len() >= CALLS_PER_FILE {
            *omitted += 1;
            continue;
        }
        let Some(node) = at(tree, &call.range) else {
            continue;
        };
        let Some((receiver, receiver_steps, receiver_kind)) =
            receiver_type(tree, source, navigation, call, node, &mut owners, unit)
        else {
            continue;
        };
        let enclosing = symbols
            .iter()
            .filter(|symbol| {
                symbol.kind == "fn"
                    && symbol.range.start_line <= call.range.start_line
                    && call.range.end_line <= symbol.range.end_line
            })
            .min_by_key(|symbol| symbol.range.end_line - symbol.range.start_line)
            .map(|symbol| symbol.name.clone());
        unit.calls.push(DispatchCall {
            name: call.name.clone(),
            range: call.range.clone(),
            receiver,
            receiver_steps,
            namespace: namespace(node, &unit.namespace, source),
            enclosing_symbol: enclosing,
            argument_count: count_arguments(node),
            conditions: call_conditions(node, source),
            receiver_kind,
        });
    }
}
