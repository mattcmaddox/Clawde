# SearXNG agent search — phased improvement plan

Date: 2026-12-24
Status: proposed; plan audited against Clawde code and recommendation research
reviewed on 2026-12-24 (no Clawde code or system configuration changed yet)
Scope: the SearXNG core, MCP server, Tor egress, and the Clawde search tools
that use them.

Inputs: the 2026-12-24 diagnosis of `/home/churl/searxng`, `/etc/tor/torrc`,
`~/.clawde/settings.json`, live SearXNG JSON probes, and a code audit of
`crates/tools/src/web_search.rs`, `web_fetch.rs`, `mcp_tool.rs`,
`crates/mcp/src/lib.rs`, `rmcp_backend.rs`, core `Settings`/`McpServerConfig`,
`crates/cli/src/main.rs`, `crates/tui/src/settings_screen.rs`,
`crates/commands/src/lib.rs`, and 2026-12-24 research on
`ghreprimand/searxng-control`, `DasDigitaleMomentum/searxNcrawl`,
`jae-jae/searxng-mul-mcp`, the pinned SearXNG source/docs, and `mcp-searxng`
v2.15.0 docs.

## Current problems

- Clawde is not wired to SearXNG: `preferredSearchBackend=auto`, no MCP
  servers, no `SEARXNG_URL`, and Firecrawl keys are present. Native search
  reaches Firecrawl instead.
- Native `WebSearch` sends only `q`, `format=json`, and `safesearch=0`. It
  ignores categories, languages, engines, time ranges, scores, answers, and
  infoboxes. An HTTP 200 with zero results or all-engines-failing is treated as
  success, so auto mode never falls back.
- The SearXNG engine set is not curated: 265 engines are loaded, 84 are
  enabled, and slow or dead engines such as `gentoo`, `reuters`,
  `brave.news`, and `google news` still run. The `disabled` list covers only
  four engines. Live probes on 2026-12-24 also showed `purili` failing
  intermittently (`timeout`, `HTTP error`, `Suspended: HTTP error`).
- `search.default_lang` is effectively `auto`, which is unpredictable for API
  clients that send no browser locale.
- Bing and DuckDuckGo succeeded in earlier direct probes through Tor even
  though both are disabled. Other disabled engines and the current dead ones
  need a repeatable retest, not a one-off probe.
- A bad Tor circuit or exit can time out every general engine together at the
  6 s timeout; the 30 s engine ban then makes later queries return empty
  instantly.
- Hard-block suspensions are kept short (currently 60-120 s), while upstream
  defaults in this SearXNG version are 180 s for 402/403/429 and 3600 s for
  CAPTCHA. That invites repeat requests to an engine that just blocked the
  query.
- Tor is a plain upstream proxy with no explicit DNS-leak guard, no explicit
  padding statement, no operator switch, and a cold-start ordering problem:
  SearXNG has restarted once when the host gateway/Tor was not ready.
- The `mcp-searxng` 2.14.0 image runs Node.js 26.14.0, which is affected by
  CVE-2026-143945. The v2.15.0 Docker image still reports Node 26.14.0; the npm
  package on Node 22/24 or Node 26.15.1+ is the patched path.
- `searxng-valkey` is running with no consumer. MCP caches are process-local
  RAM and are lost on restart; `mcp-searxng` v2.15.0 defaults search and URL
  caches to 24 h (set explicit TTLs in Phase 3B). Native `WebSearch` has no
  cache or concurrency bound, so repeat and parallel agent calls hit SearXNG
  directly.
- No repeatable end-to-end health check distinguishes healthy, degraded,
  empty, and Tor-down states. Docs currently overstate what disabled engines
  can do.
- There is no low-cost engine-health view: OpenMetrics is not enabled, and no
  local script classifies block, timeout, and parse failures or tracks
  per-engine success and latency.

## Code audit findings (2026-12-24)

### A1. Native `WebSearch` is the frictionless path; MCP tools are gated

- Native `WebSearch` is in `CORE_TOOL_NAMES`, returns
  `PermissionLevel::ReadOnly`, and the permission backstop does not prompt for
  read-only tools. It works in Plan mode, needs no approval in headless mode,
  and still checks network isolation through `ensure_network_allowed_for_tool`.
- Every `McpToolWrapper` is `PermissionLevel::Execute`, declares
  `ToolMutation::Mutating`, `ToolApprovalRequirement::Required`, and
  `self_gates() = true`, and calls `ctx.check_permission_for_tool` on every
  invocation. In Plan mode the read-only check denies it, and a headless run
  denies any unanswered prompt.
- `McpTool` has no annotations field and `rmcp_backend::convert_tool` drops
  tool annotations (`readOnlyHint`, `destructiveHint`, etc.). Clawde cannot
  tell a read-only MCP tool from a mutating one.
- Connecting the `searxng` server exposes five tools alongside native
  `WebSearch`/`WebFetch`. Their public names are
  `<server>_<remote>`, verified as:
  `searxng_searxng_web_search`, `searxng_web_url_read`,
  `searxng_searxng_search_suggestions`, `searxng_searxng_instance_info`, and
  `searxng_reverse_image_search`. They are always disclosed (no advanced/defer
  gate).
- `McpServerConfig` has no per-server tool allowlist, so Clawde cannot expose
  only `web_url_read`. Global `allowed_tools` is a hard allowlist that would
  exclude every other tool; do not use it to select MCP tools only.
- Consequence: native `WebSearch` must be the primary search path. MCP search
  is optional for richer workflows; MCP `web_url_read` is the Tor-preserving
  page reader, but its permission friction and duplicate search tools must be
  handled explicitly.

### A2. Search configuration is env-only and bypasses effective settings

- `WebSearchTool::execute` reads `Settings::load_sync()` (global only), not
  `Settings::load_effective_sync(&ctx.working_dir)`, even though
  `Settings` merge logic already merges `preferred_search_backend` with project
  overrides. A project override is displayed as effective but ignored by the
  tool.
- `SEARXNG_URL` is the only SearXNG endpoint source. There is no persisted URL
  field, merge rule, or settings-screen entry.
- `check_backend_configured("searxng")` checks only the env var. The settings
  screen mirrors `preferredSearchBackend` into the process-global
  `PREFERRED_SEARCH_BACKEND` env var on load/save, which makes a settings edit
  sticky for the process and can override project settings.
- Adding a persisted endpoint is not a one-field change: it needs `Settings`
  field + serde aliases, merge logic, settings-screen field/snapshot/save/reset/
  render/apply paths, `check_backend_configured` update, and docs.
- Auto mode currently checks only env `SEARXNG_URL`. A persisted endpoint must
  also enter the auto chain, not just strict mode.

### A3. Auto mode is not fail-closed for privacy

- `preferred_backend_from_values` maps `auto`/empty to none. Auto then tries
  SearXNG, Firecrawl, and DuckDuckGo in order. With Firecrawl keys present, a
  SearXNG failure or empty result falls through to a non-Tor backend.
- `WebFetchTool` uses its own SSRF-aware direct client and does not follow
  SearXNG's Tor egress. Only MCP `web_url_read` preserves Tor in Tor mode.
- Strict Clawde privacy therefore requires both
  `preferredSearchBackend=searxng` and, for page reads, the MCP reader. One
  setting does not cover both tools. The plan and docs must state this without
  claiming that `auto` is Tor fail-closed.

### A4. Live JSON shape and failure semantics

Live probes against `http://192.168.1.55:8765` returned keys `answers`,
`corrections`, `infoboxes`, `query`, `results`, `suggestions`, and
`unresponsive_engines`; there is no `number_of_results`.

- Result fields include `title`, `url`, `content`, `engine`, `engines` (merged
  array), `score`, `category`, `publishedDate` (usually absent/null), and
  `pubdate` on some rows. Scores are weighted and not comparable across
  engines (observed 2.0, 8.0, 11.0).
- `infoboxes` are objects with `infobox`, `id`, `url`, `content`, and other
  fields. `answers` are engine-dependent; typed structs need optional fields
  and fixtures for answer/infobox shapes rather than `Value` walking.
