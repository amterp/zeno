#!/usr/bin/env python3
"""Verifies that CI's jobs passed and that its test shards ran every discovered test with no gaps.

    tools/verify-ci-shards.py [--needs <json>] --counts-dir <dir> --expect-suite <name>...

`--needs` is GitHub's `needs` context, `{"build": {"result": "success", ...}, ...}`. Every job in it
must have succeeded.

Reads every JSON count file under `--counts-dir` (recursively):
- Expected-count files (written by the build job): `{"suite": ..., "discovered": N}`.
- Shard-count files (written by each test shard):
  `{"suite": ..., "shard": K, "total": N, "passed": P[, "discovered": D]}`.

For each expected suite, verifies:
- every shard 1..N reported exactly once (no missing or duplicate shards, all agree on N),
- every shard ran at least one test (`passed > 0`),
- the discovered count is positive and consistent across the expected file and shards,
- the sum of `passed` across all shards equals `discovered`.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path


def load_records(counts_dir: Path) -> tuple[dict[str, list[int]], dict[str, list[dict]]]:
    expected: dict[str, list[int]] = {}
    shards: dict[str, list[dict]] = {}
    files = sorted(counts_dir.rglob("*.json"))
    if not files:
        raise RuntimeError(f"no JSON count files found under {counts_dir}")

    for path in files:
        try:
            data = json.loads(path.read_text())
        except (OSError, ValueError) as error:
            raise RuntimeError(f"could not parse {path}: {error}") from error
        if not isinstance(data, dict) or not isinstance(data.get("suite"), str):
            raise RuntimeError(f"{path} is missing a string 'suite' field")
        suite = data["suite"]
        if "shard" in data:
            shards.setdefault(suite, []).append({**data, "_file": str(path)})
        elif "discovered" in data:
            discovered = data["discovered"]
            if type(discovered) is not int or discovered <= 0:
                raise RuntimeError(f"{path} has invalid 'discovered' count: {discovered!r}")
            expected.setdefault(suite, []).append(discovered)
        else:
            raise RuntimeError(f"{path} has neither 'shard' nor 'discovered'")

    return expected, shards


def verify_suite(suite: str, expected_counts: list[int], suite_shards: list[dict]) -> str:
    if not suite_shards:
        raise RuntimeError(f"{suite}: no shard count files reported")

    totals: set[int] = set()
    seen_indices: dict[int, str] = {}
    shard_discovered: set[int] = set()
    passed_by_index: dict[int, int] = {}

    for record in suite_shards:
        source = record["_file"]
        shard = record.get("shard")
        total = record.get("total")
        passed = record.get("passed")
        if type(shard) is not int or type(total) is not int or total < 1 or not (1 <= shard <= total):
            raise RuntimeError(f"{suite}: invalid shard/total ({shard!r}/{total!r}) in {source}")
        if type(passed) is not int or passed <= 0:
            raise RuntimeError(f"{suite}: shard {shard}/{total} ran {passed!r} tests ({source})")
        totals.add(total)
        if shard in seen_indices:
            raise RuntimeError(
                f"{suite}: duplicate shard {shard}/{total} in {seen_indices[shard]} and {source}"
            )
        seen_indices[shard] = source
        passed_by_index[shard] = passed
        if "discovered" in record:
            discovered = record["discovered"]
            if type(discovered) is not int or discovered <= 0:
                raise RuntimeError(f"{suite}: invalid discovered {discovered!r} in {source}")
            shard_discovered.add(discovered)

    if len(totals) != 1:
        raise RuntimeError(f"{suite}: shards disagree on total shard count: {sorted(totals)}")
    total_shards = next(iter(totals))

    missing = [i for i in range(1, total_shards + 1) if i not in seen_indices]
    if missing:
        raise RuntimeError(
            f"{suite}: missing shard(s) {missing} of {total_shards} "
            f"(saw {sorted(seen_indices.keys())})"
        )

    if len(expected_counts) > 1 and len(set(expected_counts)) != 1:
        raise RuntimeError(f"{suite}: conflicting expected discovered counts: {expected_counts}")
    if len(shard_discovered) > 1:
        raise RuntimeError(f"{suite}: shards disagree on discovered count: {sorted(shard_discovered)}")

    if expected_counts and shard_discovered:
        if expected_counts[0] != next(iter(shard_discovered)):
            raise RuntimeError(
                f"{suite}: expected discovered {expected_counts[0]} disagrees with shards "
                f"{next(iter(shard_discovered))}"
            )
        discovered_count = expected_counts[0]
    elif expected_counts:
        discovered_count = expected_counts[0]
    elif shard_discovered:
        if len(suite_shards) != sum(1 for r in suite_shards if "discovered" in r):
            raise RuntimeError(f"{suite}: some shards omitted 'discovered' and no expected file exists")
        discovered_count = next(iter(shard_discovered))
    else:
        raise RuntimeError(f"{suite}: no discovered test count found in expected file or shards")

    ordered_passed = [passed_by_index[i] for i in range(1, total_shards + 1)]
    total_passed = sum(ordered_passed)
    if total_passed != discovered_count:
        breakdown = " + ".join(str(n) for n in ordered_passed)
        raise RuntimeError(
            f"{suite}: shard sum {total_passed} ({breakdown}) != discovered {discovered_count}"
        )

    breakdown = " + ".join(str(n) for n in ordered_passed)
    return (
        f"  ok  {suite}: {total_passed}/{discovered_count} tests across "
        f"{total_shards} shard(s) ({breakdown})"
    )


def jobs_not_passed(needs: str) -> list[str]:
    try:
        results = {job: needed["result"] for job, needed in json.loads(needs).items()}
    except (ValueError, TypeError, KeyError, AttributeError):
        return [f"could not read which jobs passed: {needs!r}"]
    if not results:
        return ["no job is named, so none is known to have passed"]
    return [f"{job}: {result}" for job, result in results.items() if result != "success"]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--needs", metavar="JSON", help="GitHub's needs context")
    parser.add_argument("--counts-dir", required=True, help="directory holding count JSON files")
    parser.add_argument(
        "--expect-suite",
        action="append",
        required=True,
        metavar="SUITE",
        help="suite name that must be completely covered",
    )
    arguments = parser.parse_args()

    errors = jobs_not_passed(arguments.needs) if arguments.needs is not None else []
    summaries: list[str] = []
    suites = arguments.expect_suite
    try:
        expected, shards = load_records(Path(arguments.counts_dir))
    except RuntimeError as error:
        errors.append(str(error))
        suites = []
    for suite in suites:
        try:
            summaries.append(verify_suite(suite, expected.get(suite, []), shards.get(suite, [])))
        except RuntimeError as error:
            errors.append(str(error))

    for line in summaries:
        print(line)
    if errors:
        for error in errors:
            print(f"verify-ci-shards: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
