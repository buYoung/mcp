//! Keep ranked snippet selection separate from its presentation order.
use crate::declarations;
use crate::parser::{ExtractedFile, ExtractedSymbol};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Section {
    root: Option<ExtractedSymbol>,
    heading: String,
    text: String,
    shown: BTreeSet<(String, usize, usize)>,
    /// Every declaration row written into this section, in row order.
    members: Vec<BlockSymbol>,
    /// Each member's own row in `text`.
    rows: Vec<(BlockSymbol, std::ops::Range<usize>)>,
    annotations: Vec<(BlockSymbol, std::ops::Range<usize>)>,
    pub anchors: Vec<(String, usize, usize)>,
    pub insertion: usize,
}

/// Identity of one indexed declaration as shown in the output (inclusive end line).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockSymbol {
    pub name: String,
    pub kind: String,
    pub owner: Option<String>,
    pub start_line: usize,
    pub end_line: usize,
}

impl BlockSymbol {
    pub(crate) fn from_symbol(symbol: &ExtractedSymbol) -> Self {
        Self {
            name: symbol.name.clone(),
            kind: symbol.kind.clone(),
            owner: symbol.owner.clone(),
            start_line: symbol.range.start_line,
            end_line: symbol.range.end_line_inclusive(),
        }
    }

    pub(crate) fn contains(&self, other: &BlockSymbol) -> bool {
        self.start_line <= other.start_line
            && other.end_line <= self.end_line
            && (self.start_line, self.end_line) != (other.start_line, other.end_line)
    }
}

/// One unit of the results body exactly as pushed: text plus, for a declaration body, the
/// declaration and the displayed line range. The structured filter works on these blocks
/// instead of re-parsing the rendered Markdown.
#[derive(Clone, Debug)]
pub struct SourceBlock {
    /// Evidence text. Callable fences and notices are held separately until selection.
    pub text: String,
    pub prefix: String,
    pub suffix: String,
    pub source_offset: Option<usize>,
    pub symbol: Option<BlockSymbol>,
    /// First and last displayed source line of a declaration body.
    pub displayed: Option<(usize, usize)>,
    /// The body was cut by the byte budget (its last displayed line may be incomplete).
    pub is_clipped: bool,
    /// The block is an omission note written by the structured filter, not source.
    pub is_note: bool,
}

impl SourceBlock {
    pub(crate) fn rendered_len(&self) -> usize {
        self.prefix.len() + self.text.len() + self.suffix.len()
    }

    fn write(&self, output: &mut String) {
        output.push_str(&self.prefix);
        output.push_str(&self.text);
        output.push_str(&self.suffix);
    }

    /// The body is complete when every line of the declaration is displayed uncut.
    pub(crate) fn is_complete_body(&self) -> bool {
        match (&self.symbol, self.displayed) {
            (Some(symbol), Some((first, last))) => {
                !self.is_clipped && first == symbol.start_line && last == symbol.end_line
            }
            _ => false,
        }
    }