- `unresponsive_engines` is an array of `[engine, message]` pairs. A live
  query returned 27 results while `purili` reported `timeout`; another
  returned 36 results with `purili` suspended. Non-empty `unresponsive_engines`
  with usable results is a **partial** result, not a failure.
- Healthy empty, degraded (no results/answers/infoboxes and unresponsive
  engines), and unusable all-engine failure must be distinct. Zero results
  with a populated answer or infobox is usable.

### A5. Current search code shape

- `search_searxng` builds the URL with string concatenation and
  `urlencoding_simple`, creates a new `reqwest::Client` per call with a 20 s
  timeout, and uses `unwrap_or_default()` if client construction fails.
- Firecrawl has a 30 s timeout and a 30 s cooldown default; DuckDuckGo has a
  30 s timeout. Auto worst-case serial latency can exceed 80 s.
- `format_searxng_results` only extracts `results` fields: no answers,
  infoboxes, engine/date metadata, deduplication, suggestions, or partial
  failure diagnostics. It also does not keep SearXNG order in a structured
  way.
- `search_firecrawl` formats an empty result as successful text (`No results
  found.`), so auto mode also fails to continue to DuckDuckGo after an empty
  Firecrawl response.
- `record_backend` records `searxng` before empty/degraded classification.
  That is acceptable for a valid SearXNG response, but the result text must
  expose why it is empty or partial.

### A6. Existing MCP and SearXNG retry/cache controls (2026-12-24)

- `mcp-searxng` v2.15.0 already exposes the cache, timeout, result-cap, and
  concurrency controls the plan needs. Upstream defaults are 24 h for
  `SEARCH_CACHE_TTL_MS` and `CACHE_TTL_MS`, 16 in flight and 300 calls/min for
  `MCP_TOOL_MAX_IN_FLIGHT` / `MCP_TOOL_RATE_MAX`, and 10 s for each SearXNG or
  URL fetch. Set explicit shorter values; setting a TTL to 0 falls back to the
  24 h default rather than disabling the cache.
- `SEARXNG_FANOUT=false` is the default and matches the single-instance Tor
  design. `pages>1`, `SEARXNG_HTML_FALLBACK`, and the optional
  FlareSolverr/Byparr browser solvers each add requests or browser sessions;
  none belongs in the baseline, and the solvers do not fix upstream search
  CAPTCHAs.
- In the pinned SearXNG source, `outgoing.retries` defaults to 0 and
  `retry_on_http_error` starts false, so an HTTP 402/403/429 normally fails
  once and suspends. Keep it that way. The default `suspended_times` are 180 s
  for access-denied and 180 s for too-many-requests, 3600 s for CAPTCHA, and
  much longer for Cloudflare/ReCAPTCHA. Generic timeouts use
  `ban_time_on_fail` (5 s, capped by `max_ban_time_on_fail` 120 s).
- The official `web_url_read` path validates private/internal URLs and pins
  DNS when direct, but a configured URL-reader proxy resolves DNS itself. Keep
  `MCP_HTTP_ALLOW_PRIVATE_URLS` false and enforce the network boundary in the
  Tor/direct proxy path.

## Recommendation research (2026-12-24)

Checked repository code, docs, release history, and the pinned SearXNG and
`mcp-searxng` behaviour.

| Project | State (checked) | What to take | What not to adopt |
| --- | --- | --- | --- |
| `ghreprimand/searxng-control` | New: created 2026-10-05, last push 2026-11-25, 6 commits, 0 stars, MIT. FastAPI + React panel. | Engine health from `/metrics` and logs; classify CAPTCHA/403/429/timeout/parse failures; canary probes that skip keyed/metered engines; settings apply with diff, backup, atomic write, restart, real-search check, and rollback. | Do not deploy now. It needs write access to `settings.yml` and the Docker socket (root-equivalent), defaults to binding `0.0.0.0` with auth optional, is very new, and its auto-updater conflicts with pinned images. |
| `DasDigitaleMomentum/searxNcrawl` | Recently updated: v0.33.2, last push 2026-11-18, 192 stars, MIT. Python + Crawl4AI + Playwright Chromium. | Search-to-crawl workflow; `main`/`article` extraction, nav/footer removal, exact Markdown section dedup, heading demotion; per-page failure isolation and final URL/status; site crawl depth/page/time caps; partial provider failure and sanitized errors; secret headers from files. | Do not make it the default MCP. It adds a ~550 MB Chromium download, its browser config does not expose a proxy setting (Tor is not guaranteed), no URL-safety/private-address guard appeared in the inspected crawl entry points, it needs its own auth/Host/Origin wrapper, adds `storage_state` login-cookie risk, and duplicates search. |
| `jae-jae/searxng-mul-mcp` | Stale: last commit 2025-08-25, 104 stars. README claims MIT, but no LICENSE file exists at the checked commit. | Nothing required; its one useful idea (parallel queries with per-query success flags) is already covered by Phase 5. | Do not install. It runs `Promise.all` with no query or concurrency cap, has no cache, no dedup/RRF, and drops answers, infoboxes, corrections, and unresponsive-engine diagnostics; the checked API client also has no retry loop despite the README claim. |

Adopt without adding services:

- Optional OpenMetrics and log classification inside the local benchmark/smoke
  scripts, never a new dashboard or Docker socket. Keep `/metrics` and `/stats*`
  away from untrusted clients and never persist raw query URLs from logs.
- Probe safety: never call keyed/private/metered engines in canaries or
  benchmarks unless explicitly requested, and never spend API quota silently.
- Engine config hygiene: use `keep_only` with exact names; enable engines that
  ship `inactive: true` with `inactive: false` as well as `disabled: false`;
  keep an autocomplete backend that remains available; verify with `/config`.
- MCP guardrails: explicit short caches, a low in-flight cap, timeouts aligned
  with the core, JSON/full output when querying MCP search, no fan-out, no
  multi-page bursts, no HTML fallback, and no browser solvers.
- Fan-out stays native and bounded, not a second MCP. Page extraction borrows
  readability and section-dedup ideas; an optional browser crawler must clear
  the egress, authentication, and permission gates in Phase 5.

## Locked decisions

1. **Tor is on by default and fails closed at the network layer.** SearXNG
   core and MCP page reads both use Tor. When Tor is down, do not silently
   send those requests direct.
2. **The switch is explicit and operator-only.** A host command changes both
   consumers together. The model and LAN clients cannot toggle it.
3. **No automatic Tor-to-direct fallback inside SearXNG or MCP.** Clawde's
   `auto` backend chain (SearXNG, then Firecrawl, then DuckDuckGo) is a
   separate product choice and is not fail-closed for privacy. Clawde strict
   privacy requires `preferredSearchBackend=searxng`; page reads require the
   MCP reader in Tor mode. Document this distinction explicitly.
4. **Keep Tor's path selection and circuit defaults.** Do not set exit
   countries, `StrictNodes`, fewer entry guards, or aggressive circuit
   rotation. Add only documented leak guards and explicit privacy defaults.
5. **Curate engines with an allowlist.** A short list of tested engines is
   better than disabling a handful and inheriting 260 defaults.
6. **Remove Valkey until something uses it.** Do not keep an idle service as
   an implied cache or limiter dependency.
7. **Native Clawde `WebSearch` is the primary agent search path.** MCP
   `searxng` stays optional for advanced MCP features and Tor-preserving page
   reads; do not require an MCP server for basic search.
8. **Do not weaken MCP permissions by trusting annotations alone.** A
   read-only shortcut must be explicit, operator-configured, and limited to
   user-origin servers.
9. **Do not add a control panel or crawler by default.** Use
   `searxng-control` and `searxNcrawl` as pattern references only. Keep
   operator controls minimal and bound to pinned versions; no new service gets
   Docker-socket or settings write access by default.
10. **Do not solve CAPTCHA with retries or browser solvers.** On
    402/403/429/CAPTCHA, let SearXNG suspend that engine and fail over to the
    remaining engines. Do not configure FlareSolverr/Byparr or immediate
    retries.
