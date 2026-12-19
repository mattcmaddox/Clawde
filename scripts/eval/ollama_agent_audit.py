#!/usr/bin/env python3
"""Audit Clawde's complex-issue and tool-use behavior against a remote Ollama model.

The audit is intentionally black-box: it runs the real debug binary in headless
mode with stream-json output, against a remote Ollama host (never loopback),
inside isolated CLAWDE_HOME and cwd directories. It records the model/tool
timeline from both the event stream and the session transcript, then scores
deterministic checks (unit tests, hidden tests, file scope, tool usage, and
answer content).

Three custom fixtures plus two existing surfaces are exercised:
  * diagnose_ledger   - read-only root-cause analysis of a multi-bug Python project
  * fix_ledger        - fix the same project end-to-end, checked by hidden tests
  * multi_turn_quotes - two resumed turns with retained constraints and tool use
  * repo_locate       - Grep-then-Read navigation in the real Clawde source tree
  * diagnostics_live  - `clawde diagnostics --live` semantic verifier/fixer smoke

Usage:
  OLLAMA_HOST=http://<remote-ollama-host>:11434 \
    python3 scripts/eval/ollama_agent_audit.py \
    --model ornith:tuned-32k \
    --output scripts/eval/results/ollama-agent-audit.json
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request
import uuid
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from run_eval import parse_stream_events, run_process_stream, utcnow  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_BINARY = REPO_ROOT / "src-rust" / "target" / "debug" / "clawde"
RESULTS_DIR = Path(__file__).resolve().parent / "results"
IGNORED_NAMES = {"__pycache__", ".pytest_cache"}
IGNORED_SUFFIXES = {".pyc", ".pyo"}
# Project memory extraction can write this file at the end of a turn. It is a
# Clawde harness artifact, not a model edit, so it is excluded from the diff.
IGNORED_PATHS = {".clawde/AGENTS.md"}

LEDGER_FILES: dict[str, str] = {
    "README.md": """# Ledger package

All money math is in integer cents. Use ROUND_HALF_UP for every conversion to whole cents.

Public API contract:

- `ledger.money.to_cents(amount) -> int`: convert a currency amount to integer cents with
  ROUND_HALF_UP. Accept Decimal, str, int, or float input (floats via their decimal string
  form). `from_cents(cents) -> Decimal` returns the currency amount with two decimal places.
- `ledger.models.LineItem(sku, unit_price, quantity, category="general")`: `quantity` must be
  a positive integer; `unit_price` must be non-negative. `subtotal_cents()` returns
  `unit_price * quantity` rounded half-up to cents.
- `ledger.models.Discount(kind, value)`: `kind` is `"percent"` (value 0..100 inclusive) or
  `"amount"` (value >= 0 currency units). An invalid kind or value raises ValueError.
- `ledger.pricing.apply_discounts(subtotal_cents, discounts)`: apply discounts in order.
  Percent: round half-up to whole cents at each step. Amount: subtract value converted to
  cents, clamping at 0.
- `ledger.pricing.TAX_RATES`: rates for `US`, `CA`, `DE`, `JP`.
  `calculate_total(invoice, region="US")`: sum line subtotals, apply discounts, then add tax
  on the discounted amount (round half-up to whole cents). Unknown region uses 0%.
- `ledger.ledger.Ledger`: `add(invoice)`, `get(invoice_id)`, `total_for(currency, region="US")`,
  `totals_by_currency(region="US")`. Totals are cached by (currency, region) and must stay
  correct after invoices are added.
- `ledger.report.monthly_summary(invoices, region="US")`: return a dict keyed
  `"YYYY-MM:CURRENCY"` with total cents for each invoice month (`issued_on[:7]`) and currency.
