#!/usr/bin/env python3
"""Live Clawde + Ollama integration probe (remote GPU host only).

Covers the Ollama integration seams that unit tests mock:

  * long-context completion uses the model's server default `num_ctx`
    reported by `/api/show` (modelfile `num_ctx`, not the architecture cap)
  * an explicit `options.num_ctx` override reaches the runner; clearing it
    returns to the server default
  * `keep_alive` holds the runner loaded and `0` unloads it (checked via `/api/ps`)
  * a missing model error names the requested model, and an unreachable host
    fails fast with a clear error

The probe never talks to loopback and never hardcodes a LAN address: pass
`--host` or set `OLLAMA_HOST`. It runs the real debug binary in a scratch
`CLAWDE_HOME`/project and unloads the probe model when it finishes.
"""

from __future__ import annotations

import argparse
import datetime
import json
import os
import random
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

WORDS = """
signal harbor lantern meadow copper engine garden marble window silver forest
canyon pocket bridge candle tunnel orbit anchor ripple summit pasture kettle
velvet branch gravel mirror pillow quartz ribbon saddle timber willow zephyr
amber basalt cedar delta ember falcon glacier hollow ivory jasper kernel lagoon
mosaic nectar onyx prairie quill raven sparrow thistle umber vortex walnut
yarrow zinc
""".split()

MISSING_MODEL = "clawde-probe-missing:latest"


def validate_remote_host(raw: str) -> str:
    host = raw.strip().rstrip("/")
    parsed = urllib.parse.urlparse(host)
    if parsed.scheme not in {"http", "https"} or not parsed.hostname:
        raise ValueError(f"invalid Ollama host URL: {raw!r}")
    name = parsed.hostname.lower()
    if name in {"localhost", "0.0.0.0", "::1", "::"} or name.startswith("127."):
        raise ValueError(
            "Ollama host is loopback; this probe requires the remote GPU host "
            "(set OLLAMA_HOST or --host to a non-loopback endpoint)"
        )
    return host


def closed_port_host(host: str) -> str:
    parsed = urllib.parse.urlparse(host)
    return f"{parsed.scheme}://{parsed.hostname}:9"


def http_json(url: str, body: dict | None = None, timeout: float = 10.0) -> dict:
    data = None
    headers = {"Accept": "application/json"}
    if body is not None:
        data = json.dumps(body).encode()
        headers["Content-Type"] = "application/json"
    request = urllib.request.Request(url, data=data, headers=headers)
    with urllib.request.urlopen(request, timeout=timeout) as response:
        return json.loads(response.read())


def show_default_num_ctx(host: str, model: str) -> int | None:
    """Effective context from `/api/show`: modelfile num_ctx wins over model_info."""
    show = http_json(f"{host}/api/show", {"name": model})
    params = show.get("parameters")
    if isinstance(params, str):
        for line in params.splitlines():
            parts = line.strip().split(None, 1)
            if len(parts) == 2 and parts[0].lower() == "num_ctx":
                try:
                    value = int(parts[1].strip())
                except ValueError:
                    value = 0
                if value > 0:
                    return value
    model_info = show.get("model_info")
    if isinstance(model_info, dict):
        ceilings = [
            value
            for key, value in model_info.items()
            if key.endswith(".context_length") and isinstance(value, int) and value > 0
        ]
        if ceilings:
            return max(ceilings)
    return None


def loaded_models(host: str) -> list[dict]:
    try:
        data = http_json(f"{host}/api/ps", timeout=5.0)
    except (OSError, urllib.error.URLError, urllib.error.HTTPError, ValueError):
        return []
    models = data.get("models")
    return [m for m in models if isinstance(m, dict)] if isinstance(models, list) else []


def loaded_model(host: str, model: str) -> dict | None:
    latest = f"{model}:latest"
    for entry in loaded_models(host):
        name = entry.get("name")
        if name == model or (":" not in model and name == latest):
            return entry
    return None


def wait_for_loaded_entry(host: str, model: str, timeout: float = 5.0) -> dict:
    """Poll `/api/ps` until the model entry reports its context length.

    Ollama can briefly omit the runner (or its `context_length` field) right
    after a completion returns, so a single immediate read flakes.
    """
    deadline = time.monotonic() + timeout
    entry: dict | None = None
    while True:
        entry = loaded_model(host, model)
        if entry is not None and entry.get("context_length") is not None:
            return entry
        if time.monotonic() >= deadline:
            return entry or {}
        time.sleep(0.25)


