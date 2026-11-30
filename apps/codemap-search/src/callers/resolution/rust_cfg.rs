//! A bounded three-valued subset of Rust cfg, using explicitly supplied target facts.
use tree_sitter::Node;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Condition {
    True,
    /// Depends solely on Cargo `feature = "..."` predicates (no unknown OS/arch/`cfg_attr`).
    /// Strict proof consumers (`condition_at`) still treat this as `None`, while call/import
    /// resolution treats unambiguous feature-gated code as resolvable.
    Feature,
    False,
    Unknown,
}

impl Condition {
    pub(super) fn is_resolvable(self) -> bool {
        matches!(self, Self::True | Self::Feature)
    }

    pub fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::False, _) | (_, Self::False) => Self::False,
            (Self::True, Self::True) => Self::True,
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            _ => Self::Feature,
        }
    }
    fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::True, _) | (_, Self::True) => Self::True,
            (Self::False, Self::False) => Self::False,
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            _ => Self::Feature,
        }
    }
    fn not(self) -> Self {
        match self {
            Self::True => Self::False,
            Self::False => Self::True,
            Self::Feature => Self::Feature,
            Self::Unknown => Self::Unknown,
        }
    }
}

fn target_family_matches(target_os: &str, family: &str) -> Condition {
    let known = match target_os {
        "windows" => Some("windows"),
        "macos" | "linux" | "freebsd" | "netbsd" | "openbsd" | "dragonfly" | "ios" | "android" => {
            Some("unix")
        }
        _ => None,
    };
    match known {
        Some(actual) if actual == family => Condition::True,
        Some(_) => Condition::False,
        None => Condition::Unknown,
    }
}

struct Predicate<'a> {
    rest: &'a str,
    target_os: Option<&'a str>,
}

