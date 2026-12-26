# Model Context Protocol (MCP)

The Model Context Protocol is a JSON-RPC 2.0 based protocol for connecting Clawde to external tool, resource, and prompt servers. MCP servers extend what the agent can do without modifying Clawde itself — they can expose file systems, databases, APIs, browser automation, and anything else that can be wrapped in a tool.

---

## What MCP Is

MCP defines three primitives a server can offer:

- **Tools** — callable functions the model can invoke (analogous to built-in tools like `Bash` or `Read`)
- **Resources** — URI-addressable data sources the model can read
- **Prompts** — reusable prompt templates the server exposes

Clawde discovers tools, resources, and prompts from connected MCP servers during the handshake phase and wraps them as native `Tool` instances (via `McpToolWrapper`), making them transparent to the query loop.

---

## Transports

MCP servers communicate over one of two transports:

### stdio (subprocess)

The default transport. Clawde spawns the server as a child process and communicates over its stdin/stdout using newline-delimited JSON-RPC 2.0.

```json
{
  "name": "filesystem",
  "command": "npx",
  "args": ["-y", "@modelcontextprotocol/server-filesystem", "/home/user/projects"],
  "type": "stdio"
}
```

### HTTP / SSE

For servers running as standalone HTTP services. The `url` field is required; `command` and `args` are omitted.

```json
{
  "name": "remote-tools",
  "url": "https://mcp.example.com/sse",
  "type": "http"
}
```

The `type` field defaults to `"stdio"` when omitted.

---

## McpServerConfig Fields

Each entry in the `mcpServers` / `mcp_servers` array (or the `config.mcp_servers` list) is an `McpServerConfig` object:

| Field | Type | Required | Description |
|---|---|---|---|
| `name` | string | Yes | Unique identifier for the server in this session |
| `command` | string | Stdio only | Executable to launch (e.g. `"npx"`, `"uvx"`, `"python"`) |
| `args` | array of strings | No | Arguments passed to `command` |
| `env` | object | No | Extra environment variables set for the child process |
| `url` | string | HTTP only | Full URL of the SSE endpoint |
| `type` | string | No | Transport type: `"stdio"` (default) or `"http"` |
| `tools` | array of strings | No | Exact remote tool names to expose; empty means all. Applies to user- and project-origin servers and is checked when bindings are built. |
| `read_only_tools` | array of strings | No | Exact remote tool names granted read-only permission without approval. Honored only when the server origin is User; project-origin servers ignore it. `readOnlyTools` is accepted as an alias. |
| `allow_in_private` | boolean | No | Allow this server to start and expose its tools in network `private` mode. Default `false`, because private mode blocks network-capable tools. `allowInPrivate` is accepted as an alias, and `private` as a shorter alias. Offline mode ignores it. |

---

## Environment Variable Expansion

All string fields in `McpServerConfig` (`command`, `args`, `env` values, `url`) support shell-style variable expansion before the server is launched.

**Supported syntax:**

| Pattern | Behaviour |
|---|---|
| `${VAR_NAME}` | Substituted with the value of `VAR_NAME` from the process environment. If the variable is not set, the placeholder is left unchanged. |
| `${VAR_NAME:-default}` | Substituted with `VAR_NAME` if set; falls back to `default` if not set. |

**Example:**

```json
{
  "name": "my-server",
  "command": "npx",
  "args": ["-y", "my-mcp-server", "--token", "${MY_API_TOKEN:-demo}"],
  "env": {
    "DATA_DIR": "${HOME:-/tmp}/my-server-data"
  }
}
```

If `MY_API_TOKEN` is not set, `"demo"` is passed as the token. If `HOME` is set, `DATA_DIR` resolves to e.g. `/home/user/my-server-data`.

---

## Configuring MCP Servers in settings.json

Add servers to the `config.mcp_servers` array in `~/.clawde/settings.json`:

