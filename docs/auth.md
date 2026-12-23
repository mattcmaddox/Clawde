# Clawde Authentication Guide

Clawde needs credentials to call the Anthropic API (or another provider's
API). This document covers every supported authentication method, multi-account
profile switching, how tokens are stored, how to check and clear credentials,
and how to authenticate with non-Anthropic providers.

---

## Authentication Methods

Clawde checks for credentials in the following priority order:

1. `--api-key` flag (highest priority, session-only)
2. `api_key` field in `~/.clawde/settings.json`
3. `ANTHROPIC_API_KEY` environment variable
4. Tokens for the **active Anthropic profile** under
   `~/.clawde/accounts/anthropic/<id>/oauth_tokens.json`
5. Legacy `~/.clawde/oauth_tokens.json` (auto-migrated to a profile on first
   read)

The first non-empty credential found is used. Provider-specific credentials
(OpenAI, Google, etc.) follow the same pattern but use their own environment
variables and provider config entries.

Codex (OpenAI ChatGPT subscription) accounts follow a parallel system —
multiple profiles stored under `~/.clawde/accounts/codex/<id>/`, with the
active profile selected via the account registry.

---

## Method 1: API Key

The simplest and most reliable authentication method is a direct API key from
the Anthropic Console.

### Get an API key