    /// The numbered source lines of the block, without the fence or window notice.
    pub(crate) fn displayed_source(&self) -> String {
        self.text
            .lines()
            .filter(|line| line.contains('\u{2192}'))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub(super) const PARTIAL_FILE_NOTICE: &str = "\n_Partial file output: per-file byte budget reached. Narrow the query or use `read` for the listed ranges._\n";

/// Recovery coordinates for a deferred body; its owning file and block index locate the note.
struct DeferredRead {
    offset: usize,
    limit: usize,
}

impl DeferredRead {
    fn note(&self, path: &str) -> String {
        format!(
            "_Body deferred by delivery budget, not a relevance judgment; read {path} offset {} limit {} to restore._\n",
            self.offset, self.limit
        )
    }
}

pub(crate) struct FileOutput {
    pub path: String,
    header: String,
    metadata: String,
    sections: Vec<Section>,
    current: Option<usize>,
    current_depth: usize,
    current_symbol: Option<BlockSymbol>,
    // Source blocks are the render plan; the large results string is assembled only
    // after selection in write_primary. Budgeting needs only its byte count.
    results_bytes: usize,
    blocks: Vec<SourceBlock>,
    deferred_reads: BTreeMap<usize, DeferredRead>,
    indexed: Option<ExtractedFile>,
    has_impl_scopes: bool,
    base_bytes: usize,
    cap: usize,
    pub budget_hit: bool,
    pub source_span: Option<std::ops::Range<usize>>,
    first_result_source_offset: Option<usize>,
    pub first_source_byte: Option<usize>,
    /// Declarations the renderer was asked to show, in request order (not their parents).
    listed: Vec<BlockSymbol>,
    /// Match line with a pathless read range, for the compact layout.
    compact_hint: String,
    /// The suggested read window as inclusive lines; preview rows inside it win ties.
    compact_window: Option<(usize, usize)>,
}

impl FileOutput {
    pub fn new(
        path: &str,
        number: usize,
        indexed: Option<&ExtractedFile>,
        base_bytes: usize,
        cap: usize,
    ) -> Self {
        Self {
            path: path.into(),
            header: format!("\n## {number}. {path}\n\n"),
            metadata: String::new(),
            sections: Vec::new(),
            current: None,
            current_depth: 0,
            current_symbol: None,
            results_bytes: 0,
            blocks: Vec::new(),
            deferred_reads: BTreeMap::new(),
            indexed: indexed.cloned(),
            has_impl_scopes: false,
            base_bytes,
            cap,
            budget_hit: false,
            source_span: None,
            first_result_source_offset: None,
            first_source_byte: None,
            listed: Vec::new(),
            compact_hint: String::new(),
            compact_window: None,
        }
    }
    pub fn len(&self) -> usize {
        self.base_bytes
            + self.header.len()
            + self.metadata.len()
            + self.results_bytes
            + "\n### results\n".len()
            + self
                .sections
                .iter()
                .map(|section| section.heading.len() + section.text.len())
                .sum::<usize>()
    }
    pub fn can_fit(&self, extra: usize) -> bool {
        self.len()
            .saturating_add(extra)
            .saturating_add(super::search_cap_footer(self.cap).len())
            <= self.cap
    }
    pub fn remaining_bytes(&self) -> usize {
        self.cap
            .saturating_sub(self.len() + super::search_cap_footer(self.cap).len())
    }
    fn fits(&mut self, extra: usize) -> bool {
        let fits = self.can_fit(extra);
        self.budget_hit |= !fits;
        fits
    }
    pub fn push_str(&mut self, text: &str) {
        if !self.fits(text.len()) {
            return;
        }
        if let Some(index) = self.current {
            self.sections[index].text.push_str(text);
        } else {
            self.metadata.push_str(text);
        }
    }
    pub fn push_source(&mut self, text: &str, source_offset: Option<usize>) -> bool {
        self.push_block(SourceBlock {
            text: text.into(),
            prefix: String::new(),
            suffix: String::new(),
            source_offset,
            symbol: None,
            displayed: None,
            is_clipped: false,
            is_note: false,
        })
    }
    /// Plan a callable excerpt without assembling its final Markdown body.
    pub(crate) fn plan_source_for_symbol(
        &mut self,
        source: &str,
        notice: &str,
        symbol: &ExtractedSymbol,
        displayed: (usize, usize),
        is_clipped: bool,
    ) -> bool {
        let prefix = format!("{notice}```\n");
        let source_offset = Some(prefix.len());
        self.push_block(SourceBlock {
            text: source.into(),
            prefix,
            suffix: "\n```\n".into(),
            source_offset,
            symbol: Some(BlockSymbol::from_symbol(symbol)),
            displayed: Some(displayed),
            is_clipped,
            is_note: false,
        })
    }

    fn push_block(&mut self, block: SourceBlock) -> bool {
        if !self.fits(block.rendered_len()) {
            return false;
        }
        if self.first_result_source_offset.is_none() {
            self.first_result_source_offset = block
                .source_offset
                .filter(|offset| *offset < block.rendered_len())
                .map(|offset| self.results_bytes + offset);
        }
        self.results_bytes += block.rendered_len();
        self.blocks.push(block);
        true
    }
    pub(crate) fn blocks(&self) -> &[SourceBlock] {
        &self.blocks
    }
    pub(crate) fn indexed(&self) -> Option<&ExtractedFile> {
        self.indexed.as_ref()
    }
    /// Called only after evidence capture/selection. Source and declaration identities stay
    /// unchanged; rebuild ranges so later consumers cannot observe stale byte offsets.
    pub(super) fn compact_display(&mut self, display: &mut super::display::DisplayContext) {
        for section in &mut self.sections {
            let mut text = String::with_capacity(section.text.len());
            let mut previous_end = 0;
            for (_, range) in &mut section.annotations {
                text.push_str(&section.text[previous_end..range.start]);
                let start = text.len();
                let annotation = display.compact(&section.text[range.clone()]);
                text.push_str(&annotation);
                previous_end = range.end;
                *range = start..text.len();
            }
            text.push_str(&section.text[previous_end..]);
            section.text = text;
        }
        // A literal whose entire source line is already visible adds no source evidence.
        // This recognizes only our own literal-row format, never code inside a body.
        let visible_ranges = self
            .blocks
            .iter()
            .filter(|block| block.is_complete_body())
            .filter_map(|block| block.displayed)
            .collect::<Vec<_>>();
        self.retain_blocks(|_, block| {
            if block.symbol.is_some() || !block.text.starts_with("- Literal: ") {
                return None;
            }
            let (_, suffix) = block.text.rsplit_once(" [L")?;
            let line = suffix.strip_suffix("]\n")?.parse::<usize>().ok()?;
            visible_ranges
                .iter()
                .any(|(first, last)| *first <= line && line <= *last)
                .then(String::new)
        });
    }
    /// Every declaration row shown in the file's sections, in output order.
    pub(crate) fn shown_symbols(&self) -> Vec<BlockSymbol> {
        self.sections
            .iter()
            .flat_map(|section| section.members.iter().cloned())
            .collect()
    }
    /// Select blocks for which `replace` returns a note, then recompute the byte budget and
    /// the first-source offset from what remains. Anchors inside a replaced declaration are
    /// dropped so relation rendering does not claim evidence that is no longer displayed.
    /// Returns how many blocks were replaced.
    pub(crate) fn retain_blocks(
        &mut self,
        mut replace: impl FnMut(usize, &SourceBlock) -> Option<String>,
    ) -> usize {
        let mut removed_symbols: Vec<BlockSymbol> = Vec::new();
        let mut replaced = 0;
        for (index, block) in self.blocks.iter_mut().enumerate() {
            let Some(note) = replace(index, block) else {
                continue;
            };
            replaced += 1;
            if let Some(symbol) = block.symbol.take() {
                removed_symbols.push(symbol);
            }
            block.text = note;
            block.prefix.clear();
            block.suffix.clear();
            block.source_offset = None;
            block.displayed = None;
            block.is_clipped = false;
            block.is_note = true;
        }
        if replaced == 0 {
            return 0;
        }
        for section in &mut self.sections {
            section.anchors.retain(|(_, start, end)| {
                !removed_symbols
                    .iter()
                    .any(|symbol| symbol.start_line <= *start && *end <= symbol.end_line)
            });
        }
        self.results_bytes = 0;
        self.first_result_source_offset = None;
        for block in &self.blocks {
            if self.first_result_source_offset.is_none() {
                self.first_result_source_offset = block
                    .source_offset
                    .filter(|offset| *offset < block.rendered_len())
                    .map(|offset| self.results_bytes + offset);
            }
            self.results_bytes += block.rendered_len();
        }
        replaced
    }
    /// Jev omitted these declarations: their outline rows and relation notes go with their
    /// bodies, except a row that still holds a retained member. A declaration section left
    /// without members goes whole.
    pub(crate) fn drop_omitted_members(&mut self, omitted: &[BlockSymbol]) {
        if omitted.is_empty() {
            return;
        }
        let is_omitted = |symbol: &BlockSymbol| {
            omitted.iter().any(|other| {
                (other.name.as_str(), other.start_line, other.end_line)
                    == (symbol.name.as_str(), symbol.start_line, symbol.end_line)
            })
        };
        let mut emptied = Vec::new();
        for (section_index, section) in self.sections.iter_mut().enumerate() {
            let gone: Vec<BlockSymbol> = section
                .rows
                .iter()
                .filter(|(symbol, _)| {
                    is_omitted(symbol)
                        && !section
                            .rows
                            .iter()
                            .any(|(other, _)| !is_omitted(other) && symbol.contains(other))
                })
                .map(|(symbol, _)| symbol.clone())
                .collect();
            if gone.is_empty() {
                continue;
            }
            let mut cuts: Vec<std::ops::Range<usize>> = section
                .rows
                .iter()
                .chain(&section.annotations)
                .filter(|(symbol, _)| gone.contains(symbol))
                .map(|(_, range)| range.clone())
                .collect();
            cuts.sort_by_key(|range| range.start);
            let shift = |offset: usize| {
                offset
                    - cuts
                        .iter()
                        .filter(|cut| cut.end <= offset)
                        .map(|cut| cut.len())
                        .sum::<usize>()
            };
            let mut text = String::with_capacity(section.text.len());
            let mut previous_end = 0;
            for cut in &cuts {
                text.push_str(&section.text[previous_end..cut.start]);
                previous_end = cut.end;
            }
            text.push_str(&section.text[previous_end..]);
            for ranges in [&mut section.rows, &mut section.annotations] {
                ranges.retain(|(symbol, _)| !gone.contains(symbol));
                for (_, range) in ranges.iter_mut() {
                    *range = shift(range.start)..shift(range.end);
                }
            }
            section.members.retain(|member| !gone.contains(member));
            section.text = text;
            if section.members.is_empty() {
                emptied.push(section_index);
            }
        }
        for index in emptied.into_iter().rev() {
            self.sections.remove(index);
        }
    }
    /// When Jev omitted every displayed body, the file's match metadata and declaration
    /// outline go too; its heading and omission notes keep the locations.
    pub(crate) fn drop_outline_if_all_omitted(&mut self) {
        if self.blocks.is_empty() || !self.blocks.iter().all(|block| block.is_note) {
            return;
        }
        self.metadata.clear();
        self.sections.clear();
    }
    #[cfg(test)]
    pub(crate) fn anchors(&self) -> Vec<(String, usize, usize)> {
        self.sections
            .iter()
            .flat_map(|section| section.anchors.iter().cloned())
            .collect()
    }
    /// Bytes of source blocks (omission notes excluded) that `write_primary` delivered
    /// before the absolute text offset `limit`, for source observations.
    pub fn delivered_source_bytes(&self, limit: usize) -> usize {
        let Some(span) = &self.source_span else {
            return 0;
        };
        let mut offset = span.start;
        let mut delivered = 0;
        for block in &self.blocks {
            let start = offset;
            let end = offset + block.rendered_len();
            offset = end;
            if block.is_note {
                continue;
            }
            delivered += end.min(limit).saturating_sub(start.min(limit));
        }
        delivered
    }
    /// Freeze only the source pieces admitted by the original primary cutoff.
    pub(super) fn selected_source_ranges(&self, limit: usize) -> Vec<std::ops::Range<usize>> {
        if self.first_source_byte.is_none_or(|first| first >= limit) {
            return Vec::new();
        }
        let Some(span) = &self.source_span else {
            return Vec::new();
        };
        let mut offset = span.start;
        let mut ranges = Vec::new();
        for block in &self.blocks {
            let start = offset;
            offset += block.rendered_len();
            let end = offset.min(limit);
            if !block.is_note && start < end {
                ranges.push(start..end);
            }
        }
        debug_assert_eq!(
            ranges.iter().map(|range| range.len()).sum::<usize>(),
            self.delivered_source_bytes(limit)
        );
        ranges
    }

    pub(super) fn selected_deferred_notes(
        &self,
        limit: usize,
        file: usize,
    ) -> Vec<super::display::DeferredNote> {
        let Some(span) = &self.source_span else {
            return Vec::new();
        };
        let mut offset = span.start;
        let mut notes = Vec::new();
        for (index, block) in self.blocks.iter().enumerate() {
            let start = offset;
            offset += block.rendered_len();
            if offset > limit {
                break;
            }
            if let Some(read) = self.deferred_reads.get(&index) {
                if block.is_note && block.text == read.note(&self.path) {
                    notes.push(super::display::DeferredNote {
                        range: start..offset,
                        file,
                        read: format!("{} offset {} limit {}", self.path, read.offset, read.limit),
                    });
                }
            }
        }
        notes
    }

    pub(super) fn selected_callee_headers(
        &self,
        limit: usize,
        file: usize,
    ) -> Vec<super::display::CalleeHeader> {
        let mut headers = Vec::new();
        for section in &self.sections {
            let start = section.insertion - section.text.len();
            for (_, range) in &section.annotations {
                if start + range.end <= limit {
                    headers.extend(super::display::callee_headers(
                        &section.text[range.clone()],
                        start + range.start,
                        file,
                    ));
                }
            }
        }
        headers
    }

    /// The bytes `write_primary` will append for this file.
    pub fn written_len(&self, is_partial_file: bool) -> usize {
        self.len()
            + if is_partial_file {
                PARTIAL_FILE_NOTICE.len()
            } else {
                0
            }
    }
    pub(super) fn primary_bytes(&self, is_partial_file: bool) -> usize {
        self.written_len(is_partial_file)
            .saturating_sub(self.base_bytes)
    }

    /// Defer whole low-ranked bodies only after judgment. These notes are delivery limits,
    /// never unrelatedness decisions, and retain exact original-source recovery ranges.
    pub(super) fn defer_bodies(
        &mut self,
        primary_bytes: &mut usize,
        budget_bytes: usize,
        is_protected: impl Fn(usize) -> bool,
    ) -> usize {
        let path = self.path.clone();
        let protected_ranges = self
            .blocks
            .iter()
            .enumerate()
            .filter(|(index, _)| is_protected(*index))
            .filter_map(|(_, block)| block.displayed)
            .collect::<Vec<_>>();
        let mut deferred_reads = BTreeMap::new();
        let replaced = self.retain_blocks(|index, block| {
            if *primary_bytes <= budget_bytes || block.is_note || is_protected(index) {
                return None;
            }
            block.symbol.as_ref()?;
            let (first, last) = block.displayed?;
            if protected_ranges
                .iter()
                .any(|(start, end)| first <= *start && *end <= last)
            {
                return None;
            }
            let deferred_read = DeferredRead {
                offset: first,
                limit: last - first + 1,
            };
            let note = deferred_read.note(&path);
            if note.len().saturating_add(512) > block.rendered_len() {
                return None;
            }
            *primary_bytes -= block.rendered_len() - note.len();
            deferred_reads.insert(index, deferred_read);
            Some(note)
        });
        self.deferred_reads.extend(deferred_reads);
        replaced
    }
    pub fn push_annotation(&mut self, text: &str) -> bool {
        let Some(index) = self.current else {
            return false;
        };
        let prefix = "  ".repeat(self.current_depth);
        let text = text
            .split_inclusive('\n')
            .map(|line| {
                if line.trim().is_empty() {
                    line.into()
                } else {
                    format!("{prefix}{line}")
                }
            })
            .collect::<String>();
        if !self.can_fit(text.len()) {
            return false;
        }
        let section = &mut self.sections[index];
        let start = section.text.len();
        section.text.push_str(&text);
        if let Some(symbol) = &self.current_symbol {
            section
                .annotations
                .push((symbol.clone(), start..section.text.len()));
        }
        true
    }
    pub fn start_symbol(&mut self, symbol: &ExtractedSymbol, source: Option<&str>) -> bool {
        let owned_source = (source.is_none()
            && !self.has_impl_scopes
            && symbol.owner.is_some()
            && self.path.ends_with(".rs"))
        .then(|| std::fs::read_to_string(&self.path).ok())
        .flatten();
        let source = source.or(owned_source.as_deref());
        if !self.has_impl_scopes && self.path.ends_with(".rs") && source.is_some() {
            self.has_impl_scopes = true;
            if let (Some(file), Some(source)) = (&mut self.indexed, source) {
                let is_current = file
                    .navigation
                    .as_ref()
                    .and_then(|nav| nav.implementations.as_ref())
                    .is_some_and(|facts| {
                        facts.source_digest == crate::implementations::digest(source.as_bytes())
                    });
                if is_current {
                    let mut parser = tree_sitter::Parser::new();
                    if parser
                        .set_language(&tree_sitter_rust::LANGUAGE.into())
                        .is_ok()
                    {
                        if let Ok(tree) =
                            crate::parser::parse_source(&mut parser, source.as_bytes())
                        {
                            declarations::add_impl_containers(file, &tree, source);
                        }
                    }
                }
            }
        }
        let mut chain = self
            .indexed
            .as_ref()
            .map(|file| {
                file.symbols
                    .iter()
                    .filter(|parent| {
                        (declarations::container(parent) || declarations::callable(parent))
                            && declarations::contains(parent, symbol)
                    })
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        chain.sort_by_key(|parent| {
            (
                parent.range.start_line,
                parent.range.start_col,
                std::cmp::Reverse(parent.range.end_line),
                std::cmp::Reverse(parent.range.end_col),
            )
        });
        if chain.is_empty() {
            if let (Some(file), Some(owner)) = (&self.indexed, &symbol.owner) {
                let parents = file
                    .symbols
                    .iter()
                    .filter(|parent| declarations::container(parent) && parent.name == *owner)
                    .collect::<Vec<_>>();
                if parents.len() == 1 {
                    chain.push(parents[0].clone());
                }
            }
        }
        chain.push(symbol.clone());
        let root = chain[0].clone();
        let existing = self.sections.iter().position(|section| {
            section.root.as_ref().is_some_and(|candidate| {
                candidate.name == root.name
                    && candidate.kind == root.kind
                    && candidate.range == root.range
            })
        });
        let heading = format!(
            "\n### {} {}\n\n",
            declarations::kind_label(&root),
            root.name
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(400)
                .collect::<String>()
        );
        let rows = chain
            .iter()
            .enumerate()
            .filter(|(_, member)| {
                existing.is_none_or(|i| {
                    !self.sections[i].shown.contains(&(
                        member.name.clone(),
                        member.range.start_line,
                        member.range.start_col,
                    ))
                })
            })
            .map(|(depth, member)| {
                (
                    member,
                    format!(
                        "{}- Symbol: {} ({}) [L{}-{}]\n",
                        "  ".repeat(depth),
                        member.name,
                        member.kind,
                        member.range.start_line,
                        member.range.end_line_inclusive()
                    ),
                )
            })
            .collect::<Vec<_>>();
        let extra = rows.iter().map(|(_, row)| row.len()).sum::<usize>()
            + if existing.is_none() { heading.len() } else { 0 };
        if !self.fits(extra) {
            return false;
        }
        // The renderer walks source order. A repeated owner can be revisited by
        // detached Go methods; append to its existing section without moving it.
        let index = existing.unwrap_or_else(|| {
            self.sections.push(Section {
                root: Some(root),
                heading,
                text: String::new(),
                shown: BTreeSet::new(),
                members: Vec::new(),
                rows: Vec::new(),
                annotations: Vec::new(),
                anchors: Vec::new(),
                insertion: 0,
            });
            self.sections.len() - 1
        });
        for (member, row) in rows {
            let start = self.sections[index].text.len();
            self.sections[index].text.push_str(&row);
            let end = self.sections[index].text.len();
            self.sections[index]
                .rows
                .push((BlockSymbol::from_symbol(member), start..end));
            self.sections[index].shown.insert((
                member.name.clone(),
                member.range.start_line,
                member.range.start_col,
            ));
            self.sections[index]
                .members
                .push(BlockSymbol::from_symbol(member));
        }
        self.current = Some(index);
        self.current_depth = chain.len() - 1;
        let shown = BlockSymbol::from_symbol(symbol);
        if !self.listed.contains(&shown) {
            self.listed.push(shown.clone());
        }
        self.current_symbol = Some(shown);
        true
    }
    pub(super) fn set_compact_hint(&mut self, hint: String, window: Option<(usize, usize)>) {
        self.compact_hint = hint;
        self.compact_window = window;
    }
    /// Offsets after each declaration section written by `write_primary`, where relation
    /// text is inserted.
    pub(super) fn section_insertions(&self) -> Vec<usize> {
        self.sections
            .iter()
            .map(|section| section.insertion)
            .collect()
    }
    /// One compact entry: heading, match line with its read range, the first listed
    /// declarations with their ranges, and a few matching source lines as previews. The rows
    /// are `line: text` previews, not `line→` source, so delivery history never treats them
    /// as delivered source and a later read returns the complete window.
    pub(super) fn compact_entry(
        &self,
        query: &crate::parser::QueryTokens,
        is_partial_file: bool,
    ) -> super::compact::CompactEntry {
        let mut text = format!("{}\n{}", self.header.trim_end(), self.compact_hint);
        if !self.listed.is_empty() {
            let shown = self
                .listed
                .iter()
                .take(super::compact::SYMBOL_LIMIT)
                .map(|symbol| {
                    let name = symbol.name.split_whitespace().collect::<Vec<_>>().join(" ");
                    let name = super::compact::truncate(&name, super::compact::ROW_MAX_CHARS);
                    if symbol.start_line == symbol.end_line {
                        format!("{name} ({}) L{}", symbol.kind, symbol.start_line)
                    } else {
                        format!(
                            "{name} ({}) L{}-{}",
                            symbol.kind, symbol.start_line, symbol.end_line
                        )
                    }
                })
                .collect::<Vec<_>>();
            text.push_str("- ");
            text.push_str(&shown.join("; "));
            let more = self
                .listed
                .len()
                .saturating_sub(super::compact::SYMBOL_LIMIT);
            if more > 0 {
                text.push_str(&format!("; +{more} more"));
            }
            text.push('\n');
        }
        // Candidate lines from the planned bodies and matched literals, in file order, each
        // scored by the number of distinct query tokens it contains.
        let distinct_query_tokens = |line: &str| {
            let evidence = crate::parser::QueryTokens::parse(line);
            query
                .tokens()
                .iter()
                .filter(|token| evidence.contains_token(token))
                .count()
        };
        let mut candidates: Vec<(usize, String)> = Vec::new();
        let mut first_row = None;
        for block in self.blocks.iter().filter(|block| !block.is_note) {
            if block.symbol.is_some() {
                for line in block.displayed_source().lines() {
                    let Some((number, body)) = line.split_once('\u{2192}') else {
                        continue;
                    };
                    let Ok(number) = number.trim().parse::<usize>() else {
                        continue;
                    };
                    let body = body.strip_prefix('\t').unwrap_or(body).trim();
                    first_row.get_or_insert_with(|| (number, body.to_string()));
                    if !body.is_empty() {
                        candidates.push((number, body.to_string()));
                    }
                }
            } else if let Some(literal) = block.text.strip_prefix("- Literal: ") {
                if let Some((value, line)) = literal.trim_end().rsplit_once(" [L") {
                    if let Ok(number) = line.trim_end_matches(']').parse::<usize>() {
                        candidates.push((number, format!("Literal {value}")));
                    }
                }
            }
        }
        // Highest score first; ties prefer the suggested read window, then file order.
        let in_window = |number: usize| {
            self.compact_window
                .is_some_and(|(start, end)| start <= number && number <= end)
        };
        let mut scored = candidates
            .into_iter()
            .enumerate()
            .map(|(order, (number, body))| {
                let score = distinct_query_tokens(&body);
                (score, !in_window(number), order, number, body)
            })
            .filter(|(score, ..)| *score > 0)
            .collect::<Vec<_>>();
        scored.sort_by(|a, b| (b.0, a.1, a.2).cmp(&(a.0, b.1, b.2)));
        let mut rows: Vec<(usize, String)> = Vec::new();
        for (_, _, _, number, body) in scored {
            if rows.len() >= super::compact::EVIDENCE_ROWS {
                break;
            }
            if !rows.iter().any(|(shown, _)| *shown == number) {
                rows.push((number, body));
            }
        }
        if rows.is_empty() {
            rows.extend(first_row);
        }
        rows.sort_by_key(|(number, _)| *number);
        let mut shown_lines = Vec::new();
        let mut evidence_bytes = 0;
        for (number, body) in rows {
            let row = format!(
                "{number}: {}\n",
                super::compact::truncate(&body, super::compact::ROW_MAX_CHARS)
            );
            evidence_bytes += row.len();
            text.push_str(&row);
            shown_lines.push(number);
        }
        if is_partial_file {
            text.push_str(PARTIAL_FILE_NOTICE);
        }
        super::compact::CompactEntry {
            text,
            path: self.path.clone(),
            listed: self.listed.clone(),
            shown_lines,
            evidence_bytes,
        }
    }
    pub fn anchor(&mut self, start: usize, end: usize) {
        if let Some(index) = self.current {
            self.sections[index]
                .anchors
                .push((self.path.clone(), start, end));
        }
    }
    pub fn literal_anchor(&mut self, line: usize) {
        let owner = self.indexed.as_ref().and_then(|file| {
            file.symbols
                .iter()
                .filter(|symbol| {
                    symbol.range.start_line <= line && line <= symbol.range.end_line_inclusive()
                })
                .min_by_key(|symbol| symbol.range.end_line - symbol.range.start_line)
                .cloned()
        });
        if let Some(owner) = owner {
            if self.start_symbol(&owner, None) {
                self.anchor(line, line);
            }
        } else {
            let existing = self
                .sections
                .iter()
                .position(|section| section.root.is_none());
            let heading = "\n### file scope\n\n";
            if existing.is_none() && !self.fits(heading.len()) {
                return;
            }
            let index = existing.unwrap_or_else(|| {
                self.sections.push(Section {
                    root: None,
                    heading: heading.into(),
                    text: String::new(),
                    shown: BTreeSet::new(),
                    members: Vec::new(),
                    rows: Vec::new(),
                    annotations: Vec::new(),
                    anchors: Vec::new(),
                    insertion: 0,
                });
                self.sections.len() - 1
            });
            self.current = Some(index);
            self.anchor(line, line);
        }
    }
    pub fn write_primary(&mut self, text: &mut String, is_partial_file: bool) {
        text.push_str(&self.header);
        text.push_str(&self.metadata);
        for section in &mut self.sections {
            text.push_str(&section.heading);
            text.push_str(&section.text);
            section.insertion = text.len();
        }
        text.push_str("\n### results\n");
        let start = text.len();
        for block in &self.blocks {
            block.write(text);
        }
        self.source_span = (self.results_bytes > 0).then_some(start..text.len());
        self.first_source_byte = self.first_result_source_offset.map(|offset| start + offset);
        if is_partial_file {
            // fits()/remaining_bytes() reserved the longer global cap footer, so
            // this local notice stays inside the file budget without hiding source.
            text.push_str(PARTIAL_FILE_NOTICE);
        }
    }
}

pub(super) struct RelationOptions {
    pub should_include_calls: bool,
    pub should_include_events: bool,
    pub should_filter_test_code: bool,
    pub byte_cap: usize,
}

/// Freeze relation text and descending insertion offsets using the unfolded primary length.
/// Display labels commit only for accepted sections, in the original traversal order.
pub(super) fn plan_relation_insertions(
    primary_bytes: usize,
    files: &[FileOutput],
    snapshot: &crate::index::PublishedIndexSnapshot,
    scope: Option<&str>,
    options: RelationOptions,
    display: &mut super::display::DisplayContext,
) -> Vec<(usize, String)> {
    let RelationOptions {
        should_include_calls,
        should_include_events,
        should_filter_test_code,
        byte_cap: cap,
    } = options;
    let mut remaining = cap
        .saturating_sub(primary_bytes)
        .min(cap / 2)
        .min(crate::tools::live_symbols::PAYLOAD_BYTE_CAP);
    let root = crate::workspace::root_dir().unwrap_or_default();
    let test_filter = should_filter_test_code
        .then(|| crate::callers::test_code::TestCodeFilter::from_config(&root));
    let mut insertions = Vec::new();
    let mut shown_routes = crate::events::ShownRoutes::default();
    for (file_number, file) in files.iter().enumerate() {
        let anchors = file
            .sections
            .iter()
            .flat_map(|section| section.anchors.iter().cloned())
            .collect::<Vec<_>>();
        let file_cap = remaining / (files.len() - file_number);
        if file_cap < 256 || anchors.is_empty() {
            continue;
        }
        let eligible = file
            .sections
            .iter()
            .filter(|section| !section.anchors.is_empty())
            .count();
        let mut available = file_cap;
        for (position, section) in file
            .sections
            .iter()
            .filter(|section| !section.anchors.is_empty())
            .enumerate()
        {
            let section_cap = available / (eligible - position);
            if section_cap < 256 {
                continue;
            }
            let result_paths = std::collections::HashSet::from([file.path.as_str()]);
            let mut relations = super::render::render_static_collection_edges(
                &section.anchors,
                snapshot,
                snapshot.records_for_result_paths(&result_paths),
                scope,
                test_filter.as_ref(),
                section_cap,
            );
            let other_cap = section_cap.saturating_sub(relations.len() + 32);
            let events = if should_include_events {
                snapshot.events().for_paths_with_context(
                    &section.anchors,
                    scope,
                    other_cap,
                    &root,
                    Some(&file.path),
                    Some(&mut shown_routes),
                )
            } else {
                String::new()
            };
            let implementations = snapshot.implementations().for_paths_with_context(
                &section.anchors,
                scope,
                other_cap.saturating_sub(events.len()),
                &root,
                should_include_calls,
                Some(&file.path),
            );
            for part in [events, implementations] {
                if !part.is_empty() {
                    relations.push('\n');
                    relations.push_str(&part);
                }
            }
            let mut nested = String::new();
            for line in relations.split_inclusive('\n') {
                if line.starts_with("## ") || line.starts_with("### ") {
                    nested.push_str("##");
                }
                nested.push_str(line);
            }
            let mut next_display = display.clone();
            let nested = next_display.compact(&nested);
            if nested.len() <= section_cap {
                *display = next_display;
                available -= nested.len();
                remaining -= nested.len();
                insertions.push((section.insertion, nested));
            }
        }
    }
    insertions.sort_by_key(|(offset, _)| std::cmp::Reverse(*offset));
    insertions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{CodeRange, StaticCollectionEdge, StaticCollectionEdgeKind};

    #[test]
    fn test_deferred_read_ranges_survive_note_folding() {
        let mut file = FileOutput::new("경로/worker.rs", 1, None, 0, 16 * 1024);
        let mut primary = "# codemap-search\n".to_string();
        for first in [1, 11, 21] {
            assert!(file.push_block(SourceBlock {
                text: "source bytes\n".repeat(80),
                prefix: String::new(),
                suffix: String::new(),
                source_offset: Some(0),
                symbol: Some(BlockSymbol {
                    name: format!("f{first}"),
                    kind: "fn".into(),
                    owner: None,
                    start_line: first,
                    end_line: first + 8
                }),
                displayed: Some((first, first + 8)),
                is_clipped: false,
                is_note: false,
            }));
        }
        let mut budget = file.primary_bytes(false);
        assert_eq!(file.defer_bodies(&mut budget, 0, |_| false), 3);
        file.write_primary(&mut primary, false);
        let notes = file.selected_deferred_notes(primary.len(), 0);
        assert_eq!(
            notes
                .iter()
                .map(|note| note.read.as_str())
                .collect::<Vec<_>>(),
            [
                "경로/worker.rs offset 1 limit 9",
                "경로/worker.rs offset 11 limit 9",
                "경로/worker.rs offset 21 limit 9",
            ]
        );
        assert!(file.selected_source_ranges(primary.len()).is_empty());
        let definition_offset = Some("# codemap-search\n".len());
        let edits = super::super::display::plan_note_folding(
            &primary,
            &notes,
            &[],
            &[0],
            definition_offset,
        );
        let mut folded = primary.clone();
        for edit in edits.into_iter().rev() {
            folded.replace_range(edit.range, &edit.text);
        }
        assert!(folded.len() < primary.len());
        assert_eq!(folded.matches("[D1] Body deferred").count(), 1);
        for note in &notes {
            assert!(folded.contains(&format!("_Body deferred [D1]; read {}._", note.read)));
        }
        // A clipped note is never folded, nor can a missing title leave undefined labels.
        assert_eq!(
            file.selected_deferred_notes(notes[2].range.end - 1, 0)
                .len(),
            2
        );
        assert!(super::super::display::plan_note_folding(
            &primary,
            &notes[..1],
            &[],
            &[0],
            definition_offset
        )
        .is_empty());
        assert!(
            super::super::display::plan_note_folding(
                &primary,
                &notes[..2],
                &[],
                &[0],
                definition_offset
            )
            .is_empty(),
            "two references do not repay this definition's bytes"
        );
        assert!(super::super::display::plan_note_folding(
            &primary.replacen("# codemap-search", "# missing title", 1),
            &notes,
            &[],
            &[0],
            definition_offset
        )
        .is_empty());
    }

    #[test]
    fn test_relation_plan_keeps_existing_budget_order() {
        let range = |start, end| CodeRange {
            start_line: start,
            start_col: 1,
            end_line: end,
            end_col: 2,
        };
        let mut indexed_files = Vec::new();
        let mut files = Vec::new();
        let mut primary = String::new();
        let mut expected_insertions = Vec::new();
        for (file_number, path) in ["a.rs", "b.rs"].into_iter().enumerate() {
            let indexed = ExtractedFile {
                file_path: path.into(),
                total_lines: 30,
                symbols: Vec::new(),
                literals: Vec::new(),
                docstrings: Vec::new(),
                member_names: Vec::new(),
                navigation: None,
            };
            let edges = [
                (StaticCollectionEdgeKind::Producer, "put", 2),
                (StaticCollectionEdgeKind::Consumer, "get", 20),
            ]
            .into_iter()
            .map(|(kind, symbol, line)| StaticCollectionEdge {
                kind,
                collection_owner_type: "T".into(),
                collection_field: "items".into(),
                owner_expression: "self".into(),
                source_owner: Some("T".into()),
                source_owner_range: Some(range(1, 30)),
                source_symbol: Some(symbol.into()),
                value: None,
                range: range(line, line),
            })
            .collect();
            indexed_files.push((indexed, edges));
            let mut file = FileOutput::new(path, file_number + 1, None, 0, 16 * 1024);
            // Two sections in the first file split its share; the last file receives
            // all bytes that earlier sections could not use, not a fixed initial share.
            for line in if file_number == 0 {
                vec![2, 20]
            } else {
                vec![2]
            } {
                file.sections.push(Section {
                    root: None,
                    heading: format!("\n### line {line}\n\n"),
                    text: String::new(),
                    shown: BTreeSet::new(),
                    members: Vec::new(),
                    rows: Vec::new(),
                    annotations: Vec::new(),
                    anchors: vec![(path.into(), line, line)],
                    insertion: 0,
                });
            }
            file.write_primary(&mut primary, false);
            // Literal pre-refactor rendering, including heading nesting and newlines.
            let relations = format!(
                "\n\n#### Related write/read paths (static hint)\n\n_Inferred from direct, typed collection identity; confirm in source._\n- `T.items`: `T.put` at `{path}:2` → `T.get` at `{path}:20`\n"
            );
            assert!(relations.len() < 256);
            for section in &file.sections {
                expected_insertions.push((section.insertion, relations.clone()));
            }
            files.push(file);
        }
        let snapshot = crate::index::PublishedIndexSnapshot::from_files_and_edges(indexed_files);
        assert!(primary.len() < 2048);
        primary.push_str(&" ".repeat(2048 - primary.len()));
        // Up to 2048 spare bytes, neither cap/2 nor the payload cap reduces the reserve.
        // The old loop skips shares below 256 before rendering any relation text.
        for (remaining, selected) in [
            (0, vec![]),
            (255, vec![]),
            (256, vec![2]),
            (511, vec![2]),
            (512, vec![2, 1]),
            (1023, vec![2, 1]),
            (1024, vec![2, 1, 0]),
            (2048, vec![2, 1, 0]),
        ] {
            let mut display = super::super::display::DisplayContext::default();
            let note = "[Partial source analysis: fixture]\n";
            assert_eq!(display.compact(note), format!("[N1] {note}"));
            let insertions = plan_relation_insertions(
                primary.len(),
                &files,
                &snapshot,
                None,
                RelationOptions {
                    should_include_calls: false,
                    should_include_events: false,
                    should_filter_test_code: false,
                    byte_cap: primary.len() + remaining,
                },
                &mut display,
            );
            let expected = selected
                .into_iter()
                .map(|index| expected_insertions[index].clone())
                .collect::<Vec<_>>();
            assert_eq!(insertions, expected, "remaining bytes: {remaining}");
            assert_eq!(display.compact(note), "[N1 applies here]\n");
            let next_note = "[Partial source analysis: next]\n";
            assert_eq!(display.compact(next_note), format!("[N2] {next_note}"));
        }
    }
}