```json
{
  "config": {
    "mcp_servers": [
      {
        "name": "filesystem",
        "command": "npx",
        "args": ["-y", "@modelcontextprotocol/server-filesystem", "${HOME}/projects"],
        "type": "stdio"
      },
      {
        "name": "github",
        "command": "npx",
        "args": ["-y", "@modelcontextprotocol/server-github"],
        "env": {
          "GITHUB_PERSONAL_ACCESS_TOKEN": "${GITHUB_TOKEN}"
        },
        "type": "stdio"
      },
      {
        "name": "remote-api",
        "url": "https://mcp.example.com/sse",
        "type": "http"
      }
    ]
  }
}
```

Project-level MCP servers can be added to a `.clawde/settings.json` in your project root. Project settings take precedence over global settings.

---

## Tool Allowlists and Read-Only Tools

Clawde exposes each discovered MCP tool under the exact public name
`<server>_<remote_tool>`. Bindings keep the public name and remote name
separately, so execution never parses the public name. Example: a server named
`searxng` exposing `web_url_read` is `searxng_web_url_read`.

```json
{
  "name": "searxng",
  "url": "http://192.168.1.55:3008/mcp",
  "type": "http",
  "tools": ["web_url_read"],
  "read_only_tools": ["web_url_read"]
}
```

- `tools` filters the tool bindings at discovery/refresh time. Use it to hide
  duplicate search/suggestion tools and expose only a page reader. Filtering
  happens before duplicate-public-name validation, so narrowing one ambiguous
  server can resolve a collision.
- `read_only_tools` is an explicit user-origin grant. An MCP server's
  `readOnlyHint`/other annotations are preserved on `McpTool.annotations` for
  diagnostics but **never** grant read-only permission on their own. A
  project-origin config (`.clawde/settings.json`) ignores `read_only_tools`.
- Declared read-only tools report `PermissionLevel::ReadOnly` and a read-only
  contract (`ReadOnly`, idempotent, retry-safe, no approval requirement,
  network scope). They still run the per-call permission check and the
  network-isolation check, so offline sessions block them, and private network
  mode blocks MCP tools unless the server sets `allowInPrivate: true`. Plan mode and headless `Default` mode allow declared read-only tools;
  undeclared MCP tools remain `Execute`/`Mutating` and are denied in Plan mode
  and prompt in interactive sessions.
- Tool policy changes (`tools`, `read_only_tools`, `allow_in_private`) are part
  of the project-MCP trust fingerprint, so a project server cannot widen its
  policy after approval without a new prompt.
- Never add a global `allowed_tools` allowlist just to expose MCP tools; it is
  a whole-session hard filter, not an MCP-only filter.

### Native search vs MCP reader

Native `WebSearch` is the default search path and uses the persisted
`preferredSearchBackend` / `searxngUrls` settings (or environment overrides).
Use native search for ordinary queries. When a SearXNG MCP server is connected,
use `searxng_web_url_read` for page reads that must follow the MCP server's
Tor egress, and request `response_format="json"` and `result_detail="full"`
when using `searxng_web_search` so answers, infoboxes, and unresponsive-engine
diagnostics are preserved. Recorded results show `"cached": true` within the
MCP cache TTL (5 minutes with the hardened runtime).

`WebFetch` is direct and does not automatically use Tor. With a URL-reader
proxy, DNS resolution happens at the proxy, so the client-side SSRF check
cannot see the resolved address; keep the egress/firewall boundary and leave
private URLs disabled.

In network `private` mode, MCP servers do not start by default. To keep the
SearXNG page reader available for private search, opt that one server in:

```json
{
  "name": "searxng",
  "url": "http://192.168.1.55:3008/mcp",
  "type": "http",
  "tools": ["web_url_read"],
  "read_only_tools": ["web_url_read"],
  "allowInPrivate": true
}
```

Every other MCP server stays stopped in private mode unless it also sets
`allowInPrivate: true`. Each call still passes the normal permission check.
Switching network mode at runtime (`/network`, `/online`, `/private`,
`/offline`, or the `/settings` Network mode row) reconnects the MCP runtime so
the started servers match the new mode.

## The /mcp Command

Use `/mcp` inside an interactive session to inspect and manage MCP servers at runtime.

