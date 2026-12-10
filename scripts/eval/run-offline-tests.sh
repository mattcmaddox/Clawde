#!/usr/bin/env bash
# Run the offline eval-harness suite with nothing but the interpreter reachable.
#
# The suite's contract is that it runs anywhere python3 does -- CI included --
# but a test that shells out to a dev-machine tool (incus, docker, tmux, git)
# passes on a machine that happens to have it and then dies in CI with a bare
# FileNotFoundError. Restricting PATH to a scratch directory holding only the
# interpreter makes that a local failure instead: the offending test errors here
# with the missing binary in the traceback, exactly as it would on a bare
# runner.
#
# Usage:
#   bash scripts/eval/run-offline-tests.sh            # whole suite
#   bash scripts/eval/run-offline-tests.sh -v         # extra unittest args
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$here/../.." && pwd)"
python="${PYTHON:-$(command -v python3)}"

if [[ -z "$python" ]]; then
    echo "run-offline-tests.sh: no python3 on PATH (set PYTHON=<path>)" >&2
    exit 1
fi

bin_dir="$(mktemp -d)"
trap 'rm -rf "$bin_dir"' EXIT
ln -s "$python" "$bin_dir/python3"
ln -s "$python" "$bin_dir/python"

cd "$repo_root"
PATH="$bin_dir" "$python" -m unittest discover scripts/eval -p 'test_*.py' "$@"
