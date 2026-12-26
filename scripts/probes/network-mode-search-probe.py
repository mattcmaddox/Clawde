#!/usr/bin/env python3
"""Headless probe for the session network modes (public / private).

Drives the real `clawde --print` binary against the configured Ollama model
and checks the search boundary end to end:

1. private + `preferredSearchBackend=auto` + dead SearXNG URL: `WebSearch`
   must fail closed on strict SearXNG, with no DuckDuckGo fallback.
2. public with the same dead SearXNG URL: search may fall back to DuckDuckGo
   and `WebFetch` stays available, so the turn can still reach the web.
3. optional (`--mcp-url`): in private mode an MCP server with
   `allowInPrivate: true` starts and its tool is callable, while the same
   server without the flag does not start.

Each case copies `--settings` (default `~/.clawde/settings.json`) into a
scratch `CLAWDE_HOME`, overrides only the mode/search/MCP fields and disables
the gateway and ACP listeners. The real settings file is never modified.

The probe runs against real Ollama, so it is a dev-machine probe, not a CI
gate. It needs a reachable Ollama endpoint and a working SearXNG URL in the
copied settings (public fallback needs DuckDuckGo reachability).

Usage:
  python3 scripts/probes/network-mode-search-probe.py \\
      [--binary src-rust/target/debug/clawde] \\
      [--settings ~/.clawde/settings.json] \\
      [--mcp-url http://192.168.1.55:3008/mcp] \\
      [--timeout 240] [--keep]
"""

from __future__ import annotations

import argparse
import copy
import glob
import json
import os
import shutil
import subprocess
import sys
import tempfile

SEARCH_PROMPT = (
    "Use the WebSearch tool to search for Ollama latest release. "
    "Then reply with the first result title and URL."
)
MCP_PROMPT = (
    "Use the searxng MCP tool searxng_web_url_read to read https://example.com. "
    "Report its page title. If no such tool is available, say which URL tools you do have."
)


def make_home(root, name, base_settings, *, mode, backend, searxng_url, mcp_servers=None):
    """Write a scratch CLAWDE_HOME with the overridden network/search config."""
    home = os.path.join(root, name)
    os.makedirs(home, exist_ok=True)
    s = copy.deepcopy(base_settings)
    cfg = s.setdefault("config", {})
    cfg["networkMode"] = mode
    s["preferredSearchBackend"] = backend
    s["searxngUrls"] = [searxng_url]
    cfg["mcp_servers"] = mcp_servers or []
    if isinstance(s.get("gateway"), dict):
        s["gateway"]["enabled"] = False
    if isinstance(s.get("acpServer"), dict):
        s["acpServer"]["enabled"] = False
    with open(os.path.join(home, "settings.json"), "w") as f:
        json.dump(s, f, indent=2)
    return home


def run_case(binary, home, workdir, prompt, timeout, model):
    env = os.environ.copy()
    env["CLAWDE_HOME"] = home
    env["CLAWDE_DISABLE_MODELS_FETCH"] = "1"
    cmd = [
        binary,
        "--print",
        "--yolo",
        "--max-turns",
        "6",
        "--output-format",
        "stream-json",
        "--cwd",
        workdir,
    ]
    if model:
        cmd += ["-m", model]
    cmd.append(prompt)
    proc = subprocess.run(
        cmd,
        cwd=workdir,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=timeout,
        check=False,
    )
    events = []
    for line in proc.stdout.splitlines():
        line = line.strip()
        if line.startswith("{"):
            try:
                events.append(json.loads(line))
            except json.JSONDecodeError:
                pass
    results = []
    for path in glob.glob(os.path.join(home, "projects", "*", "*.jsonl")):
        with open(path) as f:
            for line in f:
                try:
                    entry = json.loads(line)
                except json.JSONDecodeError:
                    continue
                msg = entry.get("message") if isinstance(entry, dict) else None
                content = msg.get("content") if isinstance(msg, dict) else None
                if not isinstance(content, list):
                    continue
                for block in content:
                    if isinstance(block, dict) and block.get("type") == "tool_result":
                        text = block.get("content")
                        if isinstance(text, list):
                            text = " ".join(
                                str(x.get("text", "")) for x in text if isinstance(x, dict)
                            )
                        results.append(str(text or ""))
    return proc, events, results


def tool_calls(events):
    """Return [(tool, is_error_or_None)] for each tool_end (or start if no end)."""
    ends = [e for e in events if e.get("type") == "tool_end"]
    starts = [e for e in events if e.get("type") == "tool_start"]
    calls = []
    for e in starts:
        matching = [x for x in ends if x.get("tool") == e.get("tool")]
        err = matching[0].get("is_error") if matching else None
        calls.append((e.get("tool"), err))
    return calls