def write_settings(home: Path, host: str, model: str, options: dict | None = None) -> None:
    merged = {"default_host": host, "model": model}
    if options:
        merged.update(options)
    settings = {
        "version": 1,
        "autoCompact": False,
        "verbose": False,
        "hasCompletedOnboarding": True,
        "hooks": {},
        "provider": "ollama",
        "config": {
            "provider": "ollama",
            "model": model,
            "auto_compact": False,
            "autoMemoryEnabled": False,
            "provider_configs": {
                "ollama": {
                    "api_base": f"{host}/v1",
                    "options": merged,
                }
            },
        },
    }
    (home / "settings.json").write_text(json.dumps(settings, indent=2))


def update_options(home: Path, host: str, model: str, options: dict) -> None:
    write_settings(home, host, model, options)


def run_clawde(
    binary: Path,
    home: Path,
    cwd: Path,
    host: str,
    model: str,
    prompt: str,
    *,
    timeout: float,
    extra_args: list[str] | None = None,
) -> dict:
    env = dict(os.environ)
    env.update(
        {
            "CLAWDE_HOME": str(home),
            "OLLAMA_HOST": host,
            "CLAWDE_DISABLE_MODELS_FETCH": "1",
            "CLAWDE_DISABLE_AUTO_MEMORY": "1",
            "NO_COLOR": "1",
        }
    )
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
        "--permission-mode",
        "bypass-permissions",
        "--no-claude-md",
        "--no-auto-compact",
        "--cwd",
        str(cwd),
        "--max-turns",
        "3",
    ]
    if extra_args:
        cmd.extend(extra_args)
    started = time.monotonic()
    try:
        proc = subprocess.run(
            cmd, env=env, capture_output=True, text=True, timeout=timeout
        )
        timed_out = False
        exit_code = proc.returncode
        stdout = proc.stdout
        stderr = proc.stderr
    except subprocess.TimeoutExpired as error:
        timed_out = True
        exit_code = None
        stdout = error.stdout.decode(errors="replace") if isinstance(error.stdout, bytes) else (error.stdout or "")
        stderr = error.stderr.decode(errors="replace") if isinstance(error.stderr, bytes) else (error.stderr or "")
    elapsed = time.monotonic() - started

    result = None
    text = ""
    errors: list[str] = []
    for line in (stdout + "\n" + stderr).splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            event = json.loads(line)
        except ValueError:
            continue
        kind = event.get("type")
        if kind == "result":
            result = event
        elif kind == "text_delta":
            text += event.get("text", "")
        elif kind == "error":
            errors.append(str(event.get("error", "")))
    return {
        "exit_code": exit_code,
        "timed_out": timed_out,
        "elapsed": elapsed,
        "result": result,
        "text": text,
        "errors": errors,
        "stdout": stdout,
        "stderr": stderr,
    }


def make_needle_prompt(seed: int, word_count: int, code: str) -> str:
    rng = random.Random(seed)
    filler = " ".join(rng.choice(WORDS) for _ in range(word_count))
    return (
        "alpha "
        + filler
        + f"\nThe secret code is {code}.\n"
        + "Reply with only the four-digit secret code given in the text."
    )


def check(checks: list[dict], name: str, passed: bool, detail: str) -> None:
    checks.append({"name": name, "passed": bool(passed), "detail": detail})


