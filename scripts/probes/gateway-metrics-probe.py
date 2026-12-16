#!/usr/bin/env python3
"""Gateway /metrics probe: auth gating and Prometheus label safety.

Starts the standalone gateway on a loopback port with a scratch CLAWDE_HOME
and a temporary bearer key, then checks:

  - GET /metrics without a key and with a wrong key returns 401.
  - GET /metrics with the key returns 200 and Prometheus text format 0.0.4.
  - The gateway counters include endpoint-normalized labels for requests it
    served, including the one-off /v1/models/{id} and "other" labels.
  - Every endpoint label is in the fixed allowlist, and raw paths, model ids,
    and bearer keys never appear in the scrape body.

Use --url and --key to probe an already running gateway instead of spawning the
binary. The key is never printed.
"""

from __future__ import annotations

import argparse
import os
import re
import secrets
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

ALLOWED_ENDPOINTS = {
    "/v1/chat/completions",
    "/v1/responses",
    "/v1/models",
    "/v1/models/{id}",
    "/healthz",
    "/status",
    "/metrics",
    "other",
}


class ProbeError(Exception):
    pass


def request(url: str, headers: dict[str, str] | None = None, timeout: float = 5.0) -> tuple[int, dict[str, str], str]:
    req = urllib.request.Request(url, headers=headers or {})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as response:
            body = response.read().decode("utf-8", "replace")
            return response.status, {k.lower(): v for k, v in response.headers.items()}, body
    except urllib.error.HTTPError as error:
        body = error.read().decode("utf-8", "replace")
        return error.code, {k.lower(): v for k, v in error.headers.items()}, body
    except Exception as error:  # noqa: BLE001 - report transport failures as probe errors
        raise ProbeError(f"request to {url} failed: {type(error).__name__}: {error}") from error


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def wait_for_health(base_url: str, process: subprocess.Popen[str], timeout: float) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if process.poll() is not None:
            stderr = process.stderr.read() if process.stderr is not None else ""
            raise ProbeError(f"gateway exited early with {process.returncode}: {stderr.strip()}")
        try:
            status, _, _ = request(f"{base_url}/healthz", timeout=1.0)
            if status == 200:
                return
        except ProbeError:
            pass
        time.sleep(0.2)
    raise ProbeError(f"gateway did not become healthy within {timeout:g}s")


def scrape_metric(body: str, metric: str) -> list[str]:
    return [
        line
        for line in body.splitlines()
        if line.startswith(metric) and not line.startswith("#")
    ]


def check_metrics(base_url: str, key: str) -> None:
    metrics_url = f"{base_url}/metrics"

    status, _, _ = request(metrics_url)
    assert status == 401, f"unauthenticated /metrics returned {status}, expected 401"
    status, _, _ = request(metrics_url, {"Authorization": "Bearer wrong-probe-key"})
    assert status == 401, f"wrong-key /metrics returned {status}, expected 401"

    auth = {"Authorization": f"Bearer {key}"}
    status, headers, _ = request(metrics_url, auth)
    assert status == 200, f"authorized /metrics returned {status}, expected 200"
    content_type = headers.get("content-type", "")
    assert content_type.startswith("text/plain"), f"unexpected Content-Type: {content_type}"
    assert "version=0.0.4" in content_type, f"expected Prometheus 0.0.4, got: {content_type}"

    # Generate one normalized dynamic-path label and one catch-all label. The
    # sentinel must never appear in a label.
    sentinel = "raw-path-sentinel-" + secrets.token_hex(4)
    status, _, _ = request(
        f"{base_url}/v1/models/{sentinel}",
        auth,
    )
    assert status in (200, 404), f"unexpected /v1/models/{{id}} status: {status}"
    status, _, _ = request(
        f"{base_url}/{sentinel}",
        auth,
    )
    assert status == 404, f"unexpected unknown-path status: {status}"

    # The successful scrape above is recorded by the middleware after its
    # response is built, so scrape again to include every request so far.
    status, headers, body = request(metrics_url, auth)
    assert status == 200, f"second authorized /metrics returned {status}, expected 200"
    content_type = headers.get("content-type", "")
    assert content_type.startswith("text/plain"), f"unexpected Content-Type: {content_type}"
    assert "version=0.0.4" in content_type, f"expected Prometheus 0.0.4, got: {content_type}"

    required = [
        line
        for line in [
            "clawde_gateway_up 1",
            "clawde_gateway_active_streams ",
            "clawde_gateway_http_requests_total{endpoint=\"/metrics\",status=\"401\"}",
            "clawde_gateway_http_requests_total{endpoint=\"/metrics\",status=\"200\"}",
            "clawde_gateway_http_requests_total{endpoint=\"/v1/models/{id}\",status=\"",
            "clawde_gateway_http_requests_total{endpoint=\"other\",status=\"404\"}",
        ]
        if line not in body
    ]
    assert not required, f"missing expected Prometheus lines: {required}"

    endpoint_labels = re.findall(r'endpoint="([^"]*)"', body)
    assert endpoint_labels, "no endpoint labels found in /metrics"
    unexpected = sorted({label for label in endpoint_labels if label not in ALLOWED_ENDPOINTS})
    assert not unexpected, f"unexpected endpoint labels: {unexpected}"

    for forbidden in (sentinel, key, "wrong-probe-key"):
        assert forbidden not in body, f"/metrics leaked {forbidden!r}"
    print(
        "gateway-metrics-probe: OK — auth gating, Prometheus 0.0.4, "
        f"{len(set(endpoint_labels))} normalized endpoint labels"
    )


def main() -> int:
    root = Path(__file__).resolve().parents[2]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary",
        default=str(root / "src-rust/target/debug/clawde-gateway"),
        help="clawde-gateway binary to start when --url is not set",
    )
    parser.add_argument("--url", help="base URL of an already running gateway")
    parser.add_argument("--key", help="bearer key for --url (never printed)")
    parser.add_argument("--timeout-secs", type=float, default=20.0)
    args = parser.parse_args()

    if args.url:
        if not args.key:
            parser.error("--url requires --key")
        try:
            check_metrics(args.url.rstrip("/"), args.key)
        except (AssertionError, ProbeError) as error:
            print(f"gateway-metrics-probe: FAIL — {error}", file=sys.stderr)
            return 1
        return 0

    binary = Path(args.binary)
    if not binary.exists():
        print(
            f"gateway-metrics-probe: binary not found: {binary} "
            "(build first: cargo build -p clawde-gateway)",
            file=sys.stderr,
        )
        return 1

    key = "clawde-metrics-probe-" + secrets.token_hex(16)
    port = free_port()
    base_url = f"http://127.0.0.1:{port}"
    with tempfile.TemporaryDirectory(prefix="clawde-gateway-metrics-probe-") as home:
        env = os.environ.copy()
        env.pop("CLAWDE_GATEWAY_KEY", None)
        env["CLAWDE_HOME"] = home
        env["HOME"] = home
        env["CLAWDE_DISABLE_MODELS_FETCH"] = "1"
        process = subprocess.Popen(
            [str(binary), "--port", str(port), "--key", key],
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            text=True,
        )
        try:
            wait_for_health(base_url, process, args.timeout_secs)
            check_metrics(base_url, key)
        except (AssertionError, ProbeError) as error:
            print(f"gateway-metrics-probe: FAIL — {error}", file=sys.stderr)
            return 1
        finally:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
