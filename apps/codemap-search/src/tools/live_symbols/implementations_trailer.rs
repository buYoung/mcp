//! Implementation/override trailer for `read view=source`: source-proven implementations,
//! overrides, and Rust explicit impl blocks outside the read window. Source rows above the
//! trailer stay byte-for-byte unchanged, and lookups read only the precomputed
//! `ImplementationIndex` without reparsing.

use super::LiveOutput;
use crate::index::EngineSupervisor;

/// Bytes for the whole implementation trailer, including its header.
const TRAILER_BYTE_CAP: usize = 1024;
pub(crate) const HEADER: &str = crate::implementations::SOURCE_TRAILER_HEADER;

/// The trailer for a read window, within `byte_cap` bytes and never above [`TRAILER_BYTE_CAP`].
pub(super) fn compute_with_context(
    engine: &EngineSupervisor,
    output: &LiveOutput,
    byte_cap: usize,
    shared: Option<&super::SharedTrailerContext<'_, '_>>,
    prechecked: Option<&super::diagnostics::PrecheckedFile>,
) -> Option<super::ComputedTrailer> {
    let byte_cap = byte_cap.min(TRAILER_BYTE_CAP);
    if !output.should_list_outside_callers || byte_cap < HEADER.len() + 48 {
        return None;
    }
    let [anchor] = output.anchors.as_slice() else {
        return None;
    };
    let (start, end) = anchor.start_line.zip(anchor.end_line)?;
    if !engine.is_active()
        || engine.is_warming()
        || engine.is_dead()
        || engine.last_error().is_some()
    {
        return None;
    }
    let path = anchor.file_path.as_str();
    if let Some(ctx) = shared {
        if ctx.filter.is_file_excluded(path) {
            return None;
        }
        let file = ctx
            .snapshot
            .call_lookup()
            .file_index(path)
            .and_then(|pos| ctx.files.get(pos))
            .map(|f| &**f)?;
        let is_unavailable = match prechecked {
            Some(checked) => checked.reason.is_some(),
            None => super::diagnostics::unavailable(
                Some(file),
                anchor,
                ctx.root,
                ctx.snapshot.flows().digest(path),
            )
            .is_some(),
        };
        if is_unavailable {
            return None;
        }
        return ctx
            .snapshot
            .implementations()
            .source_trailer(path, start, end, ctx.root, byte_cap)
            .map(super::ComputedTrailer::fixed);
    }
    let root = crate::workspace::root_dir().ok()?;
    let filter = crate::callers::test_code::TestCodeFilter::from_config(&root);
    if filter.is_file_excluded(path) {
        return None;
    }
    let snapshot = engine.published_snapshot();
    let files = snapshot.codemap();
    let file = snapshot
        .call_lookup()
        .file_index(path)
        .and_then(|pos| files.get(pos))
        .map(|f| &**f)?;
    if super::diagnostics::unavailable(Some(file), anchor, &root, snapshot.flows().digest(path))
        .is_some()
    {
        return None;
    }
    snapshot
        .implementations()
        .source_trailer(path, start, end, &root, byte_cap)
        .map(super::ComputedTrailer::fixed)
}
