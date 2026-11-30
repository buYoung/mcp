"""Shared pinned ripgrep copy helper and native command-item helper."""
from __future__ import annotations

import os
import shutil
import tempfile
from pathlib import Path

from .core import file_digest, require


def pinned_rg(source: Path, rg_binary: Path) -> Path:
    """The shell can reveal command paths; keep the verified rg copy under an opaque source sibling."""
    destination = source.resolve().parent / "bin" / "rg"
    destination.parent.mkdir(exist_ok=True)
    require(not destination.is_symlink(), "rg copy symlink forbidden")
    expected = file_digest(rg_binary)
    if not destination.exists():
        fd, name = tempfile.mkstemp(prefix=".rg.", dir=destination.parent)
        os.close(fd)
        temporary = Path(name)
        try:
            shutil.copy2(rg_binary, temporary)
            temporary.replace(destination)
        finally:
            temporary.unlink(missing_ok=True)
    require(file_digest(destination) == expected, "rg copy drift")
    return destination


def command_items(events: list[dict]) -> list[dict]:
    """Join started/completed observations by native ID without double counting."""
    items = {}
    for event in events:
        item = event.get("item", {})
        if event.get("type") not in {"item.started", "item.updated", "item.completed"} or item.get("type") != "command_execution":
            continue
        require(isinstance(item.get("id"), str), "native command item ID 누락")
        prior = items.get(item["id"], {})
        items[item["id"]] = {**prior, **item, "completed": prior.get("completed", False) or event["type"] == "item.completed"}
    return list(items.values())
