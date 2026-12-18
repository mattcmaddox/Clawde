#!/usr/bin/env python3
"""Offline tests for scripts/eval.

These tests never invoke Clawde or a provider. They cover the harness contracts
that should remain deterministic even when live free-tier services are flaky.
"""

import json
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from derive_catalog_facts import CATALOG_RS, parse_catalog  # noqa: E402
from run_eval import (  # noqa: E402
    load_fixture_turns,
    append_result,
    fixture_label,
    load_catalog_facts,
    parse_judge_output,
    parse_stream_events,
    run_assertions,
    run_process_stream,
    validate_expected,
)
from summarize import normalize_fixture  # noqa: E402


class EvalHarnessTests(unittest.TestCase):
    def test_catalog_parser_resolves_string_constants(self):
        entries = parse_catalog(CATALOG_RS)
        cloudflare = next(entry for entry in entries if entry["id"] == "cloudflare")
        facts = load_catalog_facts()
        snapshot_cloudflare = next(e for e in facts["upstreams"] if e["id"] == "cloudflare")
        # Cloudflare's default_model is a Rust const; the parser must resolve
        # it to the same id the checked-in facts snapshot carries.
        self.assertEqual(cloudflare["default_model"], snapshot_cloudflare["default_model"])
        self.assertTrue(cloudflare["default_model"].startswith("@cf/"))
        # Count is asserted against the facts snapshot, not a literal: the
        # catalog changes (additions/retirements) must not require test edits.
        self.assertEqual(len(entries), len(facts["ids"]))

    def test_runtime_catalog_facts_match_checked_in_snapshot(self):
        facts = load_catalog_facts()
        parsed = parse_catalog(CATALOG_RS)
        self.assertEqual(facts["ids"], [entry["id"] for entry in parsed])
        self.assertEqual(facts["upstreams"], parsed)
        self.assertEqual(facts["ids"][0], "github-copilot")

    def test_fixture_schema_validation(self):
        fixture_root = Path(__file__).resolve().parent / "fixtures"
        for fixture in fixture_root.iterdir():
            expected = json.loads((fixture / "expected.json").read_text())
            self.assertEqual(validate_expected(expected), [], fixture.name)
        self.assertTrue(validate_expected({"assert": [{"type": "unknown"}]}))

    def test_count_assertion_bounds_regex_matches(self):
        run = {"tools_used": []}
        catalog = {}
        output = "- a\n- b\n- c\n- d"
        exact = [{"type": "count", "value": "(^|\\n)- ", "min": 4, "max": 4}]
        self.assertTrue(run_assertions(exact, output, run, catalog)[0]["passed"])
        too_few = [{"type": "count", "value": "(^|\\n)- ", "min": 5}]
        self.assertFalse(run_assertions(too_few, output, run, catalog)[0]["passed"])
        at_least = [{"type": "count", "value": "rate_limited", "min": 2}]
        self.assertTrue(
            run_assertions(at_least, "rate_limited here and rate_limited there", run, catalog)[0]["passed"]
        )
        # Counted as whole matches, not capture groups.
        self.assertEqual(
            len(list(__import__("re").finditer("(^|\\n)- ", output))), 4
        )

    def test_load_fixture_turns_supports_conversation_fixtures(self):
        root = Path(__file__).resolve().parent / "fixtures"
        # Single-turn fixture: turns.json absent -> [prompt].
        single = load_fixture_turns(root / "catalog-order", "prompt text")
        self.assertEqual(single, ["prompt text"])
        # Conversation fixture: turns.json drives the sequence.
        multi = load_fixture_turns(root / "retention", "")
        self.assertEqual(len(multi), 2)
        self.assertEqual(multi[1], "Now answer.")
        # Bare --prompt: always a single turn.
        self.assertEqual(load_fixture_turns(None, "hi"), ["hi"])
        # Malformed turns.json -> None (error printed, run aborted).
        with tempfile.TemporaryDirectory() as tmp:
            bad = Path(tmp) / "bad"
            bad.mkdir()
            (bad / "turns.json").write_text('[]')  # empty list
            self.assertIsNone(load_fixture_turns(bad, ""))
            (bad / "turns.json").write_text('"not a list"')
            self.assertIsNone(load_fixture_turns(bad, ""))

    def test_mentions_upstreams_uses_identifier_boundaries(self):
        assertions = [{"type": "mentions-upstreams", "min": 1}]
        run = {"tools_used": []}
        catalog = {"ids": ["groq"]}
        self.assertTrue(run_assertions(assertions, "The groq provider is available.", run, catalog)[0]["passed"])
        self.assertFalse(run_assertions(assertions, "This is groqish output.", run, catalog)[0]["passed"])

    def test_stream_events_capture_text_tools_and_attribution(self):
        lines = [
            (100.05, '{"type":"provider_attribution","provider_id":"free","upstream_id":"groq"}'),
            (100.10, '{"type":"tool_start","tool":"Read"}'),
            (100.20, '{"type":"text_delta","text":"hello"}'),
            (100.30, '{"type":"result","cost_usd":0.01,"upstream":"groq"}'),
        ]
        run = parse_stream_events(lines, 100.0)
        self.assertEqual(run["response_text"], "hello")
        self.assertEqual(run["first_text_delta_ms"], 200)
        self.assertEqual(run["tool_sequence"], ["Read"])
        self.assertEqual(run["upstream_id"], "groq")
        self.assertEqual(run["cost_usd"], 0.01)

    def test_judge_parser_accepts_supported_scales_and_rejects_empty(self):
        self.assertEqual(parse_judge_output("SCORE=0.85\nREASON=complete")[0], 0.85)
        self.assertEqual(parse_judge_output('{"score": 8, "reason": "good"}')[0], 0.8)
        self.assertIsNone(parse_judge_output("SCORE=.\nREASON=bad")[0])

    def test_process_timeout_drains_both_pipes_and_kills_child(self):
        command = [
            sys.executable,
            "-c",
            "import sys,time; print('partial', flush=True); sys.stderr.write('e'*100000); sys.stderr.flush(); time.sleep(5)",
        ]
        started = time.monotonic()
        lines, stderr, exit_code, timed_out, elapsed_ms, _ = run_process_stream(
            command, env=dict(), timeout=0.2
        )
        elapsed = time.monotonic() - started
        self.assertTrue(timed_out)
        self.assertIsNone(exit_code)
        self.assertLess(elapsed, 2.0)
        self.assertTrue(lines)
        self.assertGreater(len(stderr), 0)
        self.assertLess(elapsed_ms, 2000)

    def test_result_append_is_valid_jsonl(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "nested" / "results.jsonl"
            append_result(path, {"ok": True})
            append_result(path, {"ok": False})
            records = [json.loads(line) for line in path.read_text().splitlines()]
        self.assertEqual(records, [{"ok": True}, {"ok": False}])

    def test_summary_normalizes_legacy_absolute_fixture_paths(self):
        fixture = Path(__file__).resolve().parent / "fixtures" / "trajectory"
        self.assertEqual(normalize_fixture(str(fixture)), "scripts/eval/fixtures/trajectory")

    def test_fixture_label_is_repo_stable(self):
        fixture = Path(__file__).resolve().parent / "fixtures" / "trajectory"
        self.assertEqual(fixture_label(fixture), "scripts/eval/fixtures/trajectory")
        self.assertIsNone(fixture_label(None))

    def test_catalog_facts_check_flags_a_stale_snapshot(self):
        # The pre-commit hook and CI both call `--check`; if it ever reported a
        # stale snapshot as current, a catalog change would land and then block
        # every later commit at the live eval gate.
        script = Path(__file__).resolve().parent / "derive_catalog_facts.py"
        checked_in = Path(__file__).resolve().parent / "fixtures" / "catalog-order" / "catalog_facts.json"

        fresh = subprocess.run(
            [sys.executable, str(script), "--check", "--out", str(checked_in)],
            capture_output=True,
            text=True,
        )
        self.assertEqual(fresh.returncode, 0, fresh.stderr)
        self.assertIn("up to date", fresh.stdout)

        with tempfile.TemporaryDirectory() as directory:
            stale = Path(directory) / "catalog_facts.json"
            stale.write_text(json.dumps({"source_sha256": "0" * 64, "ids": []}))
            checked = subprocess.run(
                [sys.executable, str(script), "--check", "--out", str(stale)],
                capture_output=True,
                text=True,
            )
            self.assertEqual(checked.returncode, 1)
            self.assertIn("out of date", checked.stderr)
            self.assertIn("derive_catalog_facts.py --out", checked.stderr)

            missing = subprocess.run(
                [sys.executable, str(script), "--check", "--out", str(Path(directory) / "absent.json")],
                capture_output=True,
                text=True,
            )
            self.assertEqual(missing.returncode, 1)


if __name__ == "__main__":
    unittest.main()