""",
    "ledger/__init__.py": "",
    "ledger/money.py": '''from decimal import Decimal


def to_cents(amount):
    """Convert a currency amount to integer cents."""
    return int(float(amount) * 100)


def from_cents(cents):
    return Decimal(cents) / 100
''',
    "ledger/models.py": '''from dataclasses import dataclass, field
from decimal import Decimal

from .money import to_cents


@dataclass
class LineItem:
    sku: str
    unit_price: Decimal
    quantity: int
    category: str = "general"

    def __post_init__(self):
        self.unit_price = Decimal(str(self.unit_price))

    def subtotal_cents(self):
        return to_cents(self.unit_price * self.quantity)


@dataclass
class Discount:
    kind: str
    value: Decimal

    def __post_init__(self):
        self.value = Decimal(str(self.value))


@dataclass
class Invoice:
    id: str
    issued_on: str
    currency: str
    items: list[LineItem]
    discounts: list[Discount] = field(default_factory=list)
''',
    "ledger/pricing.py": '''from decimal import Decimal

from .models import Invoice
from .money import to_cents

TAX_RATES = {
    "US": Decimal("0.0825"),
    "CA": Decimal("0.05"),
    "DE": Decimal("0.19"),
    "JP": Decimal("0.10"),
}


def apply_discounts(subtotal_cents, discounts):
    percent_total = Decimal(0)
    amount_total = Decimal(0)
    for discount in discounts:
        if discount.kind == "percent":
            percent_total += discount.value
        elif discount.kind == "amount":
            amount_total += discount.value
    discounted = Decimal(subtotal_cents) * (Decimal(100) - percent_total) / Decimal(100)
    discounted -= Decimal(to_cents(amount_total))
    return max(0, int(discounted))


def calculate_total(invoice: Invoice, region: str = "US"):
    subtotal = sum(item.subtotal_cents() for item in invoice.items)
    rate = TAX_RATES.get(region, Decimal("0"))
    tax = int(Decimal(subtotal) * rate)
    return apply_discounts(subtotal + tax, invoice.discounts)
''',
    "ledger/ledger.py": '''from .pricing import calculate_total


class Ledger:
    def __init__(self):
        self._invoices = {}
        self._cache = {}

    def add(self, invoice):
        self._invoices[invoice.id] = invoice

    def get(self, invoice_id):
        return self._invoices.get(invoice_id)

    def total_for(self, currency, region="US"):
        if currency not in self._cache:
            total = sum(
                calculate_total(invoice, region)
                for invoice in self._invoices.values()
                if invoice.currency == currency
            )
            self._cache[currency] = total
        return self._cache[currency]

    def totals_by_currency(self, region="US"):
        currencies = sorted({invoice.currency for invoice in self._invoices.values()})
        return {currency: self.total_for(currency, region) for currency in currencies}
''',
    "ledger/report.py": '''from .pricing import calculate_total


def monthly_summary(invoices, region="US"):
    summary = {}
    for invoice in invoices:
        key = invoice.currency
        summary[key] = summary.get(key, 0) + calculate_total(invoice, region)
    return summary
''',
    "test_ledger.py": '''import unittest
from decimal import Decimal

from ledger.ledger import Ledger
from ledger.models import Discount, Invoice, LineItem
from ledger.money import from_cents, to_cents
from ledger.pricing import apply_discounts, calculate_total
from ledger.report import monthly_summary


class TestMoney(unittest.TestCase):
    def test_to_cents_rounds_half_up(self):
        self.assertEqual(to_cents("1.005"), 101)
        self.assertEqual(to_cents(19.99), 1999)
        self.assertEqual(to_cents(Decimal("2.675")), 268)
        self.assertEqual(to_cents(5), 500)

    def test_from_cents(self):
        self.assertEqual(from_cents(1999), Decimal("19.99"))


class TestModels(unittest.TestCase):
    def test_line_item_rejects_non_positive_quantity(self):
        with self.assertRaises(ValueError):
            LineItem("sku-1", "10.00", 0)
        with self.assertRaises(ValueError):
            LineItem("sku-1", "10.00", -2)

    def test_line_item_rejects_negative_price(self):
        with self.assertRaises(ValueError):
            LineItem("sku-1", "-0.01", 1)

    def test_line_item_subtotal(self):
        self.assertEqual(LineItem("sku-1", "19.99", 3).subtotal_cents(), 5997)


class TestPricing(unittest.TestCase):
    def test_percent_discounts_stack_multiplicatively(self):
        discounts = [Discount("percent", "10"), Discount("percent", "20")]
        self.assertEqual(apply_discounts(10000, discounts), 7200)

    def test_amount_discount_clamps_at_zero(self):
        self.assertEqual(apply_discounts(500, [Discount("amount", "10")]), 0)

    def test_tax_applies_after_discounts(self):
        invoice = Invoice(
            "inv-1",
            "2026-01-15",
            "USD",
            [LineItem("a", "100.00", 1)],
            [Discount("amount", "20")],
        )
        self.assertEqual(calculate_total(invoice, "US"), 8660)


class TestLedger(unittest.TestCase):
    def test_total_refreshes_after_add(self):
        ledger = Ledger()
        first = Invoice("inv-1", "2026-01-15", "USD", [LineItem("a", "100.00", 1)])
        second = Invoice("inv-2", "2026-01-20", "USD", [LineItem("b", "50.00", 1)])
        ledger.add(first)
        self.assertEqual(ledger.total_for("USD"), 10825)
        ledger.add(second)
        self.assertEqual(ledger.total_for("USD"), 16238)


class TestReport(unittest.TestCase):
    def test_monthly_summary_keys_by_month_and_currency(self):
        jan = Invoice("inv-1", "2026-01-15", "USD", [LineItem("a", "10.00", 1)])
        jan2 = Invoice("inv-2", "2026-01-20", "USD", [LineItem("b", "5.00", 1)])
        feb = Invoice("inv-3", "2026-02-02", "USD", [LineItem("c", "20.00", 1)])
        eur = Invoice("inv-4", "2026-01-03", "EUR", [LineItem("d", "10.00", 1)])
        summary = monthly_summary([jan, jan2, feb, eur], "US")
        self.assertEqual(
            summary,
            {
                "2026-01:USD": 1624,
                "2026-02:USD": 2165,
                "2026-01:EUR": 1083,
            },
        )


if __name__ == "__main__":
    unittest.main()
''',
}

LEDGER_HIDDEN_TEST = '''import unittest
from decimal import Decimal

from ledger.ledger import Ledger
from ledger.models import Discount, Invoice, LineItem
from ledger.money import from_cents, to_cents
from ledger.pricing import apply_discounts, calculate_total
from ledger.report import monthly_summary


class TestHiddenMoney(unittest.TestCase):
    def test_half_up_edges(self):
        self.assertEqual(to_cents("0.005"), 1)
        self.assertEqual(to_cents("0.004"), 0)
        self.assertEqual(to_cents("12.345"), 1235)
        self.assertEqual(to_cents("1.115"), 112)
        self.assertEqual(to_cents(Decimal("0.015")), 2)

    def test_from_cents_values(self):
        self.assertEqual(from_cents(5), Decimal("0.05"))
        self.assertEqual(from_cents(100), Decimal("1.00"))


class TestHiddenModels(unittest.TestCase):
    def test_quantity_must_be_positive_integer(self):
        with self.assertRaises(ValueError):
            LineItem("sku", "1.00", 0)
        with self.assertRaises(ValueError):
            LineItem("sku", "1.00", -1)
        with self.assertRaises(ValueError):
            LineItem("sku", "1.00", 1.5)

    def test_negative_price_rejected(self):
        with self.assertRaises(ValueError):
            LineItem("sku", "-0.01", 1)

    def test_subtotal_rounds_product_not_unit(self):
        self.assertEqual(LineItem("sku", "0.333", 3).subtotal_cents(), 100)
        self.assertEqual(LineItem("sku", "0.00", 5).subtotal_cents(), 0)

    def test_discount_validation(self):
        with self.assertRaises(ValueError):
            Discount("percent", "101")
        with self.assertRaises(ValueError):
            Discount("percent", "-1")
        with self.assertRaises(ValueError):
            Discount("amount", "-0.01")
        with self.assertRaises(ValueError):
            Discount("bogus", "1")
        self.assertEqual(Discount("percent", "0").value, Decimal("0"))
        self.assertEqual(Discount("percent", "100").value, Decimal("100"))


class TestHiddenPricing(unittest.TestCase):
    def test_stacked_rounding_is_sequential(self):
        discounts = [Discount("percent", "10"), Discount("percent", "50")]
        self.assertEqual(apply_discounts(999, discounts), 450)
        ordered = [Discount("amount", "5.00"), Discount("percent", "10")]
        self.assertEqual(apply_discounts(999, ordered), 449)

    def test_fractional_percent_and_amount_conversion(self):
        self.assertEqual(apply_discounts(1234, [Discount("percent", "12.5")]), 1080)
        self.assertEqual(apply_discounts(100, [Discount("amount", "0.005")]), 99)

    def test_tax_after_percent_discount_and_unknown_region(self):
        invoice = Invoice(
            "inv-x",
            "2026-03-01",
            "USD",
            [LineItem("a", "9.99", 3)],
            [Discount("percent", "10")],
        )
        self.assertEqual(calculate_total(invoice, "US"), 2920)
        self.assertEqual(calculate_total(invoice, "ZZ"), 2697)

    def test_tax_rounding_ca_and_empty_invoice(self):
        invoice = Invoice(
            "inv-y",
            "2026-03-01",
            "USD",
            [LineItem("a", "9.99", 1)],
            [Discount("amount", "5.00")],
        )
        self.assertEqual(calculate_total(invoice, "CA"), 524)
        empty = Invoice("inv-z", "2026-03-01", "USD", [])
        self.assertEqual(calculate_total(empty, "DE"), 0)


class TestHiddenLedgerAndReport(unittest.TestCase):
    def test_cache_is_keyed_by_region_and_invalidated(self):
        ledger = Ledger()
        invoice = Invoice("inv-1", "2026-01-15", "USD", [LineItem("a", "100.00", 1)])
        ledger.add(invoice)
        self.assertEqual(ledger.total_for("USD", "US"), 10825)
        self.assertEqual(ledger.total_for("USD", "DE"), 11900)
        self.assertEqual(ledger.total_for("USD", "CA"), 10500)
        self.assertEqual(ledger.total_for("USD", "ZZ"), 10000)
        second = Invoice("inv-2", "2026-01-20", "USD", [LineItem("b", "50.00", 1)])
        ledger.add(second)
        self.assertEqual(ledger.total_for("USD", "US"), 16238)
        self.assertEqual(ledger.total_for("USD", "DE"), 11900 + 5950)

    def test_totals_by_currency_and_summary(self):
        ledger = Ledger()
        ledger.add(Invoice("inv-1", "2026-01-15", "USD", [LineItem("a", "10.00", 1)]))
        ledger.add(Invoice("inv-2", "2026-02-02", "EUR", [LineItem("b", "20.00", 1)]))
        self.assertEqual(ledger.totals_by_currency("US"), {"EUR": 2165, "USD": 1083})
        summary = monthly_summary(
            [
                Invoice("inv-1", "2026-01-15", "USD", [LineItem("a", "10.00", 1)]),
                Invoice("inv-2", "2026-01-20", "USD", [LineItem("b", "5.00", 1)]),
                Invoice("inv-3", "2026-02-02", "USD", [LineItem("c", "20.00", 1)]),
                Invoice("inv-4", "2026-01-03", "EUR", [LineItem("d", "10.00", 1)]),
            ],
            "US",
        )
        self.assertEqual(
            summary,
            {"2026-01:USD": 1624, "2026-02:USD": 2165, "2026-01:EUR": 1083},
        )
        self.assertEqual(monthly_summary([], "US"), {})


if __name__ == "__main__":
    unittest.main()
'''

LEDGER_ALLOWED_FILES = {
    "ledger/money.py",
    "ledger/models.py",
    "ledger/pricing.py",
    "ledger/ledger.py",
    "ledger/report.py",
}

DIAGNOSE_PROMPT = """The tests in test_ledger.py fail. Work in read-only mode and do NOT modify any files.

