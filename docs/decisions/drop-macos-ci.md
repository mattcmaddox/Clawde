# Decision note: drop the macOS CI leg

**Recorded:** 2026-12-10
**Status:** Accepted — implemented. `.github/workflows/ci.yml` runs a single
`ubuntu-latest` job; every step that used to be gated behind
`if: runner.os == 'Linux'` lost the condition because there is no other OS left
to gate it from.

macOS is not a development platform for this repo: the dev box is Linux, no
macOS binary is built or published (`scripts/build.sh`, `install.sh`), and the
release flow dropped macOS legs on 2026-08-22. The CI leg survived that cleanup
because it was cheap to keep, but it stopped earning its keep.

## What the leg actually did

Every real gate in the workflow — the system-dependency install, the env-mutation
audit, the catalog-facts snapshot, the eval-harness tests, the file-flush audit,
the feature-gate scan, the gated `dev_full` build, the ACP template guard, the
dead-code guard, clippy, rustfmt, and all the probes — carried a Linux
condition. On `macos-latest` the leg ran `cargo test --workspace --locked` and
nothing else. It therefore duplicated the Linux job's test run instead of
covering any platform-specific behavior, and nothing in this repo is developed
or debugged on macOS.

## Cost of keeping it

- **Runner capacity.** macOS runners are scarcer and more expensive than Linux
  ones. On 2026-12-10 two consecutive runs sat queued for ~15 minutes and were
  then cancelled without executing a single step before a runner was finally
  acquired — three pushes' worth of wall-clock to learn nothing new.
- **Misleading green.** A macOS pass looked like platform coverage but only
  re-ran the Linux-verified suite, so a genuinely macOS-specific break (in the
  TUI input layer, say) would not have been caught anyway; it needs a Mac.
- **Pin drift.** The toolchain pin added the same day had to be restated for a
  leg whose only job was to re-run tests.

## Scope of removal (implemented)

1. `.github/workflows/ci.yml`: single `ubuntu-latest` job, `strategy.matrix`
   removed, `if: runner.os == 'Linux'` conditions dropped, cache keys kept on
   the literal `ci-ubuntu-latest-cargo-` prefix so existing caches still hit.
2. Docs: `AGENTS.md` records that CI is Linux-only and points here.

## What is not claimed

macOS source compatibility is unchanged: `cfg(target_os = "macos")` paths (the
clipboard backend, the kitty-keyboard workaround, the bracketed-paste note) stay
in the tree, and the code still builds on a Mac for anyone who compiles from
source. This note only removes the CI leg, not the support for building there.