11. **Fan-out is optional and bounded.** No extra per-query MCP process;
    multi-query fan-out stays inside native Clawde, off until measured, with a
    small query count, low concurrency, and a shared deadline.

## Target path

```text
Clawde WebSearch (native, ReadOnly, primary) ──┐
Clawde / other agents ── optional MCP searxng ─┤
                                                v
                                    SearXNG core (engine allowlist)
                                                │
                  ┌─────────────────────────────┴──────────────────┐
                  │ searxng-egress: tor (default) / direct         │
                  │ core: SOCKS5h 172.16.16.1:9050                 │
                  │ MCP:  HTTP CONNECT 172.16.16.1:9052            │
                  └────────────────────────────────────────────────┘
                                                │
                         optional MCP web_url_read (same egress mode)

Clawde WebFetch (separate SSRF-aware direct client; never assumed Tor)
```

Direct mode is an operator escape hatch, not a privacy-preserving mode. It
must always be visibly reported by `searxng-egress status`.

## Clawde refactor plan (what makes the feature useful)

These are the code-level changes implied by the audit. The phases below
reference these slices.

### R1. One resolved search configuration

- Add top-level `Settings.searxng_urls: Vec<String>` (JSON
  `"searxngUrls"` array, alias `"searxng_urls"`; optionally accept a single
  `"searxngUrl"` string through a typed deserializer), default empty, in
  `crates/core/src/lib.rs`. A project layer with a non-empty list overrides
  global; an empty project list inherits global. Preserve the existing
  `preferredSearchBackend` merge semantics.
- Add a pure resolver in `crates/tools/src/web_search.rs`:
  - backend: `PREFERRED_SEARCH_BACKEND` env override, else effective
    `preferredSearchBackend` from settings; `auto`/empty means auto;
  - endpoints: `SEARXNG_URL` env override (comma-separated) first, else
    persisted `searxngUrls`; trim, drop empty, normalize trailing slashes,
    require `http` or `https`, preserve order for rotation.
- `WebSearchTool::execute` loads `Settings::load_effective_sync(&ctx.working_dir)`
  and uses the resolver. Stop writing `PREFERRED_SEARCH_BACKEND` into the
  process env from `settings_screen.rs`. Manual env overrides still win.
- Change `check_backend_configured` to use the same resolver (pass the
  settings snapshot/effective settings or add a settings-aware variant), and
  update its settings-screen warning caller.
- Add settings-screen support for `searxngUrls`: field in the screen state,
  load/apply snapshot, `setting_value` key, reset branch, save/apply branch,
  origin display, and a text setting entry under Interface. Save a comma-
  separated list as `Vec<String>`. Update `docs/tools.md`, the `/sources`
  command text, and SearXNG setup docs.
- Add tests for env vs persisted precedence, project vs global merge, empty
  list behavior, URL normalization/validation, and `auto` using persisted
  endpoints.

### R2. Typed SearXNG client and explicit outcomes

- Extract SearXNG transport, typed response structs, result classification,
  and formatting into a focused module (for example
  `crates/tools/src/web_search/searxng.rs`), keeping public
  `web_search::*` re-exports so existing callers and tests do not churn.
- Replace `serde_json::Value` walking for SearXNG with typed structs for
  `results`, `answers`, `infoboxes`, `suggestions`, `corrections`, and
  `unresponsive_engines`. Keep unused fields optional and fixture-test the
  live shapes from A4.
- Build query parameters with `reqwest`'s query API. Extend the schema with
  optional `language`, `categories`, `engines`, `pageno` (1-10), `time_range`
  (`day`/`week`/`month`/`year`), and `safesearch` (0-2); preserve `query`,
  `num_results` (1-10, default 5), and the current `safesearch=0` default.
- Classify an outcome explicitly:
  - `Results` (with optional `partial_failures`),
  - `HealthyEmpty` (no content, no unresponsive engines),
  - `Degraded` (no usable content and unresponsive engines present),
  - `Failed` (transport, non-2xx, malformed JSON, invalid endpoint).
  Map `unresponsive_engines` pairs to blocked, rate-limited, timeout, parse,
  or other classes for diagnostics; do not echo full URLs, credentials, or
  response bodies. "Usable content" means at least one result, answer, or
  infobox. Zero results plus an answer/infobox is `Results`; results plus any
  unresponsive engine is `Results` with a partial warning.
- Format deterministically: deduplicate canonical URLs (normalize scheme/host,
  default port, and fragment; reject non-http(s) URLs and URLs with embedded
  credentials; do not strip meaningful query parameters), merge engine names
  into the first occurrence, keep SearXNG result order rather than re-ranking
  by engine-weighted scores, show engines and publication date when present,
  render answers/infoboxes before results, include suggestions where useful,
  and render partial failure diagnostics concisely. Keep sanitization and
  output caps.
- Build one shared HTTP client with explicit timeout constants and propagate
  builder errors as `Failed`; do not add `unwrap`/`expect` in production
  paths. Add a process-wide 2-request semaphore for SearXNG calls and coalesce
  identical in-flight searches. Use a SearXNG timeout aligned with the MCP
  12 s budget and one overall deadline per tool call; do not retry HTTP
  402/403/429 or timeouts inside the server.
- Add local mock tests for: query parameter encoding, typed parsing of
  scores/engines/answers/infoboxes, partial `unresponsive_engines` with
  results, degraded 200, healthy empty, malformed JSON, non-2xx, deduplication,
  formatting order, and terminal-control sanitization.

### R3. Backend dispatch with honest fallback

- `auto` tries SearXNG (persisted or env endpoint), Firecrawl, then
  DuckDuckGo. Continue after `Failed`, `Degraded`, or `HealthyEmpty`. Stop
  only on a usable result. Keep error summaries from earlier backends when all
  fail.
- In strict `searxng` mode, return `Failed` as an error; return `Degraded` with
  its diagnostics (not silent `No results found.`); return `HealthyEmpty` as a
  normal empty result. Never fall through to Firecrawl or DuckDuckGo.
- Apply the same empty-result rule to Firecrawl so auto can continue to
  DuckDuckGo when Firecrawl returns no web results. Do not add extra retries
  per backend for 402/403/429 or timeouts; move to the next backend only in
  auto mode. Keep failure text sanitized: no credentials, query URLs, or raw
  upstream bodies.
- Keep `WebFetch` separate. Update docs and optionally the user's Clawde
  `appendSystemPrompt` to say that in Tor mode, page reads use
  `searxng_web_url_read`, not `WebFetch`. Do not pretend `WebFetch` follows
  SearXNG's egress.

### R4. Optional MCP integration without duplicate-tool friction

- Use native `WebSearch` for normal search. When the MCP server is connected,
  document the exact public names and tell users to expect both native and MCP
  search tools. Do not add MCP `searxng` automatically just to get search.
- Add a per-server `tools: Vec<String>` allowlist to `McpServerConfig`
  (remote names; empty means all). Filter in `McpManager::try_tool_bindings`.
  Update `expand_server_config`, `import_config.rs`, `mcp_trust::
  server_fingerprint`, constructors/tests, and docs. This lets a user expose
  only `web_url_read` and hide duplicate search/suggestion tools.
- For read-only page reads with low friction, add an explicit
  `read_only_tools: Vec<String>` option on `McpServerConfig`, honored only
  when `origin == McpServerOrigin::User` (project-origin servers ignore it).
  Preserve MCP tool annotations in `rmcp_backend::convert_tool`/`McpTool`,
  but do not grant read-only permission from annotations alone. Carry an
  explicit read-only flag on `McpToolBinding`; for declared tools
  `McpToolWrapper` reports `ReadOnly` permission and a read-only contract with
  no approval requirement, while still performing its per-call
  `check_permission_for_tool` and network-isolation checks.
- Keep the MCP server bounded even without R4: one persistent process, one
  SearXNG URL, `SEARXNG_FANOUT=false`, at most 2 in-flight tool calls, short
  explicit search/URL cache TTLs, JSON/full output for search, and no
  `SEARXNG_HTML_FALLBACK`, FlareSolverr/Byparr solver, or private-URL opt-in.
  When MCP search is used, request `response_format="json"` and
  `result_detail="full"` so answers, infoboxes, and unresponsive engines are
  not discarded.
