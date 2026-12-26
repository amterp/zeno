#!/usr/bin/env python3
"""The rule that chooses a stable candidate, on releases, bugs and days of use made up here."""

import importlib.machinery
import importlib.util
import tomllib
import unittest
from datetime import datetime, timedelta, timezone
from pathlib import Path

TOOL = Path(__file__).resolve().parent / "stable-candidate"
LOADER = importlib.machinery.SourceFileLoader("stable_candidate", str(TOOL))
CANDIDATE = importlib.util.module_from_spec(importlib.util.spec_from_loader(LOADER.name, LOADER))
LOADER.exec_module(CANDIDATE)

NOW = datetime(2027, 1, 10, 12, tzinfo=timezone.utc)
SETTINGS = {"min_used_days": 2, "min_records_per_day": 3}
STABLE = (0, 39, 2)


def nightly(version, days_old=9):
    return {"version": CANDIDATE.number(version), "published_at": NOW - timedelta(days=days_old), "qa_reports": []}


def bug(column="next", **fields):
    return CANDIDATE.Bug({"id": "a_1", "title": "It crashes", "column": column, **fields})


def used(**days):
    """`used(v41=[1, 2])` is 0.41.0 used on the 1st and the 2nd."""
    return {(day, (0, int(version[1:]), 0)) for version, held in days.items() for day in held}


def chosen(nightlies, bugs=(), days=None):
    """What is chosen, where every nightly was used on two days unless `days` says otherwise."""
    return CANDIDATE.choose(STABLE, nightlies, bugs, used(v99=[1, 2]) if days is None else days, SETTINGS, NOW)


class Choosing(unittest.TestCase):
    def test_the_newest_nightly_with_nothing_in_its_way_is_chosen(self):
        answer = chosen(
            [nightly("0.41.0"), nightly("0.42.0"), nightly("0.43.0")], days=used(v42=[1, 2], v43=[3]))
        self.assertEqual(answer["candidate"], "0.42.0")
        self.assertEqual([one["version"] for one in answer["nightlies"]], ["0.43.0", "0.42.0", "0.41.0"])

    def test_nothing_older_than_stable_is_looked_at(self):
        self.assertEqual(chosen([nightly("0.39.1")])["nightlies"], [])

    def test_a_later_nightlys_use_counts_for_the_ones_it_contains(self):
        answer = chosen([nightly("0.41.0"), nightly("0.42.0")], days=used(v41=[1], v42=[2]))
        self.assertEqual(answer["candidate"], "0.41.0")
        self.assertEqual([one["days"] for one in answer["nightlies"]], [1, 2])

    def test_one_day_on_two_versions_is_one_day(self):
        answer = chosen([nightly("0.41.0")], days=used(v41=[1], v42=[1]))
        self.assertEqual(answer["nightlies"][0]["days"], 1)

    def test_a_version_from_before_use_was_recorded_goes_by_its_age(self):
        answer = chosen([nightly("0.40.0", days_old=3), nightly("0.41.0")], days=used(v41=[1]))
        self.assertEqual(answer["candidate"], "0.40.0")
        self.assertEqual(answer["nightlies"][1]["days_are"], "since_release")

    def test_an_old_nightly_that_could_record_its_use_and_shows_none_is_not_chosen(self):
        for days in (used(), used(v42=[1])):
            self.assertIsNone(chosen([nightly("0.41.0", days_old=30)], days=days)["candidate"], days)


