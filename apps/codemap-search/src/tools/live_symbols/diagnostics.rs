use super::LiveAnchor;
use crate::parser::ExtractedFile;
use std::path::Path;

/// Diagnose only a requested, permission-checked path. Never enumerate excluded
/// source while trying to explain a failed query.
pub(super) fn unavailable(
    file: Option<&ExtractedFile>,
    anchor: &LiveAnchor,
    root: &Path,
    flow_digest: Option<&str>,
) -> Option<String> {
    let line = anchor.start_line.unwrap_or(1);
    let reason = unavailable_reason(file, &root.join(&anchor.file_path), flow_digest)?;
    Some(format!(
        "[Navigation unavailable — {}:{line}: {reason}.]\n",
        anchor.file_path,
    ))
}

/// Pre-checked freshness result shared across the 5 trailers of one `read view=source` call
/// so the target file is read, hashed, and gitignore-checked once instead of 5-6 times.
pub(super) struct PrecheckedFile {
    pub(super) reason: Option<String>,
    pub(super) source_bytes: Option<Vec<u8>>,
}

pub(super) fn precheck_file(
    file: Option<&ExtractedFile>,
    path: &Path,
    flow_digest: Option<&str>,
) -> PrecheckedFile {
    let cfg = crate::config::get();
    let reason = if !crate::workspace::walk_root_is_visible(path, true) {
        Some("excluded from the current index by path/Git rules".to_string())
    } else if !crate::lang::is_supported_source_path(path) {
        Some("file format is unsupported or disabled for indexing".to_string())
    } else if std::fs::metadata(path).is_ok_and(|metadata| metadata.len() > cfg.max_file_size) {
        Some(format!(
            "file exceeds index.max_file_size ({} bytes)",
            cfg.max_file_size
        ))
    } else if file.is_none() {
        Some(
            "file is not in this index generation; it may be newly created or previously excluded"
                .into(),
        )
    } else {
        let expected = file
            .and_then(|file| file.navigation.as_ref())
            .and_then(|navigation| navigation.implementations.as_ref())
            .map(|facts| facts.source_digest.as_str())
            .or(flow_digest);
        let Some(expected) = expected else {
            return PrecheckedFile {
                reason: None,
                source_bytes: None,
            };
        };
        let bytes = std::fs::read(path).ok();
        if bytes
            .as_deref()
            .is_some_and(|source| crate::implementations::digest(source) == expected)
        {
            return PrecheckedFile {
                reason: None,
                source_bytes: bytes,
            };
        }
        return PrecheckedFile {
            reason: Some(
                "source changed since indexing; declaration and relation locations are withheld until refresh".into(),
            ),
            source_bytes: bytes,
        };
    };
    PrecheckedFile {
        reason,
        source_bytes: None,
    }
}

/// Why the index cannot describe `path` as it is on disk, or `None` when it can.
pub(super) fn unavailable_reason(
    file: Option<&ExtractedFile>,
    path: &Path,
    flow_digest: Option<&str>,
) -> Option<String> {
    precheck_file(file, path, flow_digest).reason
}

pub(super) fn no_declaration(file: &ExtractedFile, line: usize, relations_only: bool) -> String {
    let reason = if relations_only {
        "no callable declaration overlaps the returned lines"
    } else if file.symbols.is_empty() {
        "the indexed parser result contains no declarations; expressions/comments/literals can still be present"
    } else {
        "returned lines do not overlap an indexed declaration"
    };
    format!(
        "[No declaration context — {}:{line}: {reason}.]\n",
        file.file_path
    )
}