1. Log in to [console.anthropic.com](https://console.anthropic.com).
2. Navigate to **Settings > API Keys**.
3. Click **Create Key** and copy the generated `sk-ant-...` key.

### Configure the key

**Option A: Environment variable (recommended)**

Set `ANTHROPIC_API_KEY` in your shell profile. This keeps the key out of any
configuration files that might be committed to version control.

```bash
# Add to ~/.bashrc or ~/.zshrc
export ANTHROPIC_API_KEY="sk-ant-api03-..."
```

On Windows (Command Prompt, permanent):

```cmd
setx ANTHROPIC_API_KEY "sk-ant-api03-..."
```

On Windows (PowerShell profile):

```powershell
$env:ANTHROPIC_API_KEY = "sk-ant-api03-..."
# To persist it:
[System.Environment]::SetEnvironmentVariable("ANTHROPIC_API_KEY","sk-ant-api03-...","User")
```

**Automatic import from environment variables (free mode)**

When a free-mode upstream (Groq, Cerebras, Google, etc.) succeeds
using a key from its environment variable and nothing is stored for it yet,
Clawde persists that key into `~/.clawde/auth.json` automatically. This keeps
the TUI and future headless runs consistent — an env-only key that works on
the command line also shows up in `/keys` after its first successful use. Set `persist_env_keys: false` is not required; the
import only ever writes a key that was already used successfully.

**Corrupt `auth.json` handling**

If `~/.clawde/auth.json` becomes unreadable or partially corrupt, Clawde does
not silently drop your keys:

- Both `credentials` and `keys` are optional fields, so a file with only one
  of them loads normally.
- Whichever entries still parse are recovered; only the broken ones are
  dropped, with a reason logged.
- The original file is backed up as `auth.json.corrupt-<timestamp>` before
  any overwrite, so recoverable keys are never destroyed.
- Errors surface in `/keys health` and in the no-key hint instead of a
  misleading `No API keys configured`.

**Option B: Settings file**

Store the key in `~/.clawde/settings.json`. Ensure the file has restricted
permissions on shared systems.

```json
{
  "config": {
    "api_key": "sk-ant-api03-..."
  }
}
```

**Option C: CLI flag (session-only)**

Pass the key directly for a single run. It is not persisted anywhere.

```bash
clawde --api-key "sk-ant-api03-..." "your prompt"
```

---

## Method 2: OAuth Login (Browser-based)

Clawde supports an OAuth 2.0 PKCE flow that authenticates through either
the Anthropic Console or Claude.ai in your browser.

> **Important:** The OAuth client IDs in Clawde are registered to Anthropic's
> official Claude Code CLI application. Anthropic's authorization server may
> reject or misattribute OAuth requests originating from Clawde. The API key
> method is the recommended path for Clawde users.
>
> If OAuth login is attempted and fails, use Method 1 (API key) instead.

### Claude.ai flow (default)

```bash
clawde auth login
```

1. Clawde generates a PKCE code verifier and code challenge.
2. A temporary localhost HTTP server starts on a random port to receive the
   callback.
3. The authorization URL is printed to the terminal and Clawde attempts to
   open it in your default browser.
4. Complete the authorization in the browser (Claude.ai login page).
5. The browser redirects to `http://localhost:<port>/callback` with an
   authorization code.
6. Clawde exchanges the code for tokens via the token endpoint.
7. Tokens are saved under `~/.clawde/accounts/anthropic/<profile-id>/oauth_tokens.json`
   and the profile is registered as **active** in `~/.clawde/accounts.json`.

This flow produces a Bearer token (`user:inference` scope) used directly for
API calls.

### Console flow (creates an API key)

```bash
clawde auth login --console
```

This uses the Anthropic Console authorization endpoint. After token exchange,
Clawde calls the Console API to create a new API key, stores it in the
active profile's `oauth_tokens.json`, and uses it as a standard API key for
subsequent requests (not as a Bearer token).

### Naming the profile

Add `--label <name>` to give the new profile a human-friendly name (otherwise
the id is derived from the JWT email's local-part). This becomes the id you
use when running `clawde auth switch`:

```bash
clawde auth login --label work
clawde auth login --label personal
clawde auth switch personal
```

### Manual fallback

If the browser does not open automatically, Clawde prints the full
authorization URL. Copy and paste it into a browser. After you authorize,
paste the authorization code shown in the browser back into the terminal
when prompted.

---

## Multi-Account Profiles

Clawde stores **multiple named accounts per provider** and lets you switch
between them without re-logging-in. Supported providers today: **Anthropic**
(Claude.ai / Console) and **Codex** (OpenAI ChatGPT subscription).

This is useful for separating work and personal accounts, juggling
Pro/Max/Team plans, or testing against multiple organizations.

### On-disk layout

```
~/.clawde/
├── accounts.json                              # registry (active + metadata)
└── accounts/
    ├── anthropic/
    │   ├── work/oauth_tokens.json
    │   └── personal/oauth_tokens.json
    └── codex/
        └── work/codex_tokens.json
```

`accounts.json` schema (excerpt):

```json
{
  "version": 1,
  "providers": {
    "anthropic": {
      "active": "personal",
      "profiles": {
        "work":     { "id": "work",     "email": "dev@company.example",  "subscription_tier": "max", "added_at": "2026-05-25T19:00:00Z" },
        "personal": { "id": "personal", "email": "dev@personal.example", "subscription_tier": "pro", "added_at": "2026-05-25T19:05:00Z" }
      }
    },
    "codex": {
      "active": "work",
      "profiles": { "work": { "id": "work", "email": "dev@company.example" } }
    }
  }
}
```

### CLI

`clawde auth` and `clawde codex` are symmetric — same subcommands for both
providers:

```bash
# Add accounts (each login becomes its own profile)
clawde auth login                       # Claude.ai (default)
clawde auth login --console             # Console / API-key flow
clawde auth login --label work          # name the profile
clawde codex login                      # ChatGPT/Codex OAuth
clawde codex login --label personal

# Inspect
clawde auth status                      # show active Anthropic profile
clawde auth list                        # all Anthropic profiles
clawde codex list                       # all Codex profiles
clawde accounts                         # both at once (use --json for JSON)

# Switch the active account
clawde auth switch work
clawde codex switch personal

# Remove a stored profile
clawde auth remove work                 # delete profile + tokens dir
clawde codex remove personal

# Logout (clears tokens for the active profile)
clawde auth logout
clawde codex logout
```

`clawde auth status` and `clawde codex status` exit `0` when logged in and
`1` otherwise, so they can drive scripts:

```bash
if clawde codex status > /dev/null; then
  echo "Codex login present"
fi
```

### Slash commands

Inside the interactive REPL the same operations are available as slash
commands. These account commands target Anthropic unless `--codex` is passed; the
chat itself defaults to Free Mode (`free/auto`):

```
/login                          # OAuth login (Claude.ai)
/login --console                # API-key flow
/login --codex                  # add a Codex account
/login --label work             # name the new profile
/logout                         # clear active Anthropic credentials
/logout --codex                 # clear active Codex credentials
/logout --all                   # purge every stored Anthropic profile
/accounts                       # list every stored account
/switch personal                # set active Anthropic to "personal"
/switch --codex work            # set active Codex to "work"
```

`/accounts` lists every profile with a `*` next to the active one and shows
email and subscription tier when known.

### Identity detection

When you log in, Clawde decodes the JWT id_token (or access token for Codex)
to extract your email and provider-side account_id. If a stored profile
already matches that identity, the existing profile is refreshed instead of
a duplicate being created — re-logging-in the same account is idempotent.

### Backward compatibility

If you previously used Clawde (with the older single-file storage), your
existing tokens are auto-migrated on first read:

- `~/.clawde/oauth_tokens.json` → `~/.clawde/accounts/anthropic/<derived>/oauth_tokens.json`
- `~/.clawde/codex_tokens.json` → `~/.clawde/accounts/codex/<derived>/codex_tokens.json`

The legacy files are removed after a successful migration. No manual action
needed.

---

## Method 3: Device Code Flow

The device code flow (RFC 8628) is designed for headless or server
environments where opening a browser is not practical. Currently this flow
is used internally for GitHub Copilot authentication.

For headless environments without a Copilot subscription, the API key method
(Method 1) is the recommended approach. Set `ANTHROPIC_API_KEY` in the
environment before running Clawde in a CI/CD or server context.

```bash
# Headless / CI example
ANTHROPIC_API_KEY="sk-ant-..." clawde --print "summarize the last 10 commits"
```

---

## Token Storage

### Anthropic OAuth tokens (per profile)

Each Anthropic account profile has its own file:

```
~/.clawde/accounts/anthropic/<profile-id>/oauth_tokens.json
```

The file contains the access token, optional refresh token, expiry timestamp,
granted scopes, and account email. Example structure:

```json
{
  "access_token": "...",
  "refresh_token": "...",
  "expires_at_ms": 1700000000000,
  "scopes": ["user:inference", "user:profile"],
  "email": "you@example.com",
  "api_key": "sk-ant-..."
}
```

The active profile pointer lives in `~/.clawde/accounts.json` (see
[Multi-Account Profiles](#multi-account-profiles)). Files are written with
user-only permissions (`600` on Unix). Do not commit them to version control.

### Codex tokens (per profile)

```
~/.clawde/accounts/codex/<profile-id>/codex_tokens.json
```

Contains the OpenAI access token, refresh token, account_id, and expiry.

### Provider credential store

API keys for non-Anthropic providers without dedicated OAuth flows are stored in:

```
~/.clawde/auth.json
```

This file is keyed by provider ID and contains either an `api` credential
(plain key) or an `oauth` credential (access + refresh token pair):

```json
{
  "credentials": {
    "openai": { "type": "api", "key": "sk-..." },
    "github-copilot": {
      "type": "oauth",
      "access": "...",
      "refresh": "...",
      "expires": 1700000000
    }
  }
}
```

> **Note:** `~/.clawde/auth.json` is the multi-provider credential cache for
> simple API-key providers. It is **distinct** from `~/.clawde/accounts.json`,
> which is the multi-account registry for Anthropic/Codex OAuth profiles.

### Credential vault (`vault.json`)

Clawde treats `auth.json` and `vault.json` as **equal peer replicas** of one
credential set. `vault.json` has the same core JSON shape as `auth.json`
(`{ "credentials": {...}, "keys": {...} }`) and may additionally carry an
optional top-level `origin` field. Origin is informational metadata only; it
never grants ownership and never affects merging. An unknown or malformed
origin value is ignored without discarding credentials.

```json
{
  "origin": { "kind": "local", "path": "/home/you/.clawde/vault.json" },
  "credentials": { "openai": { "type": "api", "key": "sk-..." } },
  "keys": { "groq": ["gsk-...", "gsk-..."] }
}
```

A vault copy written from a remote pull records `{ "kind": "remote", "url":
"https://..." }` (embedded URL passwords are stripped from the metadata).
`auth.json` never includes `origin`.

1. **Publish (server side):** create or update credentials locally in
   `~/.clawde/auth.json`, then run `clawde vault init --encrypt` (alias
   `clawde vault publish --encrypt`) to publish an encrypted copy. It reads
   `auth.json`, the local plaintext `~/.clawde/vault.json`, and any existing
   publish copy, merges them commutatively, and writes the complete set to
   `~/.clawde/vault.json` (plaintext, mode `0600`), an encrypted
   `/var/www/clawde/vault.json` envelope (mode `0644`, Argon2id +
   XChaCha20-Poly1305) so a web server can serve it over HTTPS without
   exposing keys, and back to `auth.json` (plaintext, mode `0600`, no origin)
   when `auth.json` exists. The encryption password comes from
   `CLAWDE_VAULT_PASSWORD`, `CLAWDE_VAULT_PASSWORD_FILE`,
   `--vault-password-file PATH`, or a hidden terminal prompt. `clawde vault
   init` without `--encrypt` still writes a plaintext publish copy, but it
   refuses to replace an existing encrypted publish copy. Normal saves and
   pulls skip an encrypted publish copy, so rerun `clawde vault init --encrypt`
   after changing credentials. `auth.json` is kept, not renamed or
   removed. Override the publish target with `CLAWDE_VAULT_PUBLISH_PATH` and
  the local path with `CLAWDE_VAULT_PATH`.
2. **Pull (client side):** run `/password` in the TUI, enter the remote site
   name or host/path, and enter the vault password when the published copy is
   encrypted (leave the password blank for a plaintext vault served without
   auth), then optionally check
   `Save local copy` to create `~/.clawde/vault.json` when it is missing. After
   a successful pull, every existing plaintext `auth.json` and `vault.json`
   copy (auth, local vault, existing publish target) is rewritten with the
   same merged, non-duplicated set; an encrypted publish copy is skipped.
   Vault copies record the remote URL as their origin.

Clawde automatically loads the plaintext `~/.clawde/vault.json` at startup
alongside `~/.clawde/auth.json`, the existing publish copy, and any unlocked
remote vault, including when `auth.json` is missing or has no entries.
Loading is a commutative merge with no source priority:

- **Key pools:** the sorted union of every source's keys for the provider.
  Keys are trimmed and de-duplicated, so a key present in several places
  appears once. Whitespace-only slots are dropped.
- **Single credentials:** when two sources hold different single API keys for
  the same provider, both keys move into that provider's key pool so neither
  is lost. An API key and an OAuth credential for the same provider are both
  kept: OAuth stays in `credentials`, the API key joins `keys`. Two different
  OAuth credentials settle deterministically by value. A single API credential
  combines with an existing key pool for the same provider by joining that
  pool.
- **Saving and syncing:** every write persists the same complete canonical
  set to `auth.json` and to every existing `vault.json` copy (local and
  publish). No entry is vault-owned or auth-owned. Missing vault files are not
  created by normal saves; `/password`'s `Save local copy` checkbox and
  `clawde vault init` create them when requested. Local `vault.json` is
  plaintext only; encrypted local vaults are paused.

A remote `vault.json` is normally plaintext `auth.json` shape; a plaintext
vault served without auth needs no password. When the server uses basic auth,
the password field is the HTTP basic-auth password. A remote encrypted envelope (Argon2id
64 MiB, 3 passes, 1 lane, 16-byte salt + XChaCha20-Poly1305 with a fresh
24-byte nonce, header bound as AEAD associated data) is accepted and unlocked
with the vault password; publish one with `clawde vault init --encrypt`.
Local `auth.json` and `vault.json` stay plaintext only. Vault files are
written atomically; local `vault.json` and `auth.json` use mode `0600`, the
published copy uses mode `0644`.

Over SSH, paste the vault password with the terminal's paste shortcut
(Ctrl+Shift+V or right-click); the dialog's `Ctrl+V` reads only the system
clipboard of the machine running Clawde.

- **TUI:** `/password` opens the vault dialog. The URL field shows a fixed
  `https://` prefix; type only the host/path, which is pre-filled from
  `CLAWDE_VAULT_URL` or the remembered `config.vaultUrl` (a pasted full URL has
  its `https://` prefix stripped). A bare site name such as `mysite` expands to
  `https://mysite.duckdns.org/clawde/vault.json`. Only `https://` is accepted
  and the full URL is saved in settings. The password field is always masked
  and may be left blank for a plaintext vault served without auth.
  When a remote URL is entered, the dialog shows a `Save local copy` checkbox.
  Checked, it creates `~/.clawde/vault.json` if missing, merging rather than
  overwriting an existing local copy. Unchecked, a missing local vault stays
  missing; either way, every existing `auth.json` / `vault.json` copy is
  rewritten with the same merged set after the pull, and vault copies record
  the remote URL as origin. The URL is remembered in `settings.json`
  (`config.vaultUrl`); the password is never stored. Basic auth is supported
  either embedded in the URL as `user:pass@host/path` or via
  `CLAWDE_VAULT_BASIC_AUTH=user:pass`. Closing the dialog while it is pulling
  cancels the attempt.
- **Headless/automation:** unlock a remote vault with `CLAWDE_VAULT_PASSWORD`
  (or `CLAWDE_VAULT_PASSWORD_FILE`, or `--vault-password-file <path>`) plus
  `CLAWDE_VAULT_URL`; a remembered `config.vaultUrl` is used when the env URL
  is unset. After a successful headless unlock, the unlocked set is merged and
  every existing `auth.json` / `vault.json` copy is rewritten with the same
  complete set, and vault copies record the remote URL as origin. Without a
  remote URL, the local plaintext `vault.json` loads automatically with
  `auth.json`, so no password is needed. A missing local vault is a no-op for
  env-only unlock and an error for an explicit password file with no URL.
- **Terminal commands:**

  ```bash
  clawde vault status                        # show status, local and publish paths
  clawde vault init                          # merge auth/local/publish and rewrite all three
  clawde vault init --encrypt                # write an encrypted publish copy; local files stay plaintext
  clawde vault publish                       # alias for init
  CLAWDE_VAULT_PASSWORD='...' clawde vault status
  ```

  `/password status` and `/password lock` are also available as slash commands;
  `/password lock` drops the unlocked in-memory vault (a saved local
  `~/.clawde/vault.json` still loads automatically).

---

## Checking Authentication Status

```bash
clawde auth status
```

Prints a human-readable summary:

```
Logged in.
  API provider: Anthropic
  Login method: API Key
  Billing mode: API
  Key source:   ANTHROPIC_API_KEY
```

For machine-readable output:

```bash
clawde auth status --json
```

Example JSON output:

```json
{
  "loggedIn": true,
  "authMethod": "api_key",
  "apiProvider": "Anthropic",
  "billing": "API",
  "apiKeySource": "ANTHROPIC_API_KEY"
}
```

The exit code is `0` when logged in, `1` when not logged in. This makes
`auth status` suitable for scripting:

```bash
if clawde auth status > /dev/null 2>&1; then
  echo "credentials present"
fi
```

---

## Logging Out

By default, `logout` removes the **active** account's tokens and drops that
profile from the registry; other stored profiles are untouched, so a stored
secondary profile becomes the candidate for next selection.

```bash
# Remove the active Anthropic profile
clawde auth logout

# Remove the active Codex profile
clawde codex logout

# Or from inside the REPL
/logout
/logout --codex
```

To purge every stored profile for a provider (and clear any API key in
`settings.json`):

```
/logout --all          # Anthropic
/logout --codex --all  # Codex
```

API keys set via environment variables are not affected by `logout`; remove
them from your shell profile manually.

To delete a specific stored profile without making it active first:

```bash
clawde auth remove work
clawde codex remove personal
```

---

## Token Refresh

When Clawde loads OAuth tokens for the active profile and the access token
is expired, it automatically attempts a silent refresh:

1. A `POST` request is sent to the provider's token endpoint with the stored
   refresh token.
2. If successful, the new access token (and optionally a new refresh token)
   is written back to the same per-profile token file.
3. The refreshed token is used for the current session.

If the refresh fails (network error, expired refresh token, revoked grant),
Clawde falls back to any configured API key. If no API key is available,
authentication fails and you must run `clawde auth login` (optionally with
`--label <name>` to reuse a profile id) again.

---

## Multiple Providers

Clawde supports simultaneous configuration of credentials for multiple
providers. Each provider looks for credentials in this order:

1. `api_key` in the provider's entry under `providers` in `settings.json`
2. The provider-specific environment variable (see table below)
3. The credential stored in `~/.clawde/auth.json`

### Provider environment variables

| Provider | Environment variable |
|----------|---------------------|
| `anthropic` | `ANTHROPIC_API_KEY` |
| `openai` | `OPENAI_API_KEY` |
| `google` | `GOOGLE_API_KEY` |
| `groq` | `GROQ_API_KEY` |
| `cerebras` | `CEREBRAS_API_KEY` |
| `deepseek` | `DEEPSEEK_API_KEY` |
| `xai` | `XAI_API_KEY` |
| `openrouter` | `OPENROUTER_API_KEY` |
| `togetherai` | `TOGETHER_API_KEY` |
| `perplexity` | `PERPLEXITY_API_KEY` |
| `cohere` | `COHERE_API_KEY` |
| `deepinfra` | `DEEPINFRA_API_KEY` |
| `venice` | `VENICE_API_KEY` |
| `github-copilot` | `GITHUB_TOKEN` |
| `azure` | `AZURE_API_KEY` |
| `huggingface` | `HF_TOKEN` |
| `nvidia` | `NVIDIA_API_KEY` |

### Example: multiple providers in settings.json

```json
{
  "providers": {
    "anthropic": {
      "api_key": null,
      "enabled": true
    },
    "openai": {
      "api_key": "sk-...",
      "enabled": true
    },
    "ollama": {
      "api_base": "http://gpu-host.example:11434",
      "enabled": true
    },
    "openrouter": {
      "api_key": "sk-or-...",
      "enabled": true,
      "models_whitelist": ["anthropic/claude-sonnet-4", "openai/gpt-4o"]
    }
  }
}
```

Switch providers at runtime:

```bash
# Use OpenAI for this session
clawde --provider openai --model gpt-4o "your prompt"

# Use a remote GPU Ollama model (no API key needed)
OLLAMA_HOST=http://gpu-host.example:11434 clawde --provider ollama --model llama3.2 "your prompt"

# Or via environment variable
CLAWDE_PROVIDER=google clawde "your prompt"
```

---

## Remote GPU Models (No API Key)

Remote model servers such as Ollama require no API key, but Clawde requires an
explicit non-loopback endpoint and never connects to a local Ollama CPU server.

**Ollama on a remote GPU host:**

```bash
# Point Clawde at the remote GPU Ollama server
OLLAMA_HOST=http://gpu-host.example:11434 \
  clawde --provider ollama --model llama3.2
```

**LM Studio:**

```bash
# Start the LM Studio local server (default port 1234)
clawde --provider lmstudio
```

**llama.cpp server:**

```bash
clawde --provider llamacpp --api-base http://localhost:8080
```

---

## Security Recommendations

- Store API keys in environment variables or a secrets manager rather than in
  `settings.json`, especially on shared or CI systems.
- Restrict permissions on `~/.clawde/` to your user only:
  ```bash
  chmod 700 ~/.clawde
  chmod 700 ~/.clawde/accounts
  chmod 600 ~/.clawde/accounts.json
  chmod 600 ~/.clawde/auth.json
  chmod 600 ~/.clawde/settings.json
  find ~/.clawde/accounts -type f -name '*tokens.json' -exec chmod 600 {} +
  ```
  Clawde already sets `0600` on `accounts.json` automatically on Unix; the
  command above is the belt-and-braces version that also covers the per-
  profile token files.
- Do not commit `~/.clawde/` to version control.
- Add `.clawde/` to your project's `.gitignore` to prevent accidentally
  committing project-level settings files that may contain keys.
- Rotate API keys periodically from the Anthropic Console.
- Use `clawde auth logout` on shared machines before logging out of your
  user session.