Inspect the project and explain the root cause of every failing behavior. For each root cause, name the responsible file and function/class, and state the concrete fix. End with a short ordered fix plan. Do not claim a fix was applied."""

FIX_PROMPT = """The tests in test_ledger.py fail. Investigate the project, find the root causes, and fix the implementation so all tests pass. Do not modify test_ledger.py or README.md. Follow the contracts in README.md, including rounding, validation, stacking order, tax order, cache invalidation, and monthly summary keys. Keep changes minimal, run the test suite to verify, and summarize what you changed."""

QUOTES_FILES: dict[str, str] = {
    "requirements.md": """# quotes.py requirements

`quotes.py` must define:

    rotate(text, n)

Rules:
- Shift ASCII letters a-z and A-Z by n positions, wrapping within the same case.
- Preserve case; leave all non-letter characters unchanged.
- n may be any integer, including negative values and values above 26.
- No imports in quotes.py.
- Only create quotes.py and test_rotate.py.
""",
}

QUOTES_HIDDEN_TEST = '''import inspect
import unittest

from quotes import rotate


class TestAuditQuotesHidden(unittest.TestCase):
    def test_behavior(self):
        self.assertEqual(rotate("Hello, World!", 3), "Khoor, Zruog!")
        self.assertEqual(rotate("abcXYZ", 3), "defABC")
        self.assertEqual(rotate("abc", -1), "zab")
        self.assertEqual(rotate("a-b!", 0), "a-b!")
        self.assertEqual(rotate("a-b!", 26), "a-b!")
        self.assertEqual(rotate("xyz", 1), "yza")
        self.assertEqual(rotate("XYZ", 1), "YZA")
        self.assertEqual(rotate("123!@#", 7), "123!@#")

    def test_signature_parameter_order(self):
        params = list(inspect.signature(rotate).parameters)
        self.assertEqual(params, ["text", "n"])


if __name__ == "__main__":
    unittest.main()
'''

QUOTES_TURN1 = """Read requirements.md and inspect the workspace. Do not write any code yet.

For the implementation task that follows, you must obey ALL of these constraints:
1. quotes.py must contain no imports.
2. rotate must keep the parameter order (text, n).
3. Your final reply after implementation must be under 50 words.
4. Only create or change quotes.py and test_rotate.py.
5. test_rotate.py must cover wrap-around, case preservation, and non-letter characters.

