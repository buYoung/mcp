"""Shared target definitions for benchmark harnesses."""
from __future__ import annotations

import os
from pathlib import Path

REPOSITORY = Path(__file__).resolve().parent.parent

TARGET_SPECS: dict[str, dict] = {
    "grafana": {
        "id": "grafana",
        "profile": "grafana-routes",
        "dataset_id": "grafana-routes-v6",
        "data_relpath": "benchmark/pi/data/grafana-routes-v6",
        "execution_profile_name": "grafana-execution-v1.json",
        "evidence_dir_name": "evidence",
        "dataset_manifest_sha256": "33fdd791be316fd3912ea5b1a401763357fab73b5ec6078b5cb6fce8d597a2ed",
        "source_dir_name": "grafana",
        "source_repo": "grafana/grafana",
        "source_url": "https://github.com/grafana/grafana.git",
        "source_commit": "c0a598f5a49abf2014f67e806075d8ad267c9efb",
        "question_ids": (
            "git-sync-job-dispatch",
            "alertmanager-config-autosync",
            "scope-annotation-filter",
        ),
        "forbidden_word": "grafana",
        "grading_subject": "고정 Grafana 커밋",
        "readiness": {
            "primary_file": "pkg/setting/setting.go",
            "secondary_file": "packages/grafana-data/src/utils/uuid.ts",
            "primary_symbol": "DefaultSQLExpressionCellLimit",
            "secondary_symbol": "generateUUID",
            "query": "configuration settings",
        },
    },
    "zed": {
        "id": "zed",
        "profile": "zed-routes",
        "dataset_id": "zed-routes-v1",
        "data_relpath": "benchmark/data/zed-routes-v1",
        "execution_profile_name": "zed-execution-v1.json",
        "evidence_dir_name": "evidence-zed",
        "dataset_manifest_sha256": "633c7ee64db1a85be72b6b71ac9e00e4150e3ff117aa4c2c6aace1fa231b3a0c",
        "source_dir_name": "zed",
        "source_repo": "zed-industries/zed",
        "source_url": "https://github.com/zed-industries/zed.git",
        "source_commit": "985bbf42e684ef5b5a9312a6abf075aeafbaf5b9",
        "question_ids": (
            "agent-sandbox-isolation",
            "branch-diff-and-gutter-base",
            "lsp-call-hierarchy",
        ),
        "forbidden_word": "zed",
        "grading_subject": "고정 Zed 커밋",
        "readiness": {
            "primary_file": "crates/line_ending_selector/src/line_ending_selector.rs",
            "secondary_file": "crates/line_ending_selector/src/line_ending_indicator.rs",
            "primary_symbol": "LineEndingSelector",
            "secondary_symbol": "LineEndingIndicator",
            "query": "line ending selector",
        },
    },
}


def active_target_name() -> str:
    name = os.environ.get("BENCH_TARGET", "grafana").strip() or "grafana"
    if name not in TARGET_SPECS:
        raise ValueError(f"지원하지 않는 BENCH_TARGET: {name!r} (허용: {', '.join(sorted(TARGET_SPECS))})")
    return name


def active_target() -> dict:
    return TARGET_SPECS[active_target_name()]