impl<'a> Predicate<'a> {
    fn whitespace(&mut self) {
        loop {
            self.rest = self.rest.trim_start();
            if self.rest.starts_with("//") {
                self.rest = self.rest.split_once('\n').map_or("", |(_, tail)| tail);
            } else if self.rest.starts_with("/*") {
                // Nested block comments and unusual cfg token shapes remain unknown.
                if let Some((_, tail)) = self.rest.split_once("*/") {
                    self.rest = tail;
                } else {
                    return;
                }
            } else {
                return;
            }
        }
    }
    fn take(&mut self, token: &str) -> bool {
        self.whitespace();
        if let Some(tail) = self.rest.strip_prefix(token) {
            self.rest = tail;
            true
        } else {
            false
        }
    }
    fn name(&mut self) -> Option<&'a str> {
        self.whitespace();
        let end = self
            .rest
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .count();
        if end == 0 {
            return None;
        }
        let (name, tail) = self.rest.split_at(end);
        self.rest = tail;
        Some(name)
    }
    fn string(&mut self) -> Option<&'a str> {
        if !self.take("\"") {
            return None;
        }
        let (value, tail) = self.rest.split_once('"')?;
        // Escaped/raw strings are not guessed; ordinary target_os values are sufficient.
        if value.contains(['\\', '\n', '\r']) {
            return None;
        }
        self.rest = tail;
        Some(value)
    }
    fn expression(&mut self, depth: usize) -> Option<Condition> {
        if depth > 32 {
            return None;
        }
        let name = self.name()?;
        if self.take("=") {
            let value = self.string()?;
            return Some(match name {
                "target_os" => self.target_os.map_or(Condition::Unknown, |target| {
                    if target == value {
                        Condition::True
                    } else {
                        Condition::False
                    }
                }),
                "target_family" => self.target_os.map_or(Condition::Unknown, |target| {
                    target_family_matches(target, value)
                }),
                "feature" => Condition::Feature,
                _ => Condition::Unknown,
            });
        }
        if self.take("(") {
            let mut items = Vec::new();
            if !self.take(")") {
                loop {
                    items.push(self.expression(depth + 1)?);
                    if self.take(")") {
                        break;
                    }
                    if !self.take(",") {
                        return None;
                    }
                    if self.take(")") {
                        break;
                    }
                }
            }
            return Some(match name {
                "all" => items.into_iter().fold(Condition::True, Condition::and),
                "any" => items.into_iter().fold(Condition::False, Condition::or),
                "not" if items.len() == 1 => items[0].not(),
                _ => Condition::Unknown,
            });
        }
        Some(match name {
            "true" => Condition::True,
            "false" => Condition::False,
            _ => Condition::Unknown,
        })
    }
    fn skip_quoted_string(&mut self) -> bool {
        if !self.rest.starts_with('"') {
            return false;
        }
        let bytes = self.rest.as_bytes();
        let mut i = 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                self.rest = &self.rest[i + 1..];
                return true;
            }
            i += 1;
        }
        false
    }

    fn skip_raw_string(&mut self, prefix_len: usize) -> bool {
        let after_prefix = &self.rest[prefix_len..];
        let hashes = after_prefix.bytes().take_while(|&b| b == b'#').count();
        let after_hashes = &after_prefix[hashes..];
        let Some(body) = after_hashes.strip_prefix('"') else {
            return false;
        };
        let bytes = body.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'"'
                && i + 1 + hashes <= bytes.len()
                && bytes[i + 1..i + 1 + hashes].iter().all(|&b| b == b'#')
            {
                let consumed = prefix_len + hashes + 1 + i + 1 + hashes;
                self.rest = &self.rest[consumed..];
                return true;
            }
            i += 1;
        }
        false
    }

    fn skip_char_or_lifetime(&mut self) -> bool {
        let rest = &self.rest[1..];
        let bytes = rest.as_bytes();
        if bytes.is_empty() {
            return false;
        }
        if bytes[0] == b'\\' {
            // Escaped character literal (`'\''`, `'\n'`, `'\u{...}'`).
            let mut i = 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'\'' {
                    self.rest = &rest[i + 1..];
                    return true;
                }
                i += 1;
            }
            return false;
        }
        let mut chars = rest.chars();
        if let Some(first) = chars.next() {
            let after_first = &rest[first.len_utf8()..];
            if let Some(tail) = after_first.strip_prefix('\'') {
                self.rest = tail;
                return true;
            }
        }
        // Otherwise a lifetime (`'a`, `'static`, `'_`).
        let ident_len = rest
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .count();
        self.rest = &rest[ident_len..];
        true
    }

    /// Skips balanced groups and literals up to the next top-level `,` or `)` without consuming it.
    fn skip_until_comma_or_close(&mut self) -> bool {
        let mut depth = 0usize;
        while !self.rest.is_empty() {
            self.whitespace();
            if self.rest.is_empty() {
                return false;
            }
            let bytes = self.rest.as_bytes();
            match bytes[0] {
                b'(' | b'[' | b'{' => {
                    depth += 1;
                    self.rest = &self.rest[1..];
                }
                b')' => {
                    if depth == 0 {
                        return true;
                    }
                    depth -= 1;
                    self.rest = &self.rest[1..];
                }
                b']' | b'}' => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                    self.rest = &self.rest[1..];
                }
                b',' if depth == 0 => return true,
                b'"' => {
                    if !self.skip_quoted_string() {
                        return false;
                    }
                }
                b'\'' => {
                    if !self.skip_char_or_lifetime() {
                        return false;
                    }
                }
                b'r' | b'b' | b'c' => {
                    let is_raw = match bytes[0] {
                        b'r' => {
                            let h = bytes[1..].iter().take_while(|&&b| b == b'#').count();
                            bytes.get(1 + h) == Some(&b'"')
                        }
                        b'b' | b'c' if bytes.get(1) == Some(&b'r') => {
                            let h = bytes[2..].iter().take_while(|&&b| b == b'#').count();
                            bytes.get(2 + h) == Some(&b'"')
                        }
                        _ => false,
                    };
                    if is_raw {
                        let prefix_len = if bytes[0] == b'r' { 1 } else { 2 };
                        if !self.skip_raw_string(prefix_len) {
                            return false;
                        }
                    } else if matches!(bytes[0], b'b' | b'c') && bytes.get(1) == Some(&b'"') {
                        self.rest = &self.rest[1..];
                        if !self.skip_quoted_string() {
                            return false;
                        }
                    } else if bytes[0] == b'b' && bytes.get(1) == Some(&b'\'') {
                        self.rest = &self.rest[1..];
                        if !self.skip_char_or_lifetime() {
                            return false;
                        }
                    } else {
                        let len = bytes
                            .iter()
                            .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_')
                            .count()
                            .max(1);
                        self.rest = &self.rest[len..];
                    }
                }
                _ => {
                    let ch = self.rest.chars().next().unwrap();
                    self.rest = &self.rest[ch.len_utf8()..];
                }
            }
        }
        false
    }

    /// Evaluates `cfg_attr(pred, attr1, attr2, ...)`. A `cfg_attr` never excludes an item or
    /// alters module file layout unless one of its inner attributes is `cfg`, `path`, or a nested
    /// `cfg_attr` containing one; decorative/crate attributes (`feature(doc_cfg)`, `no_std`,
    /// `derive(...)`, `allow(...)`, `doc(...)`, etc.) leave the item unconditionally present.
    fn cfg_attr_inner(&mut self, depth: usize) -> Condition {
        if depth > 16 || !self.take("(") {
            return Condition::Unknown;
        }
        if !self.skip_until_comma_or_close() || !self.take(",") {
            return Condition::Unknown;
        }
        loop {
            self.whitespace();
            if self.take(")") {
                return Condition::True;
            }
            self.take("::");
            let Some(mut last_seg) = self.name() else {
                return Condition::Unknown;
            };
            while self.take("::") {
                let Some(seg) = self.name() else {
                    return Condition::Unknown;
                };
                last_seg = seg;
            }
            match last_seg {
                "cfg" | "path" => return Condition::Unknown,
                "cfg_attr" => {
                    let nested = self.cfg_attr_inner(depth + 1);
                    if nested != Condition::True {
                        return nested;
                    }
                }
                _ => {
                    if !self.skip_until_comma_or_close() {
                        return Condition::Unknown;
                    }
                }
            }
            if !self.take(",") {
                return if self.take(")") {
                    Condition::True
                } else {
                    Condition::Unknown
                };
            }
        }
    }
}