```
/mcp                     — show status of all configured servers
/mcp status              — same as above
/mcp connect <name>      — connect to a server by name
/mcp disconnect <name>   — disconnect a server
/mcp restart <name>      — disconnect then reconnect a server
```

The status display shows the connection state and discovered tool count for each server:

```
filesystem     connected (12 tools)
github         connected (8 tools)
remote-api     failed – connection refused (retry in 30s)
```

---

## MCP Tools Available to the Model

Two built-in tools let the model interact with MCP resources directly:

### ListMcpResources

Lists all resources available across connected MCP servers. Optionally filters by server name.

**Input schema:**

```json
{
  "server_name": "filesystem"   // optional — omit to list resources from all servers
}
```

### ReadMcpResource

Reads a specific resource by server name and URI.

**Input schema:**

```json
{
  "server_name": "filesystem",
  "uri": "file:///home/user/projects/README.md"
}
```

Use `ListMcpResources` to discover available URIs before calling `ReadMcpResource`.

In addition to these, every tool that an MCP server exposes is automatically available to the model under its declared name (wrapped transparently by `McpToolWrapper`).

---

## Reconnection with Exponential Backoff

When an MCP server disconnects or fails to connect, Clawde starts a background reconnection loop automatically:

- Initial retry delay: **1 second**
- Backoff factor: **2x** after each failed attempt
- Maximum delay: **60 seconds**

The loop exits as soon as the server connects successfully. A new loop can be started again if the server disconnects again later. The `/mcp restart <name>` command cancels any running loop and starts a fresh connection attempt immediately.

Server statuses during reconnection:

| Status | Meaning |
|---|---|
| `Connected` | Active connection; reports tool count |
| `Connecting` | Connection attempt in progress |
| `Disconnected` | Cleanly disconnected or not yet attempted |
| `Failed` | Last attempt failed; retry scheduled |

---

## Popular MCP Servers

### Official Anthropic / MCP reference servers

```json
{
  "name": "filesystem",
  "command": "npx",
  "args": ["-y", "@modelcontextprotocol/server-filesystem", "/path/to/allow"],
  "type": "stdio"
}
```

```json
{
  "name": "github",
  "command": "npx",
  "args": ["-y", "@modelcontextprotocol/server-github"],
  "env": {
    "GITHUB_PERSONAL_ACCESS_TOKEN": "${GITHUB_TOKEN}"
  },
  "type": "stdio"
}
```

```json
{
  "name": "postgres",
  "command": "npx",
  "args": ["-y", "@modelcontextprotocol/server-postgres", "${DATABASE_URL}"],
  "type": "stdio"
}
```

```json
{
  "name": "brave-search",
  "command": "npx",
  "args": ["-y", "@modelcontextprotocol/server-brave-search"],
  "env": {
    "BRAVE_API_KEY": "${BRAVE_API_KEY}"
  },
  "type": "stdio"
}
```

### Python-based servers (via uvx)

```json
{
  "name": "git",
  "command": "uvx",
  "args": ["mcp-server-git", "--repository", "${PWD}"],
  "type": "stdio"
}
```

```json
{
  "name": "sqlite",
  "command": "uvx",
  "args": ["mcp-server-sqlite", "--db-path", "${HOME}/data.db"],
  "type": "stdio"
}
```

### Local HTTP server

```json
{
  "name": "my-local-mcp",
  "url": "http://localhost:3001/sse",
  "type": "http"
}
```

---

## Complete settings.json Example

```json
{
  "config": {
    "mcp_servers": [
      {
        "name": "filesystem",
        "command": "npx",
        "args": [
          "-y",
          "@modelcontextprotocol/server-filesystem",
          "${HOME}/projects",
          "${HOME}/documents"
        ],
        "type": "stdio"
      },
      {
        "name": "github",
        "command": "npx",
        "args": ["-y", "@modelcontextprotocol/server-github"],
        "env": {
          "GITHUB_PERSONAL_ACCESS_TOKEN": "${GITHUB_TOKEN}"
        },
        "type": "stdio"
      }
    ]
  }
}
```