- Before implementing R4's permission change, the minimum path is: approve
  `searxng_web_url_read` once and persist an allow rule. Do not use global
  `allowed_tools` as an MCP-only filter. Tests must cover allowlist filtering,
  exact public names, Plan mode/headless behavior for declared read-only
  tools, and that project-origin `read_only_tools` is ignored.

### R5. Diagnostics and status

- Update `/sources` to mention the persisted `searxngUrls` setting, the env
  override, strict `preferredSearchBackend=searxng`, and that `auto` can fall
  back to non-Tor backends. Showing configured endpoints is useful; never show
  credentials.
- Keep engine error logs and diagnostics minimal: classify block/timeout/parse
  errors, never persist full raw query URLs, and never show secrets. SearXNG
  logs can include upstream URLs with query strings, so log parsing keeps only
  engine, error class, and host.
- Keep `LAST_SEARCH_BACKEND` behavior, but make sure strict/empty/degraded
  outputs are self-explanatory. If a native response cache is ever added,
  include the egress mode or make it short-lived and never serve cached
  results across an egress switch; MCP's cache is cleared by container restart.
- Update `docs/tools.md`, `/home/churl/searxng/AGENTS.md`, and
  `/mnt/KDEBee/mcp/tools/README-searxng.md`. Do not add parameter instructions
  to the system prompt unless a benchmark shows the model ignores the tool
  schema.

## Phase 0 — Baseline and urgent security

Goal: make the improvement measurable and remove the critical MCP runtime
vulnerability before changing search behavior.

Tasks:

1. Back up `/etc/tor/torrc`, `/home/churl/searxng/compose.yaml`,
   `/home/churl/searxng/core-config/`, and `~/.clawde/settings.json`. Record the
   running image versions and Tor version (currently 0.4.9.11).
2. Add a small benchmark/verification script (for example under
   `/home/churl/searxng/scripts/`) with a fixed query set covering coding
   docs, current news, factual lookup, niche topics, ambiguous queries, and
   site-restricted queries. Record per query: HTTP status, parse result,
   latency, result count, unique domains, top results, per-engine outcome, and
   `unresponsive_engines` classified as block (CAPTCHA/403/429), timeout,
   parse, or other. Add a low-rate canary pass, never call keyed/private/metered
   engines unless explicitly requested, and run it in Tor mode and direct mode.
   Record p50/p95 and block rate per engine.
3. Replace `mcp-searxng` 2.14.0 with a patched runtime. Prefer pinning the npm
   package at `2.15.0` on Node 22 or 24 (unaffected) or on Node 26.15.1+.
   Do not use the published 2.15.0 image if it still runs Node 26.14.0.
   Verify with `docker exec searxng-mcp node --version`, then run the MCP
   smoke test. Pin the image/package version or digest in `compose.yaml`. In
   the same compose change, set the baseline MCP guardrails from Phase 3B: no
   fan-out or HTML fallback, 2 in-flight tool calls, 30 calls/min, 12 s search
   timeout, 5 min caches, and no browser solvers/private-URL opt-in.
4. Check `searxng-core` and `searxng-mcp` health endpoints and add health
   checks once the probe commands are verified (`/healthz` already returns
   200 on core; `/health` exists on MCP). Make MCP wait for a healthy core.
5. Optional engine metrics without a new service: keep `general.enable_metrics`
   on and set a random `general.open_metrics` secret only after confirming the
   endpoint is not proxied to untrusted clients (block `/metrics` and `/stats*`
   at Caddy/LAN ingress). Extend the benchmark/smoke script to read OpenMetrics
   per-engine request/result/response-time counters and verify the exact metric
   names in the pinned image. Never commit the password or store raw query
   logs.

Acceptance:

- The MCP container reports a non-vulnerable Node version and answers
  `initialize`, `tools/list`, and a real search.
- The MCP guardrail env values are explicit and a repeated search shows the
  cache path works within the configured TTL.
- The baseline report exists, includes block/timeout/parse classes, is
  repeatable in both egress modes, and never calls keyed/private engines unless
  explicitly requested.
- Existing LAN firewall and Caddy guards remain unchanged and tested; metrics
  are operator-only and no metric secret or raw query URL is stored in the
  report.

## Phase 1 — Tor hardening, on/off switch, and startup reliability

Goal: keep Tor as the privacy default, make it deliberate, and provide a safe
operator way to bypass it when it blocks work.

### Tor configuration

In `/etc/tor/torrc`, validate with `sudo tor --verify-config` before applying
anything:

- `ClientOnly 1` — make client-only intent explicit.
- `SafeSocks 1` — reject SOCKS4 and SOCKS5 connections that resolve DNS
  locally. SearXNG already uses `socks5h://`; host CLI examples must use
  `--socks5-hostname` or the HTTP proxy.
- `SafeLogging 1` — keep sensitive addresses and hostnames out of Tor logs
  (verify this stays set; it is the safe default).
- `ConnectionPadding 1` and keep `CircuitPadding 1`; keep
  `ReducedConnectionPadding 0` and `ReducedCircuitPadding 0`. Measure the
  small bandwidth cost; do not disable padding for speed.
- Keep the existing listener restriction: loopback plus `172.16.16.0/20`,
  and `SocksPolicy reject *:*` as the final rule. Verify no extra distro
  listeners are exposed.
- Keep `MapAddress` rules for `tineye.com` and `*.tineye.com`; add a TinEye
  smoke test so a future Tor edit cannot silently break reverse image search.
- Do not set `ExitNodes`, `StrictNodes`, `NumEntryGuards`, or a shorter
  `MaxCircuitDirtiness`. Leave default guard selection, circuit lifetime, and
  path selection alone. Do not add `IsolateDestAddr` globally without a
  measured trial; only test it for the core SOCKS port if all-engine timeouts
  persist after engine cleanup.
- Leave Tor dormancy defaults alone (24 h). A client request wakes Tor; do
  not add background wake traffic. Record first-request-after-idle latency in
  the benchmark. If waking proves unreliable, test an explicit wake in the
  status command before changing the daemon policy.
- Keep `TestSocks 1` as a short audit tool only, never permanent: it logs
  every destination hostname.
- Update Tor packages when available; Tor 0.4.9.11 is current in this
  environment. Do not switch to bridges unless the ISP blocks Tor.

Startup reliability:

- Add a systemd drop-in for `tor@default` so it starts after Docker has
  created the compose gateway, or wait in `ExecStartPre` for `172.16.16.1`
  before binding. Keep a finite timeout and clear journal message.
- Do not require Tor to be up for the console to boot; SearXNG/MCP must start
  and report fail-closed errors until Tor is ready. Verify a full reboot with
  Tor initially unavailable and then starting.

### Operator switch: `searxng-egress`

Build `/home/churl/searxng/searxng-egress` as a host-side, root-owned script:

```text
sudo ./searxng-egress on       # Tor mode (default)
sudo ./searxng-egress off      # Direct mode; prints privacy warning
./searxng-egress status        # Read-only; shows configured and actual state
```

Contract:

- Persist the selected mode in one state file (`.egress-mode`), defaulting to
  `tor` when absent.
- `on`: SearXNG `outgoing.proxies.all://` is
  `socks5h://172.16.16.1:9050` and `using_tor_proxy: true`; MCP
  `URL_READER_HTTP_PROXY` and `URL_READER_HTTPS_PROXY` are
  `http://172.16.16.1:9052`.
- `off`: remove the SearXNG proxy entry and set `using_tor_proxy: false`; set
  the MCP URL reader proxy variables to empty strings. Empty values are
  falsy in `mcp-searxng`'s proxy selection, so it fetches directly. Keep
  `NO_PROXY` limited to internal compose names, as today.
- The script updates both consumers in one transaction, recreates core and
  MCP, waits for both health checks, and probes a real search. On failure it
  restores the previous files and containers and exits non-zero. Use a lock
  and atomic file replacement; preserve `settings.yml` owner `977:977` and
  mode `644`. Validate the rewritten YAML and confirm `json` remains in
  `search.formats` before restarting, as in the safe-apply pattern reviewed in
  the research section.
