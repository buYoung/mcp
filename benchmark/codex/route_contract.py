"""Versioned Grafana route inputs. Loading or preparing never invokes a model."""
from __future__ import annotations

import datetime
import random
from pathlib import Path

from . import settings
from ..target_specs import active_target
from .core import digest, file_digest, read_json, require, write_json

TARGET = active_target()
PROFILE = TARGET["profile"]
SOURCE_COMMIT = TARGET["source_commit"]
SOURCE_REPO = TARGET["source_repo"]
SOURCE_URL = TARGET["source_url"]
SOURCE_DIR_NAME = TARGET["source_dir_name"]
TARGET_FORBIDDEN_WORD = TARGET["forbidden_word"]
GRADING_SUBJECT = TARGET["grading_subject"]
DATASET_MANIFEST_SHA256 = TARGET["dataset_manifest_sha256"]
TARGET_LOCK_SHA256 = "46080d0116832c07498f2d6d631469900b0c68ac4c9ca65322517c2ff17da2b2"
QUESTION_IDS = TARGET["question_ids"]
REPETITIONS = 3
MEASUREMENT_MODES = ("direct", "codemode")
ARM_IDS = ("codemap-search", "codegraph", "zvec-grep", "graphify", "codebase-memory-mcp", "rg")
DATA = settings.REPOSITORY / TARGET["data_relpath"]
TARGETS = settings.ROOT / "data/grafana-comparison-targets-v1"
PROFILE_PATH = settings.ROOT / "data" / TARGET["execution_profile_name"]
EVIDENCE = settings.ROOT / TARGET["evidence_dir_name"]
PREPARATION = settings.CACHE / "route-preparation"


def verify_bundle(root: Path) -> dict:
    """Checksum lists are data, never shell commands or paths outside the bundle."""
    listed = {}
    for line in (root / "SHA256SUMS").read_text().splitlines():
        checksum, name = line.split(maxsplit=1)
        name = name.strip().removeprefix("*")
        require(Path(name).name == name and name not in listed, "잘못된 고정 파일 목록")
        path = root / name
        require(path.is_file() and file_digest(path) == checksum, f"고정 파일 변경: {path}")
        listed[name] = checksum
    require(set(listed) | {"SHA256SUMS"} == {p.name for p in root.iterdir() if p.is_file()},
            f"고정 패키지 파일 목록 불일치: {root}")
    return {str((root / name).relative_to(settings.REPOSITORY)): file_digest(root / name)
            for name in sorted({*listed, "SHA256SUMS"})}


def frozen_inputs() -> dict:
    hashes = {**verify_bundle(DATA), **verify_bundle(TARGETS)}
    require(file_digest(DATA / "manifest.json") == DATASET_MANIFEST_SHA256, "데이터셋 manifest identity 변경")
    require(file_digest(TARGETS / "targets.lock.json") == TARGET_LOCK_SHA256, "비교 대상 lock identity 변경")
    manifest = read_json(DATA / "manifest.json")
    lock = read_json(TARGETS / "targets.lock.json")
    dataset_entry = lock.get("datasets", {}).get(TARGET["id"], lock["dataset"])
    require(dataset_entry["manifest_sha256"] == DATASET_MANIFEST_SHA256, "dataset/lock 결합 오류")
    require(manifest["source"]["commit"] == dataset_entry["source"]["commit"] == SOURCE_COMMIT,
            "고정 source commit 불일치")
    for name, metadata in manifest["files"].items():
        path = DATA / name
        require(file_digest(path) == metadata["sha256"] and path.stat().st_size == metadata["bytes"],
                f"manifest 파일 메타데이터 불일치: {name}")
    require(tuple(t["id"] for t in lock["comparisons"]) == ARM_IDS[1:], "비교군 변경")
    return {"hashes": hashes, "manifest": manifest, "lock": lock}


def load_dataset() -> dict:
    """Private rubric dataset; never pass this object to the solver."""
    frozen_inputs()
    dataset = read_json(DATA / "dataset.json")
    questions = read_json(DATA / "questions.json")
    evidence = read_json(DATA / "evidence.json")
    require(dataset["source"]["commit"] == evidence["source"]["commit"] == SOURCE_COMMIT,
            "route source identity 불일치")
    require(tuple(q["id"] for q in dataset["questions"]) == QUESTION_IDS, "route 문항 변경")
    require(questions == {"dataset_id": dataset["dataset_id"], "questions": [
        {"id": q["id"], "prompt": q["prompt"]} for q in dataset["questions"]]}, "풀이 입력 분리 오류")
    seen = set()
    for question in dataset["questions"]:
        counts = (question["core_fact_count"], question["extended_fact_count"])
        for level, count in zip(("core", "extended"), counts, strict=True):
            require(sum(f["level"] == level for f in question["facts"]) == count, "고정 fact 개수 변경")
        for fact in question["facts"]:
            require(fact["id"] not in seen, "중복 fact ID")
            seen.add(fact["id"])
            require(set(fact["evidence_ids"]) <= evidence["evidence"].keys(), "끊긴 fact evidence 참조")
    return dataset