class Blocking(unittest.TestCase):
    def versions_blocked(self, **fields):
        answer = chosen([nightly("0.40.0"), nightly("0.41.0"), nightly("0.42.0")], [bug(**fields)])
        return [one["version"] for one in reversed(answer["nightlies"]) if one["blockers"]]

    def test_a_bug_blocks_from_where_it_came_in_to_where_it_was_fixed(self):
        self.assertEqual(self.versions_blocked(introduced_in="0.41.0", fixed_in="0.42.0"), ["0.41.0"])
        self.assertEqual(self.versions_blocked(introduced_in="0.41.0"), ["0.41.0", "0.42.0"])

    def test_a_bug_that_stable_has_blocks_nothing(self):
        self.assertEqual(self.versions_blocked(introduced_in="0.38.0"), [])
        self.assertEqual(self.versions_blocked(seen_in=["0.42.0", "0.39.1"]), [])

    def test_a_bug_nobody_traced_blocks_every_nightly_that_lacks_its_fix(self):
        self.assertEqual(self.versions_blocked(), ["0.40.0", "0.41.0", "0.42.0"])
        self.assertEqual(self.versions_blocked(seen_in=["0.41.0"], fixed_in="0.42.0"), ["0.40.0", "0.41.0"])

    def test_a_bug_fixed_before_stable_and_back_since_blocks(self):
        self.assertEqual(self.versions_blocked(introduced_in="0.40.0", seen_in=["0.38.0"]), ["0.40.0", "0.41.0", "0.42.0"])

    def test_a_done_card_that_names_no_fixing_version_still_blocks_and_says_why(self):
        answer = chosen([nightly("0.40.0")], [bug(column="done", introduced_in="0.40.0")])
        self.assertIn("fixed_in", answer["nightlies"][0]["in_the_way"][0])


    def test_a_version_reads_as_zeno_prints_it_and_anything_else_is_refused(self):
        self.assertEqual(self.versions_blocked(seen_in=["zeno 0.39.2"]), [])
        self.assertEqual(self.versions_blocked(seen_in=["0.39.1-dev"]), [])
        for wrong in ({"seen_in": ["latest"]}, {"introduced_in": "0.41"}, {"fixed_in": "next"}):
            with self.assertRaisesRegex(ValueError, "a_1 says"):
                bug(**wrong)


class Use(unittest.TestCase):
    def records(self, day, count, version=None, machine="local"):
        at = datetime(2027, 1, day, 10).timestamp() * 1000
        event = {"kind": "config_snapshot", "zeno_version": version} if version else {"kind": "action"}
        return [{"machine": machine, "ts_ms": at + position, "event": event} for position in range(count)]

    def days(self, *records):
        found = CANDIDATE.days_of_use([one for some in records for one in some], 3)
        return sorted((day.day, version) for day, version in found)

    def test_a_day_counts_for_the_version_last_launched_once_it_saw_enough(self):
        self.assertEqual(
            self.days(
                self.records(1, 1, "0.40.0"), self.records(2, 3), self.records(3, 2),
                self.records(4, 1, "0.41.0-dev"), self.records(5, 5)),
            [(2, (0, 40, 0)), (5, (0, 41, 0))])

    def test_each_machine_runs_its_own_version(self):
        self.assertEqual(
            self.days(
                self.records(1, 3, "0.40.0"), self.records(1, 3, "0.41.0", machine="d1"),
                self.records(2, 3, machine="d1")),
            [(1, (0, 40, 0)), (1, (0, 41, 0)), (2, (0, 41, 0))])

    def test_use_from_before_versions_were_recorded_is_left_out(self):
        self.assertEqual(self.days(self.records(1, 9)), [])


class Judging(unittest.TestCase):
    def test_only_new_bugs_nobody_judged_are_listed(self):
        def card(name, **fields):
            return {"id": name, "title": name, "column": "next", "type": "bug", "created_at_millis": 2000, **fields}

        cards = [
            card("new"), card("old", created_at_millis=500), card("judged", blocks_stable="no"),
            card("wish", type="feature")]
        found = CANDIDATE.unjudged(cards, datetime.fromtimestamp(1, timezone.utc))
        self.assertEqual([bug["card"] for bug in found], ["new"])


class Files(unittest.TestCase):
    def test_the_settings_hold_what_the_rule_reads(self):
        self.assertLessEqual(SETTINGS.keys(), tomllib.loads(CANDIDATE.SETTINGS.read_text()).keys())

    def test_the_board_has_the_fields_the_rule_reads(self):
        board = tomllib.loads((CANDIDATE.CHECKOUT / ".kan/boards/main/config.toml").read_text())
        for field in ("blocks_stable", "introduced_in", "seen_in", "fixed_in"):
            self.assertIn(field, board["custom_fields"])


if __name__ == "__main__":
    unittest.main()