- Restarting both containers clears MCP's RAM cache and SearXNG's suspended
  engine state, so results cannot cross modes.
- Store the MCP proxy values in a generated env file consumed by Compose, or
  equivalent Compose interpolation, so `compose.yaml` does not hard-code one
  egress mode. SearXNG's `outgoing` block gets explicit start/end markers and
  is the only part the script rewrites.
- `off` switches the SearXNG stack only. Tor stays running and warm for other
  host tools and for fast `on`. Stopping `tor@default` is a separate operator
  action.
- The switch is never exposed through MCP, SearXNG, Caddy, or any LAN
  endpoint. There is no `auto` mode.
- `status` reports: selected mode, actual core proxy/`using_tor_proxy`, actual
  MCP proxy env, whether they match, `systemctl is-active tor@default`,
  listening ports, Tor bootstrap/dormant state from the control socket or
  journal, and health of core/MCP. `--check` may also run
  `check.torproject.org` through both proxies and report `IsTor`; do not run
  that external check on every health poll.

Acceptance:

- Tor mode: both proxy checks return `"IsTor": true`; MCP
  `web_url_read` of `https://check.torproject.org/api/ip` returns Tor exit
  data; a direct connection attempt from an unapproved source is rejected.
- SafeSocks: an unsafe `curl --socks5` request is rejected; a
  `curl --socks5-hostname` request succeeds.
- With Tor stopped, Tor-mode searches fail with a clear error and no direct
  fallback. `searxng-egress on` refuses or waits for a healthy Tor; once Tor
  is ready, search recovers without a core restart.
- Direct mode: status warns clearly; both MCP proxy variables are empty;
  `web_url_read` through the same check endpoint returns `IsTor: false`;
  core uses no `outgoing.proxies` entry. Switching back restores Tor mode
  and clears both caches.
- A cold boot leaves `searxng-core` and `searxng-mcp` healthy with no crash
  loop, and Tor binds the compose gateway after Docker creates it.
- Packet capture during a Tor-mode search shows only loopback/compose-gateway
  Tor traffic, not direct engine or DNS traffic from the containers.

## Phase 2 — Engine pool, language, and timeout behavior

Goal: make the SearXNG response set intentional and reduce correlated
empty results.

Tasks:

1. Switch `use_default_settings` to an explicit engine allowlist using
   `use_default_settings.engines.keep_only`. This syntax is supported by the
   pinned SearXNG image; a bare `engines:` list only merges overrides and
   leaves the other defaults in place. An engine that ships `inactive: true`
   needs both `disabled: false` and `inactive: false`; `disabled: false` alone
   does not make it available. Set `search.autocomplete` to a backend that
   remains enabled, or blank it; upstream testing found that removing the
   DuckDuckGo engine while DuckDuckGo autocomplete stayed enabled caused HTTP
   500.
2. Include only engines the agent actually needs:
   - general web: currently Yahoo, Purili, Fynd, Rawweb, Wikipedia. Retest
     `purili` because it is suspended. Test exact names from `/config`:
     `duckduckgo` and `duckduckgo web` are separate engines. Also benchmark the
     shipped official-API engines `keenable` (keyless public endpoint or
     optional key) and `mwmbl` (keyless, small index) as candidates; neither is
     enabled by default. Add Bing, DuckDuckGo, or API engines only after
     repeatable Tor tests pass. An official API can still rate-limit shared
     Tor exits;
   - images/reverse image: TinEye plus whichever image engines return useful
     results;
   - utility/answer engines only if useful (currency, dictionary, translation)
     and verified to answer JSON API requests.
   Lock the exact names against the current `/config` response. Do not include
   `gentoo`, `reuters`, `brave.news`, `google news`, irrelevant regional
   engines, or other slow category engines by default.
3. Set `search.default_lang: "en"` (currently `auto`). Keep per-request
   language override. Test API requests with no language parameter.
4. Re-test candidates (Bing, both DuckDuckGo variants, Keenable, Mwmbl) and
   each kept engine over Tor and direct using the Phase 0 query set.
   Record success rate, relevant top-3 results, p50/p95 latency, and
   CAPTCHA/429 rate. Enable only engines that meet the agreed threshold in the
   mode where they are used. If a keyed/metered engine is added, mark it
   private (browser/operator only, with its token) or exposed to the agent;
   exclude it from canaries and benchmarks by default and never spend API
   quota by accident. Do not re-enable Google or Brave unless a repeatable test
   passes through Tor. Space manual probes at least 5 s apart and stop on
   429/CAPTCHA.
5. Keep the overall search budget below MCP's 12 s timeout. Tune
   `outgoing.request_timeout`, `max_request_timeout`, per-engine timeouts, and
   `ban_time_on_fail` from measurements. Raise the timeout for TinEye only if
   its cold onion lookup needs it.
   - Do not shorten hard-block cooldowns to 60-120 s. Restore at least the
     upstream defaults (180 s for 402/403 and 429, 3600 s for CAPTCHA) and
     keep the long Cloudflare/ReCAPTCHA defaults; test longer 15-30 min
     cooldowns if blocks repeat. Never set a suspension to 0.
   - Keep `outgoing.retries` at 0 and leave `retry_on_http_error` disabled for
     402/403/429, so a blocked engine is suspended instead of retried inside
     the same search. Raise `ban_time_on_fail` from 5 s only if timeouts
     actually repeat after a query.
   - All-suspended responses must return diagnostics (HTTP 200 with
     `unresponsive_engines`), never look like a healthy empty answer.
6. Test vertical categories (`news`, `it`, `science`, `images`) after the
   allowlist. Check `/config` capability flags first; language, safe-search,
   and time-range support are not universal. Add automatic category routing
   only for categories whose results and latency beat the general pool; always
   keep explicit request arguments authoritative.
7. Verify `/config` shows only the allowlisted engines as enabled. Remove dead
   overrides that are no longer needed after the allowlist.

Acceptance:

- `/config` enabled count matches the allowlist; no multi-second timeout from
  an unlisted engine appears in logs during a standard query set.
- General queries return results with p95 latency inside the agreed Tor
  budget, or report a clear degraded state with the failing engines named.
- Repeating a query after all engines fail does not silently return empty
  success without an explanation.
- No engine that returned 402/403/429/CAPTCHA is retried inside the same
  search, and hard-block suspensions are at least the tested baseline.

## Phase 3 — Clawde native search refactor (primary path)

Goal: Clawde actually uses SearXNG, sends useful arguments, reads the full
response, classifies partial/degraded/empty results correctly, and exposes the
configuration in settings without relying on env vars.

### 3A. Core client and settings (R1, R2, R3)

1. Implement R1: persisted `searxngUrls`, Settings merge, effective-settings
   loading in `WebSearchTool`, env override, shared resolver,
   `check_backend_configured` update, settings-screen field and wiring, and
   removal of env mirroring.
2. Implement R2: typed SearXNG module, extended tool input schema, explicit
   outcome enum, deterministic formatting/deduplication, one shared HTTP
   client, a 2-request concurrency cap with in-flight deduplication for
   identical searches, no retry on 402/403/429, and mock tests.
3. Implement R3: auto fallthrough on degraded/empty, strict preservation of
   diagnostics, Firecrawl empty handling, and no hidden fallback in strict
   `searxng` mode.
4. Update `docs/tools.md`, `/sources`, and the setup docs. Document:
   - JSON example:
     `"preferredSearchBackend": "searxng"` and
     `"searxngUrls": ["http://192.168.1.55:8765"]`;
   - `SEARXNG_URL` and `PREFERRED_SEARCH_BACKEND` remain explicit env
     overrides;
   - `auto` can fall back to Firecrawl/DuckDuckGo, which do not use Tor.
5. Tests: run `cargo test -p clawde-tools web_search`, the relevant
   `clawde-core` settings/merge tests, and `cargo check --workspace` (plus
   `cargo check -p clawde-tui --tests` if the settings screen changed).
   Verify a mocked all-engines-unresponsive response falls back in auto but
   preserves diagnostics in strict; verify partial unresponsive engines with
   results do not fall back.