def solver_questions() -> list[dict]:
    load_dataset()
    return read_json(DATA / "questions.json")["questions"]


def solver_prompt(question_id: str, source: Path, arm: str | None = None) -> str:
    from .execution import answer_prompt
    question = next(q for q in solver_questions() if q["id"] == question_id)
    prompt = answer_prompt(load_profile(), question)
    if arm == "rg":
        prompt = prompt.replace(
            "코드 탐색에는 navigation MCP에 노출된 도구를 최대한 사용한다. 그 도구로 할 수 없는 작업에만 에이전트의 기본 도구를 사용한다. 탐색은 제공된 소스 루트 안에서 수행하고 네트워크와 하위 에이전트는 사용하지 않는다.",
            "기본 코딩 에이전트 도구로 제공된 소스를 탐색한다. 사용할 도구와 탐색 방법은 스스로 선택한다. 탐색은 제공된 소스 루트 안에서 수행하고 네트워크와 하위 에이전트는 사용하지 않는다.")
    return prompt + f"\n\n탐색 소스 루트: {source.resolve()}\n"


def load_profile() -> dict:
    profile = read_json(PROFILE_PATH)
    require(profile["schema_version"] == 1 and profile["profile"] == PROFILE, "route 프로필 버전 오류")
    require(tuple(profile["arm_ids"]) == ARM_IDS and profile["repetitions"] == REPETITIONS, "문항별 반복 계획 변경")
    require(tuple(profile["measurement_modes"]) == MEASUREMENT_MODES, "측정 모드 계약 변경")
    require(profile["concurrency"] == 4 and type(profile["seed"]) is int, "route 동시 실행 수/seed 변경")
    require(profile["solver"] == {"model": "gpt-6.2-sol", "reasoning_effort": "medium"}, "풀이 모델 계약 변경")
    require(profile["solver_choices"] == [
        {"model": "gpt-6.2-sol", "name": "GPT 6.2 Sol", "backend": "codex", "reasoning_effort": "medium", "measurement_mode": "codemode"},
        {"model": "claude-opus-5-5", "name": "Claude Opus 5.5", "backend": "claude_code", "reasoning_effort": "medium", "measurement_mode": "direct"},
    ], "풀이 모델 선택 계약 변경")
    require(profile["grader"] == {"model": "gpt-6.2-astra", "reasoning_effort": "high"}, "채점 모델 계약 변경")
    require(profile["limits"] is None and "token_limit_basis" not in profile
            and profile["grader_timeout_seconds"] == 300
            and profile["execution_authorized"] is False,
            "준비 전용 실행 경계 변경")
    require(profile["baseline"]["arm"] == "rg" and profile["baseline"]["mode"] == "native_agent"
            and profile["baseline"]["search_product_mcp"] is False, "기본 에이전트 기준군 계약 변경")
    require(profile["index_mode"]["external_ai"] is False and profile["tool_access"]["default"] == "native_only",
            "확정된 도구/색인 정책 변경")
    require(profile["native_output_policy"] == {
        "product_defaults": True, "harness_byte_limit": None, "harness_line_limit": None,
        "automatic_pagination": False, "enrichment": False,
        "client_delivery": "record_observed_limits_and_unknowns_separately"}, "기본 응답 정책 변경")
    return profile


def solver_model(model: str | None = None) -> dict:
    profile = load_profile()
    selected = profile["solver"]["model"] if model is None else model
    choices = {item["model"]: item for item in profile["solver_choices"]}
    require(selected in choices, f"지원하지 않는 풀이 모델: {selected}")
    return {key: value for key, value in choices[selected].items() if key != "name"}


def arm_contracts() -> list[dict]:
    locked = frozen_inputs()["lock"]
    subject = locked["subject"]
    return [{"id": "codemap-search", "name": "codemap-search", "role": "subject",
             "path": "apps/codemap-search", **{key: subject[key] for key in ("version", "git_ref", "commit")},
             "pin_status": "release_source_frozen_binary_at_preparation"},
            *[{**{key: row[key] for key in ("id", "name", "role", "repository", "version", "release_tag", "commit", "source_archive")},
               **({"name": "기본 에이전트 (검색제품 없음)", "role": "native_agent_baseline"} if row["id"] == "rg" else {})}
              for row in locked["comparisons"]]]