def run_probe(args: argparse.Namespace, host: str) -> tuple[list[dict], str | None]:
    checks: list[dict] = []
    binary = args.binary.resolve()
    if not binary.is_file():
        raise ValueError(f"Clawde binary not found: {binary}")
    model = args.model
    default_ctx = show_default_num_ctx(host, model)
    if not default_ctx:
        raise ValueError(f"could not determine server default context for {model} at {host}")
    print(f"[probe] host={host} model={model} server_default_num_ctx={default_ctx}", flush=True)

    scratch = Path(tempfile.mkdtemp(prefix="clawde-ollama-probe-"))
    home = scratch / "home"
    project = scratch / "project"
    home.mkdir()
    project.mkdir()
    for sub in ("sessions", "key-ring-state", "free-state", "projects"):
        (home / sub).mkdir()
    write_settings(home, host, model)
    cleanup_error = None
    try:
        # 1. Plain completion: provider attribution, zero local cost, answer.
        run = run_clawde(
            binary,
            home,
            project,
            host,
            model,
            "Reply with the single word pong.",
            timeout=args.timeout,
            extra_args=["--force-no-tools"],
        )
        result = run["result"] or {}
        check(
            checks,
            "plain_completion",
            run["exit_code"] == 0
            and not run["timed_out"]
            and "pong" in run["text"].lower()
            and result.get("provider") == "ollama"
            and result.get("model") == model
            and result.get("cost_usd") == 0.0,
            f"exit={run['exit_code']} timed_out={run['timed_out']} text={run['text'][:80]!r} "
            f"provider={result.get('provider')!r} model={result.get('model')!r} "
            f"cost_usd={result.get('cost_usd')!r}",
        )

        # 2. Long prompt (~25k tokens) with the server default context.
        long_code = "7391"
        run = run_clawde(
            binary,
            home,
            project,
            host,
            model,
            make_needle_prompt(11, 16_000, long_code),
            timeout=args.timeout,
            extra_args=["--force-no-tools"],
        )
        result = run["result"] or {}
        usage = result.get("usage") or {}
        input_tokens = int(usage.get("input_tokens") or 0)
        loaded = wait_for_loaded_entry(host, model)
        check(
            checks,
            "long_context_default",
            run["exit_code"] == 0
            and not run["timed_out"]
            and long_code in run["text"]
            and input_tokens >= 20_000
            and loaded.get("context_length") == default_ctx,
            f"exit={run['exit_code']} text={run['text'][:60]!r} input_tokens={input_tokens} "
            f"runner_context_length={loaded.get('context_length')!r} expected={default_ctx}",
        )
        check(
            checks,
            "local_cost_zero",
            result.get("cost_usd") == 0.0,
            f"cost_usd={result.get('cost_usd')!r}",
        )

        # 3. Explicit num_ctx override reaches the runner.
        override_ctx = 16_384
        update_options(home, host, model, {"num_ctx": override_ctx})
        mid_code = "5824"
        run = run_clawde(
            binary,
            home,
            project,
            host,
            model,
            make_needle_prompt(21, 5_200, mid_code),
            timeout=args.timeout,
            extra_args=["--force-no-tools"],
        )
        result = run["result"] or {}
        usage = result.get("usage") or {}
        input_tokens = int(usage.get("input_tokens") or 0)
        loaded = wait_for_loaded_entry(host, model)
        check(
            checks,
            "num_ctx_override",
            run["exit_code"] == 0
            and not run["timed_out"]
            and mid_code in run["text"]
            and loaded.get("context_length") == override_ctx,
            f"exit={run['exit_code']} text={run['text'][:60]!r} input_tokens={input_tokens} "
            f"runner_context_length={loaded.get('context_length')!r} expected={override_ctx}",
        )

        # 4. Clearing the override returns to the server default.
        update_options(home, host, model, {})
        run = run_clawde(
            binary,
            home,
            project,
            host,
            model,
            "Reply with the single word pong.",
            timeout=args.timeout,
            extra_args=["--force-no-tools"],
        )
        loaded = wait_for_loaded_entry(host, model)
        check(
            checks,
            "num_ctx_unset_falls_back",
            run["exit_code"] == 0
            and not run["timed_out"]
            and loaded.get("context_length") == default_ctx,
            f"exit={run['exit_code']} runner_context_length={loaded.get('context_length')!r} "
            f"expected={default_ctx}",
        )

        # 5. keep_alive=600 holds the runner; keep_alive=0 unloads it.
        update_options(home, host, model, {"keep_alive": 600})
        run = run_clawde(
            binary,
            home,
            project,
            host,
            model,
            "Reply with the single word pong.",
            timeout=args.timeout,
            extra_args=["--force-no-tools"],
        )
        loaded = wait_for_loaded_entry(host, model)
        expires = loaded.get("expires_at")
        keep_ok = False
        keep_detail = f"exit={run['exit_code']} loaded={bool(loaded)} expires_at={expires!r}"
        if isinstance(expires, str):
            try:
                expires_at = datetime.datetime.fromisoformat(expires)
                now = datetime.datetime.now(expires_at.tzinfo)
                remaining = (expires_at - now).total_seconds()
                keep_ok = remaining > 300
                keep_detail += f" remaining_s={remaining:.0f}"
            except ValueError:
                pass
        check(checks, "keep_alive_holds_model", run["exit_code"] == 0 and keep_ok, keep_detail)

        update_options(home, host, model, {"keep_alive": 0})
        run = run_clawde(
            binary,
            home,
            project,
            host,
            model,
            "Reply with the single word pong.",
            timeout=args.timeout,
            extra_args=["--force-no-tools"],
        )
        unloaded = False
        deadline = time.monotonic() + 20.0
        while time.monotonic() < deadline:
            if loaded_model(host, model) is None:
                unloaded = True
                break
            time.sleep(0.5)
        check(
            checks,
            "keep_alive_zero_unloads",
            run["exit_code"] == 0 and unloaded,
            f"exit={run['exit_code']} unloaded={unloaded}",
        )

        # 6. Missing model fails fast with a readable error.
        update_options(home, host, model, {})
        bad_home = scratch / "bad_home"
        bad_home.mkdir()
        for sub in ("sessions", "key-ring-state", "free-state", "projects"):
            (bad_home / sub).mkdir()
        write_settings(bad_home, host, MISSING_MODEL)
        bad_project = scratch / "bad_project"
        bad_project.mkdir()
        run = run_clawde(
            binary,
            bad_home,
            bad_project,
            host,
            MISSING_MODEL,
            "Reply with one word: hi",
            timeout=30.0,
            extra_args=["--force-no-tools"],
        )
        error_blob = (" ".join(run["errors"]) + "\n" + run["stderr"] + "\n" + run["stdout"]).lower()
        missing_ok = (
            not run["timed_out"]
            and run["exit_code"] not in (None, 0)
            and ("not found" in error_blob or "model" in error_blob)
            and MISSING_MODEL.lower() in error_blob
            and "model not found: unknown" not in error_blob
        )
        check(
            checks,
            "missing_model_error",
            missing_ok,
            f"exit={run['exit_code']} timed_out={run['timed_out']} "
            f"elapsed={run['elapsed']:.1f}s errors={run['errors'][:2]}",
        )

        # 7. Unreachable host (closed port) fails fast with a connect hint.
        down_host = closed_port_host(host)
        down_home = scratch / "down_home"
        down_home.mkdir()
        for sub in ("sessions", "key-ring-state", "free-state", "projects"):
            (down_home / sub).mkdir()
        write_settings(down_home, down_host, model)
        down_project = scratch / "down_project"
        down_project.mkdir()
        run = run_clawde(
            binary,
            down_home,
            down_project,
            down_host,
            model,
            "Reply with one word: hi",
            timeout=30.0,
            extra_args=["--force-no-tools"],
        )
        error_blob = (" ".join(run["errors"]) + "\n" + run["stderr"] + "\n" + run["stdout"]).lower()
        down_ok = (
            not run["timed_out"]
            and run["exit_code"] not in (None, 0)
            and "cannot connect to ollama" in error_blob
        )
        check(
            checks,
            "unreachable_host_error",
            down_ok,
            f"exit={run['exit_code']} timed_out={run['timed_out']} "
            f"elapsed={run['elapsed']:.1f}s errors={run['errors'][:2]}",
        )
    finally:
        try:
            http_json(f"{host}/api/generate", {"model": model, "keep_alive": 0}, timeout=10.0)
        except Exception as error:  # noqa: BLE001 - cleanup is best effort
            cleanup_error = f"unload failed: {error}"
        shutil.rmtree(scratch, ignore_errors=True)
    return checks, cleanup_error


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--binary",
        type=Path,
        default=Path("src-rust/target/debug/clawde"),
        help="Clawde debug binary",
    )
    parser.add_argument(
        "--host",
        default=os.environ.get("OLLAMA_HOST", ""),
        help="Remote Ollama base URL (never loopback; defaults to OLLAMA_HOST)",
    )
    parser.add_argument(
        "--model",
        default=os.environ.get("CLAWDE_OLLAMA_MODEL", "ornith:tuned-32k"),
        help="Installed remote model to probe",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=240.0,
        help="Per-chat timeout in seconds",
    )
    args = parser.parse_args()
    if not args.host:
        print("error: --host or OLLAMA_HOST is required", file=sys.stderr)
        return 2
    try:
        host = validate_remote_host(args.host)
        checks, cleanup_error = run_probe(args, host)
    except ValueError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    for item in checks:
        status = "PASS" if item["passed"] else "FAIL"
        print(f"[probe] {status} {item['name']}: {item['detail']}")
    if cleanup_error:
        print(f"[probe] WARN {cleanup_error}", file=sys.stderr)
    passed = sum(1 for item in checks if item["passed"])
    print(f"[probe] {passed}/{len(checks)} checks passed")
    return 0 if passed == len(checks) else 1


if __name__ == "__main__":
    raise SystemExit(main())