### 3B. MCP integration (R4), optional but recommended for Tor page reads

1. Add the global MCP server only if page reads or MCP-only features are
   wanted; this is separate from making native search work:

   ```json
   {
     "name": "searxng",
     "type": "http",
     "url": "http://192.168.1.55:3008/mcp"
   }
   ```

   Restart Clawde, confirm `/mcp` shows connected, and verify the exact public
   names listed in A1. Use `searxng_web_url_read` for Tor-preserving reads;
   ordinary `WebFetch` does not automatically use Tor. Never add a global
   `allowed_tools` allowlist just to expose MCP tools.
2. Confirm and refine the MCP guardrails set with the patched runtime in Phase
   0 (container environment/compose):
   - `SEARXNG_FANOUT=false`, one SearXNG URL, and one persistent MCP process.
     A fresh stdio process per call loses the cache and multiplies rate limits.
   - `SEARXNG_TIMEOUT_MS=12000` (must exceed the core worst case).
   - `SEARCH_CACHE_TTL_MS=300000` and `CACHE_TTL_MS=300000`, with the existing
     200/500 entry caps. Do not use `0` to disable caching; non-positive values
     fall back to the 24 h default.
   - `MCP_TOOL_MAX_IN_FLIGHT=2` and a conservative `MCP_TOOL_RATE_MAX` (start at
     30/min; the rate limit also covers URL reads).
   - `SEARXNG_HTML_FALLBACK=false`; leave `FLARESOLVERR_URL` and `BYPARR_URL`
     unset and leave `MCP_HTTP_ALLOW_PRIVATE_URLS` false.
   - When MCP search is used, request `response_format="json"` and
     `result_detail="full"`; compact/text output drops infoboxes, answers, and
     diagnostics. Do not use multi-page `pages>1` or replica fan-out until a
     benchmark shows headroom.
3. Implement the per-server `tools` allowlist (R4) so a user can hide duplicate
   MCP search tools and expose only `web_url_read` if desired.
4. Decide whether to implement the explicit user-origin `read_only_tools`
   permission option in the same slice. If deferred, document the one-time
   approval/persistent-allow-rule path and keep headless runs on native search.
5. Document the search-then-read workflow and add a user `appendSystemPrompt`
   example that directs Tor-mode page reads to `searxng_web_url_read`, not
   `WebFetch`. Also document the proxy caveat from A6: with a URL-reader
   proxy, DNS resolution happens at the proxy, so the client-side SSRF check
   cannot see the resolved address; keep the egress/firewall boundary and
   leave private URLs disabled.

Acceptance (Phase 3):

- A real native Clawde search reaches SearXNG, not Firecrawl, and returns the
  backend label; a persisted URL works without restarting or shell exports.
- A mocked 200-with-no-results and a mocked all-engines-unresponsive response
  fall back in auto mode, while strict mode preserves the diagnostics.
- A mocked response with results plus `unresponsive_engines` is returned as a
  success with a partial warning.
- Settings screen edits persist `searxngUrls` and update the health warning
  without mutating process environment.
- More than two simultaneous native searches queue under the deadline and do
  not increase upstream concurrency; identical in-flight searches coalesce.
- MCP guardrails are set: one instance, no fan-out/solvers/HTML fallback,
  bounded in-flight calls, short explicit caches, and JSON/full search output.
- A repeated MCP search in full JSON shows `"cached": true` within the TTL;
  extra in-flight MCP tool calls get a retryable busy error instead of
  reaching SearXNG.
- MCP names, approval behavior, and Plan-mode behavior are verified if 3B is
  implemented.

## Phase 4 — Service hygiene, caching, docs, and verification

Goal: remove unused components, keep the stack observable, and keep docs
honest.

Tasks:

1. Remove the unused `searxng-valkey` service and its volume after confirming
   no config reads it. Do not route MCP's RAM cache through Valkey; they are
   different processes. Revisit a shared persistent cache only if benchmark
   data shows restart cache loss matters.
2. Tune and measure caching. `mcp-searxng` v2.15.0 defaults search and URL
   caches to 24 h; set both to 5 min with the patched MCP runtime in Phase 0
   and measure repeat-query latency, hit rate, and stale news behavior. Keep the process alive so cache
   hits are possible; restarts clear both caches. If caching is later
   persisted, include egress mode and all search parameters in the key; never
   serve a result from the other egress mode after a switch. Native `WebSearch`
   bypasses MCP's cache: start with the 2-slot concurrency cap and in-flight
   deduplication, measure repeat-query rate, and add a short native TTL cache
   only if end-to-end tests show it still obeys the egress switch. Never cache
   degraded, empty, or failed responses.
3. Add Compose health checks for core and MCP and verify startup ordering.
   Keep LAN-only ports, firewall, and Caddy `remote_ip` guards intact. Keep
   `MCP_HTTP_HARDEN=false` only while there is no token; do not add a token
   without updating every client.
4. Add a `verify-stack.sh`-style smoke script covering: Tor proxy checks,
   search in both modes, `web_url_read` egress check, repeated-query cache
   behavior (full JSON marker), `/healthz` and `/health`, MCP Node version,
   optional `/metrics` summary, error-class handling, TinEye smoke test, and
   fail-closed behavior when Tor is stopped. Run it after every config, image,
   or switch-script change.
5. Update `/home/churl/searxng/AGENTS.md` and
   `/mnt/KDEBee/mcp/tools/README-searxng.md`:
   - exact enabled engine list and tested limitations;
   - Tor mode is default and fails closed; document the switch and direct-mode
     privacy warning;
   - correct the current claim that disabled engines cannot be requested if
     testing still shows otherwise, or change to the allowlist mechanism that
     actually removes them;
   - current MCP cache behavior, timeouts, health commands, and patched Node
     requirement;
   - explicit MCP cache/concurrency env values, no fan-out/HTML fallback/browser
     solvers, and the `response_format=json`/`result_detail=full` requirement
     for metadata;
   - engine enable semantics (`disabled` vs `inactive`), autocomplete backend
     pairing, and upstream suspension/retry defaults;
   - OpenMetrics access boundary and that log summaries never keep raw query
     URLs;
   - exact Clawde MCP public tool names and the native-search vs MCP-reader
     distinction.
6. Recheck the Tor `SocksPolicy` log message seen when testing from the host
   (`Denying socks connection from untrusted address 192.168.1.55`). This is
   expected because host tools must use `127.0.0.1:9050/9052`; document it in
   troubleshooting instead of treating it as a Tor failure. Add the correct
   loopback check commands.

Acceptance:

- One smoke script passes all checks in Tor mode and direct mode.
- No unused container is running; docs match observed behavior.
- A cold start and a switch toggle both leave the stack healthy.
- Engine-health helpers use only operator-only metrics and logs, never a
  Docker socket or a browser, and probes skip keyed/private engines unless
  opted in.

## Phase 5 — Agent-grade search quality

Goal: improve result quality for multi-step agent research after the basic
path is reliable and measured.

Tasks:

1. Start with deterministic result quality: canonical URL deduplication
   (normalize scheme/host/default port, drop fragment, reject non-http(s) and
   embedded credentials, keep functional query parameters), per-domain result
   cap, source engine/published date output, freshness ranking for
   `time_range`, and a small authority guard that prefers official docs and
   primary sources without hiding independent results. Merge engine names and
   query matches; do not reorder solely by cross-engine `score`, which is
   weighted (observed 2.0 to 11.0).