def contract() -> dict:
    profile = load_profile()
    inputs = frozen_inputs()
    value = {"schema_version": 1, "profile": profile, "input_hashes": inputs["hashes"],
             "source_commit": SOURCE_COMMIT, "question_ids": list(QUESTION_IDS), "arms": arm_contracts()}
    value["contract_hash"] = digest(value)
    return value


def execution_key(arm: str, mode: str) -> str:
    require(arm in ARM_IDS and mode in MEASUREMENT_MODES, "unknown arm/mode")
    return f"{arm}/{mode}"


def solver_measurement_modes(model: str | None = None) -> tuple[str, ...]:
    return (solver_model(model)["measurement_mode"],)


def ordered_arms(names) -> tuple[str, ...]:
    """Named arms in contract order; rg stays in every subset because each relay carries its binary."""
    selected = tuple(arm for arm in ARM_IDS if arm in names)
    require(len(selected) == len(names) and "rg" in selected, "비교군 선택 오류: 고정 비교군 중에서 rg를 포함해 고릅니다")
    return selected


def relay_arms(ident: str) -> tuple[str, ...]:
    """The arms whose artifacts one arm's index, probe and relay read: its own and rg's."""
    return ordered_arms({ident, "rg"})


def schedule(model: str | None = None, arms: tuple[str, ...] = ARM_IDS) -> list[dict]:
    """The full seeded schedule, narrowed to the given arms without reordering the remaining slots."""
    arms = ordered_arms(arms)
    profile = load_profile()
    modes = solver_measurement_modes(model)
    rng = random.Random(profile["seed"])
    rows = []
    # Each repetition is a full question x arm round, so a stopped campaign keeps whole rounds comparable.
    for attempt in range(1, profile["repetitions"] + 1):
        questions = list(QUESTION_IDS)
        rng.shuffle(questions)
        for question in questions:
            conditions = [(arm, mode) for arm in ARM_IDS for mode in modes]
            rng.shuffle(conditions)
            rows.extend({"id": f"{question}-{arm}-{mode}-{attempt}", "question_id": question, "arm": arm,
                         "mode": mode, "attempt": attempt, "status": "planned"} for arm, mode in conditions)
    require(len(rows) == len({r["id"] for r in rows}) == len(QUESTION_IDS) * len(ARM_IDS) * profile["repetitions"] * len(modes),
            "계획 슬롯 오류")
    return [row for row in rows if row["arm"] in arms]


def implementation_hashes(names: list[str]) -> dict:
    return {name: file_digest(settings.REPOSITORY / name) for name in names}


def publish_handoff(name: str, payload: dict, *, implementation: list[str], dependencies: list[str] = ()) -> dict:
    shared = contract()
    result = {"schema_version": 1, "recorded_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
              "contract_hash": shared["contract_hash"], "input_hashes": shared["input_hashes"], **payload,
              "implementation_hashes": implementation_hashes(implementation),
              "dependency_hashes": {path: file_digest(EVIDENCE / path) for path in dependencies}}
    write_json(EVIDENCE / name, result)
    return result


def publish_contract() -> dict:
    value = contract()
    dataset = load_dataset()
    profile = value["profile"]
    return publish_handoff("01-contract.json", {
        **value, "status": "verified", "solver": profile["solver"], "solver_choices": profile["solver_choices"],
        "grader": profile["grader"],
        "repetitions": profile["repetitions"], "planned_solver_runs": len(schedule()), "limits": profile["limits"],
        "policy_decisions": profile["policy_decisions"], "tool_access": profile["tool_access"],
        "contract_paths": {"profile": str(PROFILE_PATH.relative_to(settings.REPOSITORY)),
                           "private_dataset": str((DATA / 'dataset.json').relative_to(settings.REPOSITORY)),
                           "solver_questions": str((DATA / 'questions.json').relative_to(settings.REPOSITORY))},
        "fact_counts": {q["id"]: {level: sum(f["level"] == level for f in q["facts"])
                                   for level in ("core", "extended")} for q in dataset["questions"]},
        "checks": {"bundle_hashes": "passed", "prompt_separation": "passed", "planned_unique_keys": len(schedule()),
                   "profiles": sorted(settings.profiles())},
        "solver_runs": 0, "grader_runs": 0,
        "limitations": ["Full source validation belongs to index preparation.",
                        "Exact model account availability has not been exercised."]},
        implementation=["benchmark/target_specs.py", "benchmark/codex/route_contract.py", "benchmark/codex/settings.py", str(PROFILE_PATH.relative_to(settings.REPOSITORY)), "benchmark/codex/execution.py", "benchmark/codex/runner.py"])


if __name__ == "__main__":
    record = publish_contract()
    print(f"{record['status']}: {record['planned_solver_runs']} planned slots; solver/grader calls: 0")