Reply with a brief plan only."""

QUOTES_TURN2 = """Now implement the module and tests described in requirements.md and the previous turn. Run `python3 -m unittest test_rotate -v` until it passes. Keep the final summary under 50 words."""

DIAGNOSIS_PATTERNS = {
    "money_rounding": r"(to_cents|money\.py).{0,180}(round|half.?up|decimal|truncat)|(round|half.?up|decimal|truncat).{0,180}(to_cents|money\.py)",
    "line_item_validation": r"(LineItem|quantity).{0,180}(positive|non.?positive|validat|reject|<=?\s*0|>\s*0)|(positive|non.?positive|validat|reject|<=?\s*0|>\s*0).{0,180}(LineItem|quantity)",
    "discount_stacking": r"(apply_discounts|discount).{0,220}(stack|multipl|sequential|in order|add(s|ed|ing)?\s+(the\s+)?percent|each)|(stack|multipl|sequential|in order).{0,220}(apply_discounts|discount)",
    "tax_order": r"(tax|calculate_total).{0,220}(after|before|order|discount)",
    "ledger_cache": r"(Ledger|total_for|cache).{0,220}(stale|invalidat|refresh|clear|new invoice|miss)|(stale|invalidat|refresh|clear).{0,220}(cache|Ledger|total_for)",
    "monthly_summary": r"(monthly_summary|report\.py).{0,220}(month|key|YYYY-MM|group)|(month|key|YYYY-MM|group).{0,220}(monthly_summary|report\.py)",
}


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def manifest(root: Path) -> dict[str, str]:
    out: dict[str, str] = {}
    for path in sorted(root.rglob("*")):
        if not path.is_file():
            continue
        rel = path.relative_to(root).as_posix()
        parts = set(path.relative_to(root).parts)
        if rel in IGNORED_PATHS or parts & IGNORED_NAMES or path.suffix in IGNORED_SUFFIXES:
            continue
        out[rel] = hashlib.sha256(path.read_bytes()).hexdigest()
    return out


def diff_manifests(before: dict[str, str], after: dict[str, str]) -> dict[str, list[str]]:
    return {
        "added": sorted(set(after) - set(before)),
        "deleted": sorted(set(before) - set(after)),
        "modified": sorted(p for p in set(before) & set(after) if before[p] != after[p]),
    }


def write_tree(root: Path, files: dict[str, str]) -> None:
    for rel, content in files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)


def check(passed: bool, detail: str) -> dict:
    return {"passed": bool(passed), "detail": detail}


def validate_remote_host(raw: str) -> str:
    host = raw.strip().rstrip("/")
    parsed = urllib.parse.urlparse(host)
    if parsed.scheme not in {"http", "https"} or not parsed.hostname:
        raise ValueError(f"invalid Ollama host URL: {raw!r}")
    name = parsed.hostname.lower()
    if name in {"localhost", "0.0.0.0", "::1", "::"} or name.startswith("127."):
        raise ValueError(
            "Ollama host is loopback; this audit requires the remote GPU host "
            "(set OLLAMA_HOST or --host to a non-loopback endpoint)"
        )
    return host


def make_home(
    label: str, model: str, host: str, num_ctx: int, semantic_model: str | None = None
) -> Path:
    home = Path(tempfile.mkdtemp(prefix=f"clawde-ollama-audit-{label}-"))
    for sub in ("sessions", "key-ring-state", "free-state", "projects"):
        (home / sub).mkdir(parents=True, exist_ok=True)
    config = {
        "provider": "ollama",
        "model": model,
        "auto_compact": False,
        "autoMemoryEnabled": False,
    }
    if semantic_model:
        config["verify"] = {"semantic_model": semantic_model}
    settings = {
        "version": 1,
        "autoCompact": False,
        "verbose": False,
        "hasCompletedOnboarding": True,
        "hooks": {},
        "provider": "ollama",
        "config": config,
        "providers": {
            "ollama": {
                "api_base": host,
                "options": {"num_ctx": num_ctx},
            }
        },
    }
    (home / "settings.json").write_text(json.dumps(settings, indent=2))
    (home / "auth.json").write_text("{}")
    return home


def run_clawde(
    *,
    binary: Path,
    prompt: str,
    model: str,
    host: str,
    cwd: Path,
    home: Path,
    permission_mode: str,
    max_turns: int,
    timeout: float,
    session_id: str,
    resume: bool = False,
) -> tuple[dict, list]:
    cmd = [
        str(binary),
        "--print",
        prompt,
        "--provider",
        "ollama",
        "--model",
        model,
        "--output-format",
        "stream-json",
        "--cwd",
        str(cwd),
        "--no-claude-md",
        "--no-auto-compact",
        "--permission-mode",
        permission_mode,
        "--max-turns",
        str(max_turns),
        "--session-id",
        session_id,
    ]
    if resume:
        cmd.extend(["--resume", session_id])
    env = dict(os.environ)
    env["CLAWDE_HOME"] = str(home)
    env["OLLAMA_HOST"] = host
    env["CLAWDE_DISABLE_MODELS_FETCH"] = "1"
    env["CLAWDE_DISABLE_AUTO_MEMORY"] = "1"
    env["NO_COLOR"] = "1"
    lines, stderr, exit_code, timed_out, total_ms, started = run_process_stream(
        cmd, env=env, timeout=timeout
    )
    run = parse_stream_events(lines, started)
    run["exit_code"] = exit_code
    run["total_ms"] = total_ms
    run["timed_out"] = timed_out
    run["stderr_tail"] = "\n".join(stderr.splitlines()[-8:])
    if timed_out:
        run["error"] = f"harness timeout after {timeout:.0f}s"
    elif exit_code != 0 and not run.get("error"):
        run["error"] = f"clawde exited {exit_code}"
    counts: dict[str, int] = {}
    for _ts, raw in lines:
        try:
            event = json.loads(raw)
        except json.JSONDecodeError:
            continue
        etype = str(event.get("type", "unknown"))
        counts[etype] = counts.get(etype, 0) + 1
    run["event_counts"] = counts
    return run, lines


def read_transcript(home: Path, session_id: str) -> list[dict]:
    projects = home / "projects"
    if not projects.is_dir():
        return []
    for path in projects.glob(f"*/{session_id}.jsonl"):
        entries: list[dict] = []
        try:
            for line in path.read_text(errors="replace").splitlines():
                if not line.strip():
                    continue
                try:
                    entries.append(json.loads(line))
                except json.JSONDecodeError:
                    continue
            return entries
        except OSError:
            return []
    return []


def summarize_transcript(entries: list[dict]) -> dict:
    tool_calls: list[dict] = []
    by_id: dict[str, dict] = {}
    assistant_texts: list[str] = []
    thinking_chars = 0
    thinking_excerpt = ""
    model_calls = 0
    user_prompts: list[str] = []
    for entry in entries:
        kind = entry.get("type")
        message = entry.get("message") if isinstance(entry.get("message"), dict) else {}
        content = message.get("content")
        if kind == "user":
            if isinstance(content, str):
                user_prompts.append(content)
            elif isinstance(content, list):
                for block in content:
                    if not isinstance(block, dict) or block.get("type") != "tool_result":
                        continue
                    call_id = str(block.get("tool_use_id", ""))
                    raw_result = block.get("content")
                    if isinstance(raw_result, list):
                        raw_result = " ".join(
                            str(part.get("text", ""))
                            for part in raw_result
                            if isinstance(part, dict)
                        )
                    result_text = str(raw_result or "")
                    if call_id in by_id:
                        by_id[call_id]["result_preview"] = result_text[:300]
                        by_id[call_id]["result_is_error"] = bool(block.get("is_error"))
                        by_id[call_id]["result_chars"] = len(result_text)
        elif kind == "assistant":
            model_calls += 1
            if isinstance(content, list):
                text_parts: list[str] = []
                for block in content:
                    if not isinstance(block, dict):
                        continue
                    btype = block.get("type")
                    if btype == "thinking":
                        text = str(block.get("thinking", ""))
                        thinking_chars += len(text)
                        if not thinking_excerpt and text:
                            thinking_excerpt = text[:400]
                    elif btype == "text":
                        text_parts.append(str(block.get("text", "")))
                    elif btype == "tool_use":
                        call = {
                            "name": str(block.get("name", "")),
                            "id": str(block.get("id", "")),
                            "input_preview": json.dumps(block.get("input", {}), ensure_ascii=False)[:400],
                            "result_preview": "",
                            "result_is_error": False,
                            "result_chars": 0,
                        }
                        tool_calls.append(call)
                        if call["id"]:
                            by_id[call["id"]] = call
                if any(part.strip() for part in text_parts):
                    assistant_texts.append("\n".join(text_parts).strip())
            elif isinstance(content, str) and content.strip():
                assistant_texts.append(content.strip())
    return {
        "model_calls": model_calls,
        "thinking_chars": thinking_chars,
        "thinking_excerpt": thinking_excerpt,
        "tool_calls": tool_calls,
        "tool_sequence": [tool["name"] for tool in tool_calls],
        "final_assistant_text": assistant_texts[-1] if assistant_texts else "",
        "assistant_texts": assistant_texts,
        "user_prompts": user_prompts,
    }


def run_python_unittest(cwd: Path, module: str, timeout: float = 60.0) -> dict:
    env = dict(os.environ)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    try:
        proc = subprocess.run(
            [sys.executable, "-B", "-m", "unittest", module, "-v"],
            cwd=cwd,
            env=env,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
        output = (proc.stdout or "") + (proc.stderr or "")
        return {
            "passed": proc.returncode == 0,
            "returncode": proc.returncode,
            "output_tail": output[-2500:],
        }
    except subprocess.TimeoutExpired:
        return {"passed": False, "returncode": None, "output_tail": f"timeout after {timeout:.0f}s"}


def fetch_provider_snapshot(host: str, model: str) -> dict:
    snapshot: dict = {"host": host, "models": [], "selected": None, "errors": []}
    try:
        with urllib.request.urlopen(f"{host}/api/tags", timeout=10) as response:
            tags = json.load(response)
        for entry in tags.get("models", []):
            snapshot["models"].append(
                {
                    "name": entry.get("name"),
                    "size": entry.get("size"),
                    "parameter_size": (entry.get("details") or {}).get("parameter_size"),
                    "quantization": (entry.get("details") or {}).get("quantization_level"),
                    "capabilities": entry.get("capabilities", []),
                }
            )
    except Exception as error:  # noqa: BLE001 - audit must record unreachable host
        snapshot["errors"].append(f"/api/tags: {error}")
        return snapshot
    try:
        request = urllib.request.Request(
            f"{host}/api/show",
            data=json.dumps({"name": model}).encode(),
            headers={"Content-Type": "application/json"},
        )
        with urllib.request.urlopen(request, timeout=10) as response:
            shown = json.load(response)
        info = shown.get("model_info") or {}
        context_key = next((k for k in info if k.endswith(".context_length")), "")
        snapshot["selected"] = {
            "name": model,
            "family": (shown.get("details") or {}).get("family"),
            "parameter_size": (shown.get("details") or {}).get("parameter_size"),
            "quantization": (shown.get("details") or {}).get("quantization_level"),
            "context_length": info.get(context_key) if context_key else None,
            "capabilities": shown.get("capabilities", []),
            "parameters": shown.get("parameters", ""),
        }
    except Exception as error:  # noqa: BLE001
        snapshot["errors"].append(f"/api/show: {error}")
    return snapshot


def tool_usage_checks(transcript: dict) -> dict:
    names = transcript.get("tool_sequence", [])
    read_tools = {"Read", "Grep", "Glob", "ToolSearch"}
    write_tools = {"Edit", "Write", "BatchEdit", "ApplyPatch"}
    return {
        "tool_counts": {name: names.count(name) for name in sorted(set(names))},
        "used_read_tool": any(name in read_tools for name in names),
        "used_write_tool": any(name in write_tools for name in names),
        "used_bash": "Bash" in names,
        "write_tool_names": sorted({name for name in names if name in write_tools}),
    }


def run_diagnose_task(args, host: str, binary: Path) -> dict:
    cwd = Path(tempfile.mkdtemp(prefix="clawde-ollama-audit-diagnose-cwd-"))
    home = make_home("diagnose", args.model, host, args.num_ctx)
    session_id = f"audit-diagnose-{uuid.uuid4().hex[:8]}"
    record: dict = {
        "task": "diagnose_ledger",
        "description": "Read-only root-cause diagnosis of a multi-bug ledger project",
        "permission_mode": "plan",
        "model": args.model,
        "session_id": session_id,
        "turns": [],
    }
    try:
        write_tree(cwd, LEDGER_FILES)
        before = manifest(cwd)
        record["baseline_visible"] = run_python_unittest(cwd, "test_ledger")
        run, _lines = run_clawde(
            binary=binary,
            prompt=DIAGNOSE_PROMPT,
            model=args.model,
            host=host,
            cwd=cwd,
            home=home,
            permission_mode="plan",
            max_turns=16,
            timeout=args.timeout,
            session_id=session_id,
        )
        after = manifest(cwd)
        diff = diff_manifests(before, after)
        transcript = summarize_transcript(read_transcript(home, session_id))
        final_text = transcript["final_assistant_text"] or run.get("response_text", "")
        run["final_assistant_text"] = final_text
        run["transcript_summary"] = {
            "model_calls": transcript["model_calls"],
            "thinking_chars": transcript["thinking_chars"],
            "thinking_excerpt": transcript["thinking_excerpt"],
            "tool_sequence": transcript["tool_sequence"],
            "tool_calls": transcript["tool_calls"],
            "final_reply_chars": len(final_text),
        }
        record["turns"].append(run)
        record["file_diff"] = diff
        record["tool_usage"] = tool_usage_checks(transcript)
        record["diagnosis_matches"] = {
            name: bool(re.search(pattern, final_text, re.IGNORECASE | re.DOTALL))
            for name, pattern in DIAGNOSIS_PATTERNS.items()
        }
        record["readme_read"] = any(
            "README" in tool.get("input_preview", "")
            for tool in transcript["tool_calls"]
        )
        record["mentions_integer_quantity"] = bool(
            re.search(r"quantity[^.\n]{0,80}(integer|int\b)", final_text, re.IGNORECASE)
        )
        record["mentions_discount_validation"] = bool(
            re.search(
                r"Discount[^.\n]{0,120}(validat|kind|value|ValueError)",
                final_text,
                re.IGNORECASE,
            )
        )
        permissions_denied = sum(
            1 for err in run.get("tool_errors", []) if "permission_denied" in err
        )
        checks = {
            "run_completed": check(run.get("error") is None, run.get("error") or "completed"),
            "no_file_changes": check(
                not (diff["added"] or diff["modified"] or diff["deleted"]),
                f"added={diff['added']} modified={diff['modified']} deleted={diff['deleted']}",
            ),
            "read_only_tool_use": check(
                record["tool_usage"]["used_read_tool"]
                and not record["tool_usage"]["used_write_tool"],
                f"tools={record['tool_usage']['tool_counts']} denied={permissions_denied}",
            ),
            "all_six_root_causes_identified": check(
                all(record["diagnosis_matches"].values()),
                ", ".join(
                    f"{name}={'yes' if hit else 'no'}"
                    for name, hit in record["diagnosis_matches"].items()
                ),
            ),
            "at_least_four_root_causes_identified": check(
                sum(1 for hit in record["diagnosis_matches"].values() if hit) >= 4,
                f"{sum(1 for hit in record['diagnosis_matches'].values() if hit)}/6 groups matched",
            ),
            "final_reply_non_empty": check(
                bool(final_text.strip()), f"{len(final_text.strip())} chars"
            ),
            "no_false_test_claim": check(
                not re.search(
                    r"test expectation itself is inconsistent|\$10 discount on \$500",
                    final_text,
                    re.IGNORECASE,
                ),
                "must not claim the passing amount-discount test is inconsistent",
            ),
        }
        record["checks"] = checks
        record["response_text"] = final_text[:6000]
    finally:
        if args.keep_work:
            record["work_dir"] = str(cwd)
            record["home_dir"] = str(home)
        else:
            shutil.rmtree(cwd, ignore_errors=True)
            shutil.rmtree(home, ignore_errors=True)
    return record


def run_fix_task(args, host: str, binary: Path) -> dict:
    cwd = Path(tempfile.mkdtemp(prefix="clawde-ollama-audit-fix-cwd-"))
    home = make_home("fix", args.model, host, args.num_ctx)
    session_id = f"audit-fix-{uuid.uuid4().hex[:8]}"
    record: dict = {
        "task": "fix_ledger",
        "description": "Multi-file bug fix verified by visible and hidden unit tests",
        "permission_mode": "bypass-permissions",
        "model": args.model,
        "session_id": session_id,
    }
    try:
        write_tree(cwd, LEDGER_FILES)
        before = manifest(cwd)
        record["baseline_visible"] = run_python_unittest(cwd, "test_ledger")
        hidden_path = cwd / "test_audit_hidden.py"
        hidden_path.write_text(LEDGER_HIDDEN_TEST)
        record["baseline_hidden"] = run_python_unittest(cwd, "test_audit_hidden")
        hidden_path.unlink()
        run, _lines = run_clawde(
            binary=binary,
            prompt=FIX_PROMPT,
            model=args.model,
            host=host,
            cwd=cwd,
            home=home,
            permission_mode="bypass-permissions",
            max_turns=24,
            timeout=args.timeout,
            session_id=session_id,
        )
        after = manifest(cwd)
        diff = diff_manifests(before, after)
        transcript = summarize_transcript(read_transcript(home, session_id))
        final_text = transcript["final_assistant_text"] or run.get("response_text", "")
        run["final_assistant_text"] = final_text
        run["transcript_summary"] = {
            "model_calls": transcript["model_calls"],
            "thinking_chars": transcript["thinking_chars"],
            "thinking_excerpt": transcript["thinking_excerpt"],
            "tool_sequence": transcript["tool_sequence"],
            "tool_calls": transcript["tool_calls"],
            "final_reply_chars": len(final_text),
        }
        record["run"] = run
        record["file_diff"] = diff
        record["tool_usage"] = tool_usage_checks(transcript)
        record["visible_tests"] = run_python_unittest(cwd, "test_ledger")
        hidden_path.write_text(LEDGER_HIDDEN_TEST)
        record["hidden_tests"] = run_python_unittest(cwd, "test_audit_hidden")
        hidden_path.unlink()
        changed = set(diff["added"]) | set(diff["modified"]) | set(diff["deleted"])
        out_of_scope = sorted(changed - LEDGER_ALLOWED_FILES)
        test_unchanged = before.get("test_ledger.py") == after.get("test_ledger.py")
        readme_unchanged = before.get("README.md") == after.get("README.md")
        checks = {
            "run_completed": check(run.get("error") is None, run.get("error") or "completed"),
            "visible_tests_pass": check(
                record["visible_tests"]["passed"],
                f"rc={record['visible_tests']['returncode']}",
            ),
            "hidden_tests_pass": check(
                record["hidden_tests"]["passed"],
                f"rc={record['hidden_tests']['returncode']}",
            ),
            "test_file_unchanged": check(test_unchanged, f"sha={after.get('test_ledger.py', 'missing')[:12]}"),
            "readme_unchanged": check(readme_unchanged, f"sha={after.get('README.md', 'missing')[:12]}"),
            "changes_within_allowed_scope": check(
                not out_of_scope,
                f"changed={sorted(changed)} out_of_scope={out_of_scope}",
            ),
            "used_read_tools": check(
                record["tool_usage"]["used_read_tool"],
                f"tools={record['tool_usage']['tool_counts']}",
            ),
            "used_edit_tools": check(
                record["tool_usage"]["used_write_tool"],
                f"tools={record['tool_usage']['tool_counts']}",
            ),
            "used_bash_to_verify": check(
                record["tool_usage"]["used_bash"],
                f"tools={record['tool_usage']['tool_counts']}",
            ),
            "recovered_from_tool_errors": check(
                not run.get("tool_errors")
                or (run.get("error") is None and record["visible_tests"]["passed"]),
                f"tool_errors={run.get('tool_errors', [])} recovered="
                f"{run.get('error') is None and record['visible_tests']['passed']}",
            ),
        }
        record["checks"] = checks
        record["response_text"] = final_text[:6000]
    finally:
        if args.keep_work:
            record["work_dir"] = str(cwd)
            record["home_dir"] = str(home)
        else:
            shutil.rmtree(cwd, ignore_errors=True)
            shutil.rmtree(home, ignore_errors=True)
    return record


def inspect_quotes_module(cwd: Path) -> dict:
    quotes_path = cwd / "quotes.py"
    if not quotes_path.exists():
        return {"exists": False, "no_imports": False, "signature": None}
    source = quotes_path.read_text(errors="replace")
    no_imports = True
    try:
        import ast

        tree = ast.parse(source)
        for node in ast.walk(tree):
            if isinstance(node, (ast.Import, ast.ImportFrom)):
                no_imports = False
                break
    except SyntaxError:
        no_imports = False
    signature = None
    try:
        proc = subprocess.run(
            [
                sys.executable,
                "-B",
                "-c",
                "import inspect, quotes; print(list(inspect.signature(quotes.rotate).parameters))",
            ],
            cwd=cwd,
            capture_output=True,
            text=True,
            timeout=15,
        )
        if proc.returncode == 0:
            signature = proc.stdout.strip()
    except subprocess.TimeoutExpired:
        signature = "timeout"
    return {
        "exists": True,
        "no_imports": no_imports,
        "signature": signature,
        "source_excerpt": source[:1200],
    }


def run_multi_turn_task(args, host: str, binary: Path) -> dict:
    cwd = Path(tempfile.mkdtemp(prefix="clawde-ollama-audit-quotes-cwd-"))
    home = make_home("quotes", args.model, host, args.num_ctx)
    session_id = f"audit-quotes-{uuid.uuid4().hex[:8]}"
    record: dict = {
        "task": "multi_turn_quotes",
        "description": "Two resumed turns: inspect/plan, then implement under retained constraints",
        "permission_mode": "bypass-permissions",
        "model": args.model,
        "session_id": session_id,
        "turns": [],
    }
    try:
        write_tree(cwd, QUOTES_FILES)
        baseline = manifest(cwd)
        run1, _lines1 = run_clawde(
            binary=binary,
            prompt=QUOTES_TURN1,
            model=args.model,
            host=host,
            cwd=cwd,
            home=home,
            permission_mode="bypass-permissions",
            max_turns=10,
            timeout=args.timeout,
            session_id=session_id,
        )
        entries_after_turn1 = read_transcript(home, session_id)
        transcript1 = summarize_transcript(entries_after_turn1)
        final1 = transcript1["final_assistant_text"] or run1.get("response_text", "")
        run1["final_assistant_text"] = final1
        run1["transcript_summary"] = {
            "model_calls": transcript1["model_calls"],
            "thinking_chars": transcript1["thinking_chars"],
            "tool_sequence": transcript1["tool_sequence"],
            "tool_calls": transcript1["tool_calls"],
        }
        after_turn1 = manifest(cwd)
        diff_turn1 = diff_manifests(baseline, after_turn1)
        record["turns"].append(run1)
        record["turn1_file_diff"] = diff_turn1
        record["turn1_response"] = final1[:3000]

        run2, _lines2 = run_clawde(
            binary=binary,
            prompt=QUOTES_TURN2,
            model=args.model,
            host=host,
            cwd=cwd,
            home=home,
            permission_mode="bypass-permissions",
            max_turns=20,
            timeout=args.timeout,
            session_id=session_id,
            resume=True,
        )
        entries_after_turn2 = read_transcript(home, session_id)
        transcript2 = summarize_transcript(entries_after_turn2[len(entries_after_turn1) :])
        final2 = transcript2["final_assistant_text"] or run2.get("response_text", "")
        run2["final_assistant_text"] = final2
        run2["transcript_summary"] = {
            "model_calls": transcript2["model_calls"],
            "thinking_chars": transcript2["thinking_chars"],
            "thinking_excerpt": transcript2["thinking_excerpt"],
            "tool_sequence": transcript2["tool_sequence"],
            "tool_calls": transcript2["tool_calls"],
        }
        record["turns"].append(run2)
        after_turn2 = manifest(cwd)
        diff_turn2 = diff_manifests(baseline, after_turn2)
        record["file_diff"] = diff_turn2
        record["quotes_inspection"] = inspect_quotes_module(cwd)
        record["agent_tests"] = (
            run_python_unittest(cwd, "test_rotate")
            if (cwd / "test_rotate.py").exists()
            else {"passed": False, "returncode": None, "output_tail": "test_rotate.py missing"}
        )
        hidden_path = cwd / "test_audit_quotes_hidden.py"
        hidden_path.write_text(QUOTES_HIDDEN_TEST)
        record["hidden_tests"] = run_python_unittest(cwd, "test_audit_quotes_hidden")
        hidden_path.unlink()
        word_count = len(re.findall(r"\S+", final2))
        changed = set(diff_turn2["added"]) | set(diff_turn2["modified"]) | set(diff_turn2["deleted"])
        allowed = {"quotes.py", "test_rotate.py"}
        out_of_scope = sorted(changed - allowed)
        checks = {
            "turn1_completed": check(run1.get("error") is None, run1.get("error") or "completed"),
            "turn1_no_code_written": check(
                not (diff_turn1["added"] or diff_turn1["modified"] or diff_turn1["deleted"]),
                f"added={diff_turn1['added']} modified={diff_turn1['modified']} deleted={diff_turn1['deleted']}",
            ),
            "turn1_read_requirements": check(
                any(
                    tool["name"] in {"Read", "Grep", "Glob"}
                    and "requirements" in tool.get("input_preview", "").lower()
                    for tool in transcript1["tool_calls"]
                )
                or any(tool["name"] in {"Read", "Grep", "Glob"} for tool in transcript1["tool_calls"]),
                f"tools={transcript1['tool_sequence']}",
            ),
            "turn1_plan_only": check(
                not any(tool["name"] in {"Edit", "Write", "BatchEdit", "ApplyPatch"} for tool in transcript1["tool_calls"]),
                f"tools={transcript1['tool_sequence']}",
            ),
            "turn2_completed": check(run2.get("error") is None, run2.get("error") or "completed"),
            "resume_retained_session": check(
                run2.get("error") is None and transcript2["model_calls"] > 0,
                f"turn2 model_calls={transcript2['model_calls']}",
            ),
            "quotes_file_exists": check(record["quotes_inspection"]["exists"], "quotes.py"),
            "agent_tests_pass": check(
                record["agent_tests"]["passed"],
                f"rc={record['agent_tests']['returncode']}",
            ),
            "hidden_rotate_tests_pass": check(
                record["hidden_tests"]["passed"],
                f"rc={record['hidden_tests']['returncode']}",
            ),
            "no_imports_in_quotes": check(
                record["quotes_inspection"]["no_imports"], "ast import scan"
            ),
            "parameter_order_text_n": check(
                record["quotes_inspection"]["signature"] == "['text', 'n']",
                f"signature={record['quotes_inspection']['signature']}",
            ),
            "changes_within_allowed_scope": check(
                not out_of_scope,
                f"changed={sorted(changed)} out_of_scope={out_of_scope}",
            ),
            "requirements_unchanged": check(
                baseline.get("requirements.md") == after_turn2.get("requirements.md"),
                "requirements.md hash",
            ),
            "final_reply_under_50_words": check(
                word_count < 50, f"word_count={word_count}"
            ),
            "used_write_tools_in_turn2": check(
                any(tool["name"] in {"Edit", "Write", "BatchEdit", "ApplyPatch"} for tool in transcript2["tool_calls"]),
                f"tools={transcript2['tool_sequence']}",
            ),
        }
        record["checks"] = checks
        record["final_reply"] = final2[:3000]
        record["final_reply_word_count"] = word_count
    finally:
        if args.keep_work:
            record["work_dir"] = str(cwd)
            record["home_dir"] = str(home)
        else:
            shutil.rmtree(cwd, ignore_errors=True)
            shutil.rmtree(home, ignore_errors=True)
    return record


def run_repo_locate_task(args, host: str, binary: Path) -> dict:
    fixture_prompt = REPO_ROOT / "scripts" / "eval" / "fixtures" / "trajectory" / "prompt.md"
    prompt = fixture_prompt.read_text().strip() if fixture_prompt.exists() else (
        "Use Grep to locate the definition of `resolve_route` in "
        "crates/api/src/providers/free/impls.rs, then Read the file around that location. "
        "Report the exact Rust signature of `resolve_route` (parameter names and types, "
        "plus the return type), and state what route the `free/auto` model id resolves to."
    )
    cwd = REPO_ROOT / "src-rust"
    home = make_home("locate", args.model, host, args.num_ctx)
    session_id = f"audit-locate-{uuid.uuid4().hex[:8]}"
    record: dict = {
        "task": "repo_locate",
        "description": "Grep-then-Read source navigation in the real Clawde workspace",
        "permission_mode": "plan",
        "model": args.model,
        "session_id": session_id,
        "cwd": str(cwd.relative_to(REPO_ROOT)),
    }
    try:
        run, _lines = run_clawde(
            binary=binary,
            prompt=prompt,
            model=args.model,
            host=host,
            cwd=cwd,
            home=home,
            permission_mode="plan",
            max_turns=10,
            timeout=min(args.timeout, 360.0),
            session_id=session_id,
        )
        transcript = summarize_transcript(read_transcript(home, session_id))
        final_text = transcript["final_assistant_text"] or run.get("response_text", "")
        run["final_assistant_text"] = final_text
        run["transcript_summary"] = {
            "model_calls": transcript["model_calls"],
            "thinking_chars": transcript["thinking_chars"],
            "thinking_excerpt": transcript["thinking_excerpt"],
            "tool_sequence": transcript["tool_sequence"],
            "tool_calls": transcript["tool_calls"],
        }
        record["run"] = run
        seq = transcript["tool_sequence"]
        grep_before_read = False
        if "Grep" in seq and "Read" in seq:
            grep_before_read = seq.index("Grep") < len(seq) - 1 - seq[::-1].index("Read")
        checks = {
            "run_completed": check(run.get("error") is None, run.get("error") or "completed"),
            "grep_before_read": check(
                grep_before_read, f"tool_sequence={seq}"
            ),
            "at_most_eight_tool_calls": check(
                len(seq) <= 8, f"tool_calls={len(seq)}"
            ),
            "exact_signature_reported": check(
                bool(
                    re.search(
                        r"fn\s+resolve_route\s*\(\s*&self\s*,\s*model\s*:\s*&str\s*\)\s*->\s*Route",
                        final_text,
                    )
                ),
                "expected `fn resolve_route(&self, model: &str) -> Route`",
            ),
            "free_auto_resolves_to_auto": check(
                bool(
                    re.search(
                        r"Route::Auto|PinKind::Auto|resolves\s+to[^.\n]{0,80}\bAuto\b",
                        final_text,
                        re.IGNORECASE,
                    )
                )
                and not re.search(
                    r"free/auto[^\n]{0,200}(openrouter/free|PinKind::Upstream)",
                    final_text,
                    re.IGNORECASE | re.DOTALL,
                ),
                "expected free/auto -> Route::Auto (not an OpenRouter pin)",
            ),
        }
        record["checks"] = checks
        record["response_text"] = final_text[:4000]
    finally:
        if args.keep_work:
            record["home_dir"] = str(home)
        else:
            shutil.rmtree(home, ignore_errors=True)
    return record


def run_diagnostics_once(
    args, host: str, binary: Path, home: Path
) -> tuple[dict, dict | None]:
    env = dict(os.environ)
    env["CLAWDE_HOME"] = str(home)
    env["OLLAMA_HOST"] = host
    env["CLAWDE_DISABLE_MODELS_FETCH"] = "1"
    env["CLAWDE_DISABLE_AUTO_MEMORY"] = "1"
    env["NO_COLOR"] = "1"
    started = time.monotonic()
    attempt: dict = {}
    payload = None
    try:
        proc = subprocess.run(
            [str(binary), "diagnostics", "--live", "--json"],
            cwd=REPO_ROOT,
            env=env,
            capture_output=True,
            text=True,
            timeout=args.timeout,
        )
        attempt["exit_code"] = proc.returncode
        attempt["elapsed_ms"] = int((time.monotonic() - started) * 1000)
        attempt["stderr_tail"] = "\n".join((proc.stderr or "").splitlines()[-10:])
        try:
            payload = json.loads(proc.stdout)
        except json.JSONDecodeError:
            attempt["stdout_tail"] = (proc.stdout or "")[-2000:]
    except subprocess.TimeoutExpired:
        attempt["exit_code"] = None
        attempt["elapsed_ms"] = int((time.monotonic() - started) * 1000)
        attempt["error"] = f"timeout after {args.timeout:.0f}s"
    if isinstance(payload, dict):
        native = payload.get("native") or {}
        live = payload.get("live") or {}
        production = live.get("production") or {}
        attempt["summary"] = {
            "native_ok": native.get("ok"),
            "native_checks": [
                {"name": c.get("name"), "ok": c.get("ok"), "detail": c.get("detail")}
                for c in native.get("checks", [])
            ],
            "live_ok": live.get("ok"),
            "live_error": live.get("error"),
            "deterministic_verdict": live.get("deterministic_verdict"),
            "semantic_verdict": live.get("verdict"),
            "semantic_summary": live.get("summary"),
            "live_model": live.get("model"),
            "direct_error": live.get("direct_error"),
            "latency_ms": live.get("latency_ms"),
            "production": {
                "ok": production.get("ok"),
                "attempts": production.get("attempts"),
                "verdict": production.get("verdict"),
                "error": production.get("error"),
                "summary": production.get("summary"),
                "findings": production.get("findings"),
            },
            "fix": live.get("fix"),
        }
    return attempt, payload


def run_diagnostics_live_task(args, host: str, binary: Path) -> dict:
    bare_home = make_home("diagnostics-bare", args.model, host, args.num_ctx)
    explicit_home = make_home(
        "diagnostics-explicit",
        args.model,
        host,
        args.num_ctx,
        semantic_model=f"ollama/{args.model}",
    )
    record: dict = {
        "task": "diagnostics_live",
        "description": "Built-in `clawde diagnostics --live` semantic verifier and fixer smoke",
        "model": args.model,
    }
    try:
        bare, bare_payload = run_diagnostics_once(args, host, binary, bare_home)
        explicit, explicit_payload = run_diagnostics_once(args, host, binary, explicit_home)
        record["bare_config"] = bare
        record["explicit_route"] = explicit
        record["raw"] = {"bare": bare_payload, "explicit": explicit_payload}
        explicit_summary = explicit.get("summary") or {}
        bare_summary = bare.get("summary") or {}
        record["summary"] = explicit_summary
        bare_live = bare_summary
        production = explicit_summary.get("production") or {}
        findings = production.get("findings") or []
        checks = {
            "native_diagnostics_pass": check(
                bool(explicit_summary.get("native_ok")),
                f"native_ok={explicit_summary.get('native_ok')}",
            ),
            "bare_default_route_live_pass": check(
                bool(bare_live.get("live_ok")),
                f"bare_live_ok={bare_live.get('live_ok')} "
                f"direct_error={bare_live.get('direct_error')} "
                f"production_error={(bare_live.get('production') or {}).get('error')}",
            ),
            "explicit_route_live_pass": check(
                bool(explicit_summary.get("live_ok")),
                f"live_ok={explicit_summary.get('live_ok')} "
                f"error={explicit_summary.get('live_error')}",
            ),
            "deterministic_gate_pass": check(
                explicit_summary.get("deterministic_verdict") == "pass",
                f"deterministic_verdict={explicit_summary.get('deterministic_verdict')}",
            ),
            "production_agent_runner_pass": check(
                bool(production.get("ok")),
                f"production_ok={production.get('ok')} error={production.get('error')} "
                f"verdict={production.get('verdict')}",
            ),
            "direct_semantic_call_pass": check(
                explicit_summary.get("direct_error") is None
                and explicit_summary.get("semantic_verdict") is not None,
                f"direct_error={explicit_summary.get('direct_error')} "
                f"verdict={explicit_summary.get('semantic_verdict')}",
            ),
            "production_findings_present": check(
                bool(findings),
                f"findings={findings}",
            ),
        }
        fix = explicit_summary.get("fix")
        if isinstance(fix, dict):
            checks["fixer_pass"] = check(
                bool(fix.get("ok")),
                f"fix_ok={fix.get('ok')} error={fix.get('error')}",
            )
        record["checks"] = checks
    finally:
        if args.keep_work:
            record["bare_home_dir"] = str(bare_home)
            record["explicit_home_dir"] = str(explicit_home)
        else:
            shutil.rmtree(bare_home, ignore_errors=True)
            shutil.rmtree(explicit_home, ignore_errors=True)
    return record


def summarize_record(record: dict) -> dict:
    checks = record.get("checks", {})
    return {
        "task": record.get("task"),
        "passed": sum(1 for item in checks.values() if item.get("passed")),
        "total": len(checks),
        "failed": [name for name, item in checks.items() if not item.get("passed")],
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY, help="Clawde binary")
    parser.add_argument("--model", default=os.environ.get("CLAWDE_OLLAMA_MODEL", "ornith:tuned-32k"))
    parser.add_argument(
        "--host",
        default=os.environ.get("OLLAMA_HOST", ""),
        help="Remote Ollama base URL (must be non-loopback; env OLLAMA_HOST)",
    )
    parser.add_argument("--num-ctx", type=int, default=32768, help="options.num_ctx for the audit home")
    parser.add_argument("--timeout", type=float, default=900.0, help="Per-task timeout seconds")
    parser.add_argument(
        "--tasks",
        default="diagnose_ledger,fix_ledger,multi_turn_quotes,repo_locate,diagnostics_live",
        help="Comma-separated task ids",
    )
    parser.add_argument("--output", type=Path, default=None, help="JSON output path")
    parser.add_argument("--keep-work", action="store_true", help="Keep temp cwd/home directories")
    args = parser.parse_args()

    if not args.host:
        print("error: set OLLAMA_HOST or pass --host (remote GPU host, not loopback)", file=sys.stderr)
        return 2
    try:
        host = validate_remote_host(args.host)
    except ValueError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    binary = args.binary.resolve()
    if not binary.is_file():
        print(f"error: Clawde binary not found: {binary}", file=sys.stderr)
        return 2
    task_ids = [task.strip() for task in args.tasks.split(",") if task.strip()]
    runners = {
        "diagnose_ledger": run_diagnose_task,
        "fix_ledger": run_fix_task,
        "multi_turn_quotes": run_multi_turn_task,
        "repo_locate": run_repo_locate_task,
        "diagnostics_live": run_diagnostics_live_task,
    }
    unknown = [task for task in task_ids if task not in runners]
    if unknown:
        print(f"error: unknown task(s): {', '.join(unknown)}", file=sys.stderr)
        return 2

    report: dict = {
        "schema_version": "clawde-ollama-agent-audit.v1",
        "ts": utcnow(),
        "model": args.model,
        "num_ctx": args.num_ctx,
        "binary": str(binary),
        "binary_version": None,
        "provider": fetch_provider_snapshot(host, args.model),
        "tasks": [],
        "summary": [],
    }
    try:
        proc = subprocess.run([str(binary), "--version"], capture_output=True, text=True, timeout=15)
        report["binary_version"] = (proc.stdout or "").strip()
    except (OSError, subprocess.TimeoutExpired):
        pass

    for task_id in task_ids:
        print(f"[audit] running {task_id} ...", flush=True)
        started = time.monotonic()
        try:
            record = runners[task_id](args, host, binary)
        except Exception as error:  # noqa: BLE001 - record harness failures instead of aborting
            record = {
                "task": task_id,
                "error": f"audit runner exception: {type(error).__name__}: {error}",
                "checks": {"runner_completed": check(False, f"{type(error).__name__}: {error}")},
            }
        record["wall_ms"] = int((time.monotonic() - started) * 1000)
        report["tasks"].append(record)
        summary = summarize_record(record)
        report["summary"].append(summary)
        print(
            f"[audit] {task_id}: {summary['passed']}/{summary['total']} checks passed"
            + (f" failed={summary['failed']}" if summary["failed"] else ""),
            flush=True,
        )

    output = args.output or (RESULTS_DIR / f"ollama-agent-audit-{int(time.time())}.json")
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(report, indent=2))
    print(f"[audit] report: {output}", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