2. Add optional multi-query fan-out and weighted Reciprocal Rank Fusion (RRF)
   in Clawde's native search only if the Phase 0/Phase 2 benchmark shows
   headroom. It stays off by default and work is bounded:
   - accept at most 3-4 related queries (or a small depth), deduplicate
     normalized identical queries, and run with a 2-request semaphore under
     one overall deadline shared with the 2-slot client cap;
   - use per-query top-N lists, merge with weighted RRF, give a small
     consensus boost to URLs found by several queries, preserve engine
     provenance, and cap results per domain;
   - do not retry 429/CAPTCHA/timeouts per query; if the engine pool is
     degraded (fewer than 3 healthy general engines or a high unresponsive
     rate), skip fan-out and return the single-query result with diagnostics;
   - do not cache merged queries unless the egress mode is in the cache key;
     preserve strict mode and show partial failures.
   Do not add a separate parallel-search MCP or multiple model calls inside
   the tool.
3. Implement deterministic vertical routing only after Phase 2 data:
   obvious `site:` queries go to the general pool; code/docs/news/papers
   queries use tested categories or exact engine routes only after checking
   `/config` capabilities; explicit `categories`/`engines` always override
   automatic routing. Do not send filters an engine does not support.
4. Evaluate two optional local rerankers against the benchmark: a BM25F-style
   lexical reranker over title/snippet/domain, and a local embedding/reranker
   running on the LAN GPU (never an external API). Keep reranking disabled by
   default unless it improves top-3 relevance without breaking the latency
   budget. Keep the authority guard explicit and inspectable.
5. Make search-to-read a first-class workflow: search, then read the top 1-3
   results with `searxng_web_url_read` (Tor in Tor mode), using sections/
   character ranges and citing URLs. Keep `WebFetch` labeled as direct. Before
   adding more read tools, benchmark extraction and improve native `WebFetch`
   (and any shared HTML extractor) with the useful searxNcrawl ideas: prefer
   `main`/`article`, drop nav/footer/aside/forms/cookie banners, preserve code
   blocks, remove exact duplicate normalized sections, demote nested headings,
   and return final URL/status per page. A combined research tool or extra
   browser is justified only if agents measurably struggle with
   search-then-read.
6. If site-wide crawling is needed after that benchmark, evaluate an optional
   bounded crawl tool behind explicit gates: forced Tor egress verified with
   packet capture (searxNcrawl's browser config does not expose proxy settings,
   so an env proxy alone is not proof), stdio or loopback/private bind with
   auth and Host/Origin checks, no `storage_state` login cookies by default,
   same-domain/depth/page/time/output caps, and R4 allowlist filtering. Do not
   make it a second default search MCP. If clients other than Clawde need
   fan-out/RRF, expose the native ranking code as a small local wrapper and keep
   one implementation.

Acceptance:

- Benchmark shows improved top-3 relevance and answer coverage versus Phase 2,
  with a documented latency cost.
- No duplicate URLs; domain cap and source metadata are visible; strict mode
  still never falls through to a non-Tor backend.
- Extraction keeps main content and removes repeated boilerplate without
  losing code blocks or citations.
- Fan-out runs only with measured headroom, within the 2-call concurrency cap
  and deadline; it never retries 429/CAPTCHA, never adds an external search
  provider, and never serves cached results across egress modes.

## Phase 6 — Private sources and optional paid depth

Goal: extend agent capability without weakening the default privacy boundary.

- Evaluate a private/local index (for example a JSON engine or a local
  Meilisearch/Whoosh source) only after verifying SearXNG can bypass Tor for
  that private destination while keeping public engines on Tor. Never send
  internal URLs or confidential text through Tor or public search engines.
- Use paid Firecrawl only as an explicit depth/fallback choice with cost
  visibility. Do not make it the silent path for a Tor failure when strict
  privacy is desired.
- If keyed or paid search APIs are added to SearXNG, they must be an explicit
  operator choice, never an automatic Tor-failure fallback, and must stay out
  of automated probes/canaries.

## Issue coverage

| Issue | Phase |
| --- | --- |
| Clawde not wired to SearXNG/MCP | 3A, 3B |
| Native search ignores params/metadata; empty/degraded 200 treated as success | 3A (R2, R3) |
| Search settings env-only; env mirror in settings screen; effective settings ignored | 3A (R1) |
| Auto backend privacy fallback; WebFetch direct vs MCP Tor reader | 3A, 3B (R3) |
| MCP public names; Execute/Mutating gating; annotations dropped; duplicate tool disclosure | 3B (R4) |
| Partial engine failures with results misread as failures/success | 3A (R2) |
| Per-call HTTP client, fixed 20/30 s timeouts, long auto worst case | 3A (R2) |
| Tor on/off switch for both core and MCP | 1 |
| Tor privacy hardening and DNS-leak protection | 1 |
| Tor cold-start race and dormant wake behavior | 1 |
| Correlated all-engine timeouts and stale engine bans | 2, 3A |
| Uncurated 84-engine set; dead/slow engines including `purili` | 2 |
| Bing/DuckDuckGo disable decision | 2 |
| `default_lang` blank/auto | 2 |
| Categories/vertical routing assumptions | 2, 5 |
| MCP Node CVE-2026-143945 | 0 |
| Unused Valkey; RAM cache lifetime; native vs MCP cache scope | 4 |
| Health checks, smoke probes, documentation honesty | 0, 4 |
| Search-to-read workflow; rich result fields | 3A, 3B, 5 |
| Repeated/parallel search bursts; long MCP cache default | 2, 3A, 3B, 4, 5 |
| Hard-block cooldowns and no immediate retry | 2, 4 |
| Engine health/metrics/log classification without a dashboard | 0, 4 |
| Recommendation review: control panel, crawler, multi-query MCP | 0, 2, 4, 5 |
| Browser solvers/CAPTCHA bypass rejected | 2, 3B, 5 |
| Readability, section dedup, optional bounded crawl | 5 |
| Multi-query fan-out, RRF, domain diversity, authority guard, local reranker | 5 |
| Private/local engines and paid depth | 6 |

## First implementation slice