fn attribute(text: &str, target_os: Option<&str>) -> Condition {
    let Some(body) = text
        .trim()
        .strip_prefix('#')
        .map(|s| s.trim_start_matches('!').trim_start())
        .and_then(|s| s.strip_prefix('['))
        .and_then(|s| s.strip_suffix(']'))
    else {
        return Condition::Unknown;
    };
    let mut parser = Predicate {
        rest: body,
        target_os,
    };
    match parser.name() {
        Some("cfg_attr") => {
            let result = parser.cfg_attr_inner(0);
            parser.whitespace();
            if parser.rest.is_empty() {
                result
            } else {
                Condition::Unknown
            }
        }
        Some("cfg") => {
            // TestCodeFilter owns test selection; this does not infer a Cargo test target.
            if parser.rest.trim() == "(test)" {
                return Condition::True;
            }
            if !parser.take("(") {
                return Condition::Unknown;
            }
            let Some(result) = parser.expression(0) else {
                return Condition::Unknown;
            };
            parser.take(",");
            if !parser.take(")") {
                return Condition::Unknown;
            }
            parser.whitespace();
            if parser.rest.is_empty() {
                result
            } else {
                Condition::Unknown
            }
        }
        _ => Condition::True,
    }
}

pub(super) fn condition(mut node: Node<'_>, source: &str, target_os: Option<&str>) -> Condition {
    let mut state = Condition::True;
    loop {
        let mut previous = node.prev_named_sibling();
        while let Some(item) = previous {
            if item.kind().contains("comment") {
                previous = item.prev_named_sibling();
                continue;
            }
            if item.kind() != "attribute_item" {
                break;
            }
            state = state.and(
                item.utf8_text(source.as_bytes())
                    .map_or(Condition::Unknown, |text| attribute(text, target_os)),
            );
            previous = item.prev_named_sibling();
        }
        if matches!(node.kind(), "source_file" | "declaration_list" | "block") {
            let mut cursor = node.walk();
            for item in node
                .named_children(&mut cursor)
                .filter(|child| child.kind() == "inner_attribute_item")
            {
                state = state.and(
                    item.utf8_text(source.as_bytes())
                        .map_or(Condition::Unknown, |text| attribute(text, target_os)),
                );
            }
        }
        let Some(parent) = node.parent() else { break };
        node = parent;
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_os_and_boolean_cfg_keep_unknown_facts_unknown() {
        for (input, os, expected) in [
            (
                "#[cfg(target_os = \"macos\")]",
                Some("macos"),
                Condition::True,
            ),
            ("#[cfg(target_os = \"macos\")]", None, Condition::Unknown),
            (
                "#[cfg(not(target_os = \"macos\"))]",
                Some("linux"),
                Condition::True,
            ),
            (
                "#[cfg(all(target_os=\"macos\", not(target_os=\"windows\"),))]",
                Some("macos"),
                Condition::True,
            ),
            (
                "#[cfg(any(target_os=\"macos\", feature=\"ui\"))]",
                Some("macos"),
                Condition::True,
            ),
            (
                "#[cfg(all(target_os=\"windows\", feature=\"ui\"))]",
                Some("macos"),
                Condition::False,
            ),
            ("#[cfg(feature=\"ui\")]", Some("macos"), Condition::Feature),
            ("#[cfg(not(feature=\"ui\"))]", None, Condition::Feature),
            (
                "#[cfg(all(feature=\"ui\", not(feature=\"disabled\")))]",
                None,
                Condition::Feature,
            ),
            (
                "#[cfg(all(feature=\"client\", not(target_family=\"wasm\")))]",
                Some("macos"),
                Condition::Feature,
            ),
            (
                "#[cfg(all(feature=\"client\", not(target_family=\"wasm\")))]",
                None,
                Condition::Unknown,
            ),
            ("#[cfg(custom_flag)]", Some("macos"), Condition::Unknown),
            ("#[cfg(any())]", None, Condition::False),
            ("#[cfg(all())]", None, Condition::True),
            ("#[cfg(not(true, false))]", None, Condition::Unknown),
            (
                "#[cfg_attr(feature=\"ui\", path=\"other.rs\")]",
                Some("macos"),
                Condition::Unknown,
            ),
            (
                "#[cfg(target_os=r\"macos\")]",
                Some("macos"),
                Condition::Unknown,
            ),
        ] {
            assert_eq!(attribute(input, os), expected, "{input}");
        }
    }

    #[test]
    fn cfg_attr_preserves_unconditional_items_unless_path_or_cfg() {
        for (input, expected) in [
            ("#![cfg_attr(docsrs, feature(doc_cfg))]", Condition::True),
            ("#![cfg_attr(not(feature = \"std\"), no_std)]", Condition::True),
            (
                "#[cfg_attr(feature = \"bevy_reflect\", derive(Reflect), reflect(where T: TypePath))]",
                Condition::True,
            ),
            (
                "#[cfg_attr(docsrs, doc = \"mentions cfg(unix) and path = \\\"x\\\"\")]",
                Condition::True,
            ),
            (
                "#[cfg_attr(docsrs, cfg_attr(feature = \"a\", derive(Debug)))]",
                Condition::True,
            ),
            (
                "#[cfg_attr(feature = \"ui\", path = \"other.rs\")]",
                Condition::Unknown,
            ),
            ("#[cfg_attr(feature = \"ui\", cfg(unix))]", Condition::Unknown),
            (
                "#[cfg_attr(docsrs, cfg_attr(feature = \"ui\", path = \"other.rs\"))]",
                Condition::Unknown,
            ),
            ("#[cfg_attr(docsrs, core::cfg(unix))]", Condition::Unknown),
        ] {
            assert_eq!(attribute(input, None), expected, "{input}");
        }
    }
}