def check(name, cond, detail=""):
    status = "PASS" if cond else "FAIL"
    print(f"[{status}] {name}" + (f" — {detail}" if detail else ""))
    return cond


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", default="src-rust/target/debug/clawde")
    parser.add_argument("--settings", default=os.path.expanduser("~/.clawde/settings.json"))
    parser.add_argument("--mcp-url", default=None, help="optional MCP URL for the opt-in check")
    parser.add_argument("--model", default=None, help="optional model override")
    parser.add_argument("--timeout", type=int, default=240)
    parser.add_argument("--keep", action="store_true", help="keep the scratch home")
    args = parser.parse_args()

    binary = os.path.abspath(args.binary)
    if not os.path.isfile(binary):
        print(f"network-mode-search-probe: missing binary {binary} (run cargo build)")
        return 2
    if not os.path.isfile(args.settings):
        print(f"network-mode-search-probe: missing settings {args.settings}")
        return 2
    with open(args.settings) as f:
        base = json.load(f)

    dead_searxng = "http://127.0.0.1:1"
    root = tempfile.mkdtemp(prefix="clawde-netmode-probe-")
    workdir = os.path.join(root, "work")
    os.makedirs(workdir, exist_ok=True)

    failures = []

    def run(label, mode, *, mcp_servers=None, prompt=SEARCH_PROMPT, backend="auto", url=dead_searxng):
        home = make_home(
            root, label, base, mode=mode, backend=backend, searxng_url=url, mcp_servers=mcp_servers
        )
        proc, events, results = run_case(binary, home, workdir, prompt, args.timeout, args.model)
        if proc.returncode != 0:
            print(f"--- {label} stderr tail ---\n{proc.stderr[-800:]}")
        return proc, events, results

    try:
        # 1. Private + dead SearXNG: strict SearXNG, no DuckDuckGo fallback.
        proc, events, results = run("private-auto-dead", "private")
        calls = tool_calls(events)
        searches = [err for tool, err in calls if tool == "WebSearch"]
        joined = "\n".join(results)
        ok = check(
            "private fails closed on strict SearXNG",
            proc.returncode == 0
            and bool(searches)
            and all(err is True for err in searches)
            and "SearXNG" in joined
            and "DuckDuckGo" not in joined,
            f"WebSearch calls={searches}",
        )
        ok &= check(
            "private never calls WebFetch",
            not any(tool == "WebFetch" for tool, _ in calls),
        )
        if not ok:
            failures.append("private-auto-dead")

        # 2. Public + dead SearXNG: DuckDuckGo fallback and/or WebFetch works.
        proc, events, results = run("public-auto-dead", "public")
        calls = tool_calls(events)
        joined = "\n".join(results)
        web_fetch_ok = any(tool == "WebFetch" and err is False for tool, err in calls)
        ok = check(
            "public is not locked to SearXNG",
            proc.returncode == 0 and ("DuckDuckGo" in joined or web_fetch_ok),
            f"WebFetch ok={web_fetch_ok}",
        )
        if not ok:
            failures.append("public-auto-dead")

        # 3. Optional MCP opt-in check against a real MCP server.
        if args.mcp_url:
            def mcp(flag):
                return {
                    "name": "searxng",
                    "url": args.mcp_url,
                    "type": "http",
                    "tools": ["web_url_read"],
                    "read_only_tools": ["web_url_read"],
                    "allowInPrivate": flag,
                }

            proc, events, results = run(
                "private-mcp-optin",
                "private",
                mcp_servers=[mcp(True)],
                prompt=MCP_PROMPT,
                backend="auto",
                url=dead_searxng,
            )
            calls = tool_calls(events)
            ok = check(
                "private runs an MCP server with allowInPrivate",
                proc.returncode == 0
                and any(tool == "searxng_web_url_read" and err is False for tool, err in calls),
                f"calls={calls}",
            )
            if not ok:
                failures.append("private-mcp-optin")

            proc, events, results = run(
                "private-mcp-nooptin",
                "private",
                mcp_servers=[mcp(False)],
                prompt=MCP_PROMPT,
                backend="auto",
                url=dead_searxng,
            )
            calls = tool_calls(events)
            ok = check(
                "private skips an MCP server without allowInPrivate",
                proc.returncode == 0
                and not any(tool == "searxng_web_url_read" for tool, _ in calls),
                f"calls={calls}",
            )
            if not ok:
                failures.append("private-mcp-nooptin")
    finally:
        if args.keep:
            print(f"scratch home kept at {root}")
        else:
            shutil.rmtree(root, ignore_errors=True)

    if failures:
        print("network-mode-search-probe: FAILED: " + ", ".join(failures))
        return 1
    print("network-mode-search-probe: all checks passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