Start with Phase 0 plus the first half of Phase 1: patch the MCP Node
runtime and set its guardrail env values, snapshot the configs, add the
benchmark, apply the Tor leak guards and padding statement after
`--verify-config`, then build the `searxng-egress` switch and test both modes
end to end. Keep `/metrics` operator-only if enabled. Phase 2 engine
allowlisting and Phase 3A native-search refactor can then proceed in parallel:
3A is unit-testable against a local mock without waiting for the infrastructure
switch, but do not set Clawde's default to strict `preferredSearchBackend=
searxng` until Phase 0 and Phase 1 produce a healthy Tor baseline. Add Phase
3B's MCP server only after the patched runtime and permission/name behavior
are verified; keep native `WebSearch` as the default path. Do not deploy
`searxng-control`, `searxNcrawl`, or `searxng-mul-mcp`, and defer Phase 5
fan-out until the baseline shows headroom.

## Implementation status (2026-12-25)

Completed and verified on TheDrone:

- **Phase 0 / 1:** MCP image rebuilt locally on Node 22.24.0 (v2.15.0); Tor
  hardening (`ClientOnly`, `SafeSocks`, `SafeLogging`, padding), compose gateway
  wait, fixed compose subnet, and boot ordering drop-in; `searxng-egress`
  on/off/status with rollback and health/search validation; Tor restored as the
  selected mode and both containers healthy; metrics enabled with Basic auth
  and Caddy `/metrics*`/`/stats*` denial (`403`; core unauthenticated `401`).
- **Phase 2:** explicit 10-engine allowlist (`yahoo` weight 2, `bing`,
  `duckduckgo`, `fynd`, `rawweb`, `mwmbl`, `wikipedia` list+infobox,
  `wikicommons.images`, `tineye` 10s, `currency`); `default_lang: en`,
  autocomplete `wikipedia`; 6s/10s core timeouts, no retries, short bans and
  suspended-time classes; final reports in `/home/churl/searxng/reports/`
  (`final-tor` / `final-direct`: 8 benchmark outcomes, p50 ~1.05s / ~0.78s, no
  unresponsive engines; canary 94 / 87 results). TinEye via Tor MapAddress
  verified through MCP `reverse_image_search`.
- **Phase 3A (R1-R3, R5):** persisted top-level `preferredSearchBackend` and
  `searxngUrls` (array or single alias, project merge, env override), effective
  settings in `WebSearchTool` and settings-screen warning without env mirroring;
  typed SearXNG client with shared HTTP client, 6s/10s timeouts, 2-slot
  semaphore, in-flight coalescing, typed failure classes, healthy-empty vs
  degraded vs partial-result rules, canonical dedup/domain cap/authority+
  freshness ordering, extended query parameters, no fallthrough in strict mode;
  `/sources` reports endpoints/preference and warns that `auto` can leave Tor.
- **Phase 3B (R4) and guardrails:** MCP guardrails in compose (5-minute caches,
  2 in-flight, 30/min, no fan-out/HTML fallback/solvers/private URLs); exact
  tool names and annotations; per-server `tools` allowlist and user-origin
  `read_only_tools` preserved through config expansion/import/trust fingerprint;
  annotations preserved but never grant permission; read-only wrapper contract
  with per-call permission and network-isolation checks; project-origin
  `read_only_tools` ignored; tests cover filtering, duplicate-name resolution,
  Plan/headless behavior, and isolation.
- **Phase 4:** unused Valkey service/volume removed; comprehensive
  `/home/churl/searxng/scripts/verify-stack.sh` passes all checks in Tor and
  direct modes (Tor proxies, core search, MCP tools/list, full JSON + cached
  marker, mode-specific `web_url_read` IsTor, security/invalid-argument error
  classes, metrics/Caddy boundary, Node version, guardrails, TinEye); host docs
  `.env.example`, `/home/churl/searxng/AGENTS.md`, and
  `/mnt/KDEBee/mcp/tools/README-searxng.md` updated (including the expected
  `SocksPolicy` host-IP log and engine-filter behavior). Live Tor-stopped test:
  core search returned no usable content (7 unresponsive engines), MCP
  `web_url_read` failed, `searxng-egress on` refused without changing config,
  and search recovered after Tor restart without restarting core (same
  container ID).
- **Phase 5 partial:** deterministic ranking/dedup/metadata done in Phase 3A;
  native `WebFetch` now prefers `<main>`/`<article>`, strips nav/footer/aside/
  forms/cookie banners, preserves code blocks, deduplicates normalized sections,
  demotes headings, and returns final URL/status metadata. Real settings file
  set to strict `preferredSearchBackend: searxng` with
  `searxngUrls: ["http://192.168.1.55:8765"]` (backup kept; no MCP server added
  automatically).

Deferred / not verified:

- Phase 5 multi-query fan-out/RRF and local rerankers remain off by default and
  were not added: the single-query Tor baseline is healthy (~1s p50), but no
  relevance-headroom benchmark demonstrated a quality gain worth the added
  concurrency/deadline complexity. Automatic vertical routing was not added;
  explicit request parameters work. Bounded crawling, searxNcrawl, and extra
  browser tooling were not deployed per plan. Phase 6 private/local indexes and
  paid Firecrawl depth remain deferred; strict privacy never silently falls
  back to a paid/non-Tor backend.
- Cold boot/reboot timing and packet-capture proof were not repeated; the
  systemd drop-in and fixed gateway are in place, and live Tor-stop fail-closed
  plus recovery were verified with `verify-stack.sh`.

## Search modes and skills (2026-12-25)

- Native `WebSearch` accepts an optional `mode`: `auto` (default), `general`,
  `news`, `docs`, `images`, or `lookup`. `auto` picks a mode from the query with
  a fixed cue list; explicit filters (`time_range`, `categories`, `engines`)
  override mode defaults. `news` defaults `time_range` to `week` and orders by
  publication date; `docs` ranks documentation hosts first; `lookup` ranks
  Wikipedia first; `images` defaults to the `images` category and the
  `wikicommons.images,tineye` engines. Non-general SearXNG output is labeled
  `[via SearXNG] (mode: <mode>)`.
- Bundled skills `search-docs`, `search-news`, and `search-facts` wrap these
  modes into search-then-read workflows (WebFetch, or the MCP `web_url_read`
  reader in Tor mode) and are listed by `Skill` (`skill="list"`).

## Follow-up verification (2026-12-25)

- **Live headless agent turn (mock OpenAI-compatible provider, real SearXNG):**
  `WebSearch` appeared in the tool list, returned `[via SearXNG]` results
  (`is_error: false`), and the final answer completed. A local HTTPS proxy trap
  saw `api.firecrawl.dev` connections: none. In a TUI turn with the same mock
  provider, `/sources` reported `Last search backend used: searxng`,
  `Configured preference: searxng`, and the endpoint
  `http://192.168.1.55:8765`; footer showed `search:searxng`.
- **Finding from the live test:** the real `~/.clawde/settings.json` currently
  has `config.provider_configs.ollama.options.mode = "isolated"`. In this mode
  Clawde's network-isolation switch removes `WebSearch`/`WebFetch` regardless of
  the active provider, so the live test used a scratch copy with Ollama mode set
  to `online`. The real setting was left unchanged; set Ollama mode to online if
  native web search is wanted in normal sessions.
- **WebFetch extraction benchmark:** 8 live pages saved locally (SearXNG docs,
  Rust Book, Python tutorial, MDN caching, Wikipedia, GOV.UK, Rust blog, GitHub
  Docs), served on loopback to the real `WebFetchTool`. Mean main-token recall
  0.946; mean chrome-only token leak 0.188 (naive full body 1.000); code-token
  recall 1.000 on pages with `<pre>`; metadata and redirect checks passed on all
  8 pages; median loopback fetch+extract 84.7 ms. Two pages without
  `<main>`/`<article>` (Python tutorial, Rust blog) used the body fallback and
  leaked more chrome (0.81 and 0.11). Wikipedia's `<main>` included substantial
  navbox/chrome text and hit the 100k-character truncation (main recall 0.57,
  chrome leak 0.44).
- **Phase 5 recommendation:** do not add multi-query fan-out/RRF or rerankers
  yet. No top-3 relevance/answer-coverage benchmark shows headroom, and fan-out
  would add Tor requests and latency under the 2-slot cap. First fix the
  measured read-side gaps if Wikipedia/no-main pages are important (content
  extraction fallback and truncation), and only then build a relevance test set
  to measure fan-out or reranking gains.

## Network mode refactor (2026-12-25)

- Network policy is no longer owned by Ollama. `NetworkMode` lives in core as
  `offline` / `public` / `private` and persists at `config.networkMode`.
  Old values and the legacy Ollama-scoped key still resolve
  (`online` → `public`, `isolated` → `offline`), and a write clears the old
  keys.
- `public` keeps all network tools (today's `online`). `offline` blocks
  network-capable tools (today's `isolated`). `private` is online private
  search: `WebSearch` stays and is forced to strict SearXNG, ignoring `auto`,
  any preferred backend, and `PREFERRED_SEARCH_BACKEND`; `WebFetch`, shell,
  Agent, MCP, and every other network-capable tool are removed and rejected.
- Commands: `/online` (public), `/private`, `/offline`;
  `/ollama public|online`, `/ollama private`, `/ollama isolated|offline`.
  The `/ollama` screen Mode row cycles Public → Private → Offline, and the
  footer badge reads `net:public` / `net:private` / `net:offline`.
- TUI follow-up: `/network` (alias `/net`, also Alt+Shift+S) opens the Network
  & search panel to pick the mode, web search backend, and SearXNG endpoints
  in place; the `/settings` screen has a Network mode row, and private mode
  shows `search:searxng (strict)` in the footer. Headless `/network` supports
  `status`, `public|private|offline`, `backend <name>`, and
  `searxng <urls|clear>`.
- Ollama remains only the inference backend. Clawde sets per-request Ollama
  options and `keep_alive`, and preloads/unloads models; it does not edit the
  Ollama server's env, systemd unit, or Modelfiles.
- Follow-up (same day): an MCP server can opt into private mode with
  `allowInPrivate: true` (alias `private`). Such a server starts in private
  mode and its tools (`<server>_<tool>`) pass the private-mode gate; other MCP
  servers stay stopped, and offline mode ignores the flag. The flag is part of
  the project-MCP trust fingerprint. `scripts/probes/network-mode-search-probe.py`
  covers private fail-closed vs public fallback headless against real Ollama.
