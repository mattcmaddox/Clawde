//! Language Server Protocol client.
//!
//! Implements the client side of the LSP JSON-RPC protocol over the LSP
//! server's stdin/stdout.  Each [`LspClient`] manages one server process;
//! [`LspManager`] tracks a collection of clients keyed by server name.
//!
//! # Protocol overview
//! Messages are framed with a `Content-Length` HTTP-style header:
//! ```text
//! Content-Length: <N>\r\n
//! \r\n
//! <N bytes of UTF-8 JSON>
//! ```
//! The server sends the same framing back on its stdout.
//!
//! The extended method surface and the built-in server table are adapted from
//! OpenCodeRust (ChrisFeldmeier/OpenCodeRust, MIT) and IronCode
//! (KSD-CO/IronCode, MIT); see the repository `NOTICE` file for donor commits
//! and license terms.

use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{oneshot, Mutex};

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Configuration for a single LSP server process.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LspServerConfig {
    /// Display name, e.g. "rust-analyzer"
    pub name: String,
    /// Path or name of the server binary, e.g. "rust-analyzer"
    pub command: String,
    /// Command-line arguments passed to the server binary
    pub args: Vec<String>,
    /// Glob patterns that activate this server, e.g. `["*.rs", "*.toml"]`
    pub file_patterns: Vec<String>,
    /// Optional server-specific initialization options (passed in LSP `initialize`)
    pub initialization_options: Option<serde_json::Value>,
    /// Map of file extension (e.g. `.rs`) to LSP language identifier (e.g.
    /// `rust`).  Used to supply `textDocument/didOpen::languageId` and to
    /// route files to the right server.
    #[serde(default)]
    pub extension_to_language: HashMap<String, String>,
    /// Optional extra environment variables for the server process.
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// Directory or file markers used to find the server's project root.
    #[serde(default)]
    pub root_markers: Vec<String>,
}

/// Build a [`LspServerConfig`] from the compact built-in server table shape.
/// Extensions are normalized to a leading dot and mapped to `*.ext` file
/// patterns; `extra_patterns` adds exact file names such as `Dockerfile`.
fn server_config(
    name: &str,
    command: &str,
    args: &[&str],
    extensions: &[(&str, &str)],
    root_markers: &[&str],
    extra_patterns: &[&str],
) -> LspServerConfig {
    let mut extension_to_language = HashMap::new();
    let mut file_patterns = Vec::new();
    for (ext, language) in extensions {
        let normalized = if ext.starts_with('.') {
            (*ext).to_string()
        } else {
            format!(".{ext}")
        };
        extension_to_language.insert(normalized.clone(), (*language).to_string());
        let pattern = format!("*{normalized}");
        if !file_patterns.contains(&pattern) {
            file_patterns.push(pattern);
        }
    }
    for pattern in extra_patterns {
        if !file_patterns.iter().any(|existing| existing == pattern) {
            file_patterns.push((*pattern).to_string());
        }
    }
    LspServerConfig {
        name: name.to_string(),
        command: command.to_string(),
        args: args.iter().map(|arg| arg.to_string()).collect(),
        file_patterns,
        initialization_options: None,
        extension_to_language,
        env: HashMap::new(),
        root_markers: root_markers.iter().map(|m| m.to_string()).collect(),
    }
}

impl LspServerConfig {
    /// Look up the LSP language identifier for `file_path`, falling back to
    /// `"plaintext"` when the extension is not mapped.
    pub fn language_for_file(&self, file_path: &str) -> String {
        let ext = Path::new(file_path)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_lowercase()))
            .unwrap_or_default();
        self.extension_to_language
            .get(&ext)
            .cloned()
            .unwrap_or_else(|| "plaintext".to_string())
    }

    // -----------------------------------------------------------------------
    // Default configurations for common language servers
    // -----------------------------------------------------------------------

    /// Default config for `rust-analyzer`.
    pub fn rust_analyzer_default() -> Self {
        server_config(
            "rust-analyzer",
            "rust-analyzer",
            &[],
            &[(".rs", "rust")],
            &["Cargo.toml", "Cargo.lock"],
            &[],
        )
    }

    /// Default config for TypeScript/JavaScript via `typescript-language-server`.
    pub fn typescript_default() -> Self {
        server_config(
            "typescript-language-server",
            "typescript-language-server",
            &["--stdio"],
            &[
                (".ts", "typescript"),
                (".tsx", "typescriptreact"),
                (".js", "javascript"),
                (".jsx", "javascriptreact"),
                (".mjs", "javascript"),
                (".cjs", "javascript"),
                (".mts", "typescript"),
                (".cts", "typescript"),
            ],
            &[
                "package-lock.json",
                "bun.lockb",
                "bun.lock",
                "pnpm-lock.yaml",
                "yarn.lock",
            ],
            &[],
        )
    }

    /// Default config for Python via `pylsp` (python-lsp-server).
    pub fn python_default() -> Self {
        server_config(
            "pylsp",
            "pylsp",
            &[],
            &[(".py", "python"), (".pyi", "python")],
            &[
                "pyproject.toml",
                "setup.py",
                "setup.cfg",
                "requirements.txt",
                "Pipfile",
                "pyrightconfig.json",
            ],
            &[],
        )
    }

    /// Default config for Go via `gopls`.
    pub fn go_default() -> Self {
        server_config(
            "gopls",
            "gopls",
            &[],
            &[(".go", "go")],
            &["go.mod", "go.work"],
            &[],
        )
    }

    /// Built-in language server table adapted from IronCode's server data.
    /// Primary language servers come first so `seed_with_defaults` picks them
    /// over servers that share extensions (linters, alternate Python servers).
    pub fn default_configs() -> Vec<Self> {
        let package_roots = &[
            "package-lock.json",
            "bun.lockb",
            "bun.lock",
            "pnpm-lock.yaml",
            "yarn.lock",
        ];
        vec![
            Self::rust_analyzer_default(),
            Self::typescript_default(),
            Self::python_default(),
            Self::go_default(),
            server_config(
                "clangd",
                "clangd",
                &["--background-index", "--clang-tidy"],
                &[
                    (".c", "c"),
                    (".h", "c"),
                    (".cpp", "cpp"),
                    (".cc", "cpp"),
                    (".cxx", "cpp"),
                    (".c++", "cpp"),
                    (".hpp", "cpp"),
                    (".hh", "cpp"),
                    (".hxx", "cpp"),
                    (".h++", "cpp"),
                ],
                &[
                    "compile_commands.json",
                    "compile_flags.txt",
                    ".clangd",
                    "CMakeLists.txt",
                    "Makefile",
                ],
                &[],
            ),
            server_config(
                "deno",
                "deno",
                &["lsp"],
                &[
                    (".ts", "typescript"),
                    (".tsx", "typescriptreact"),
                    (".js", "javascript"),
                    (".jsx", "javascriptreact"),
                    (".mjs", "javascript"),
                ],
                &["deno.json", "deno.jsonc"],
                &[],
            ),
            server_config(
                "vue-language-server",
                "vue-language-server",
                &["--stdio"],
                &[(".vue", "vue")],
                package_roots,
                &[],
            ),
            server_config(
                "svelte-language-server",
                "svelte-language-server",
                &["--stdio"],
                &[(".svelte", "svelte")],
                package_roots,
                &[],
            ),
            server_config(
                "astro-ls",
                "astro-ls",
                &["--stdio"],
                &[(".astro", "astro")],
                package_roots,
                &[],
            ),
            server_config(
                "ruby-lsp",
                "rubocop",
                &["--lsp"],
                &[
                    (".rb", "ruby"),
                    (".rake", "ruby"),
                    (".gemspec", "ruby"),
                    (".ru", "ruby"),
                ],
                &["Gemfile"],
                &[],
            ),
            server_config(
                "elixir-ls",
                "elixir-ls",
                &[],
                &[(".ex", "elixir"), (".exs", "elixir")],
                &["mix.exs", "mix.lock"],
                &[],
            ),
            server_config(
                "zls",
                "zls",
                &[],
                &[(".zig", "zig"), (".zon", "zig")],
                &["build.zig"],
                &[],
            ),
            server_config(
                "csharp-ls",
                "csharp-ls",
                &[],
                &[(".cs", "csharp")],
                &[".slnx", ".sln", ".csproj", "global.json"],
                &[],
            ),
            server_config(
                "fsautocomplete",
                "fsautocomplete",
                &[],
                &[
                    (".fs", "fsharp"),
                    (".fsi", "fsharp"),
                    (".fsx", "fsharp"),
                    (".fsscript", "fsharp"),
                ],
                &[".slnx", ".sln", ".fsproj", "global.json"],
                &[],
            ),
            server_config(
                "sourcekit-lsp",
                "sourcekit-lsp",
                &[],
                &[
                    (".swift", "swift"),
                    (".m", "objective-c"),
                    (".mm", "objective-cpp"),
                ],
                &["Package.swift", "*.xcodeproj", "*.xcworkspace"],
                &[],
            ),
            server_config(
                "jdtls",
                "jdtls",
                &[],
                &[(".java", "java")],
                &[
                    "pom.xml",
                    "build.gradle",
                    "build.gradle.kts",
                    ".project",
                    ".classpath",
                ],
                &[],
            ),
            server_config(
                "kotlin-language-server",
                "kotlin-language-server",
                &["--stdio"],
                &[(".kt", "kotlin"), (".kts", "kotlin")],
                &[
                    "settings.gradle",
                    "settings.gradle.kts",
                    "build.gradle",
                    "build.gradle.kts",
                    "gradlew",
                    "pom.xml",
                ],
                &[],
            ),
            server_config(
                "yaml-language-server",
                "yaml-language-server",
                &["--stdio"],
                &[(".yaml", "yaml"), (".yml", "yaml")],
                &[
                    ".yamllint",
                    ".yamllint.yaml",
                    ".yamllint.yml",
                    "package-lock.json",
                    "bun.lockb",
                    "bun.lock",
                    "pnpm-lock.yaml",
                    "yarn.lock",
                ],
                &[],
            ),
            server_config(
                "lua-language-server",
                "lua-language-server",
                &[],
                &[(".lua", "lua")],
                &[
                    ".luarc.json",
                    ".luarc.jsonc",
                    ".luacheckrc",
                    ".stylua.toml",
                    "stylua.toml",
                    "selene.toml",
                    "selene.yml",
                ],
                &[],
            ),
            server_config(
                "php-intelephense",
                "intelephense",
                &["--stdio"],
                &[(".php", "php")],
                &["composer.json", "composer.lock", ".php-version"],
                &[],
            ),
            server_config(
                "prisma",
                "prisma",
                &["language-server"],
                &[(".prisma", "prisma")],
                &[
                    "schema.prisma",
                    "prisma/schema.prisma",
                    "prisma",
                    "package.json",
                ],
                &[],
            ),
            server_config(
                "dart",
                "dart",
                &["language-server", "--lsp"],
                &[(".dart", "dart")],
                &["pubspec.yaml", "analysis_options.yaml"],
                &[],
            ),
            server_config(
                "ocaml-lsp",
                "ocamllsp",
                &[],
                &[(".ml", "ocaml"), (".mli", "ocaml")],
                &["dune-project", "dune-workspace", ".merlin", "opam"],
                &[],
            ),
            server_config(
                "bash-language-server",
                "bash-language-server",
                &["start"],
                &[
                    (".sh", "shellscript"),
                    (".bash", "shellscript"),
                    (".zsh", "shellscript"),
                    (".ksh", "shellscript"),
                ],
                &[".bashrc", ".bash_profile", ".profile"],
                &[],
            ),
            server_config(
                "terraform-ls",
                "terraform-ls",
                &["serve"],
                &[(".tf", "terraform"), (".tfvars", "terraform-vars")],
                &[".terraform.lock.hcl", "terraform.tfstate", "*.tf"],
                &[],
            ),
            server_config(
                "texlab",
                "texlab",
                &[],
                &[(".tex", "latex"), (".bib", "bibtex")],
                &[".latexmkrc", "latexmkrc", ".texlabroot", "texlabroot"],
                &[],
            ),
            server_config(
                "docker-langserver",
                "docker-langserver",
                &["--stdio"],
                &[(".dockerfile", "dockerfile")],
                &["Dockerfile"],
                &["Dockerfile"],
            ),
            server_config(
                "gleam",
                "gleam",
                &["lsp"],
                &[(".gleam", "gleam")],
                &["gleam.toml"],
                &[],
            ),
            server_config(
                "clojure-lsp",
                "clojure-lsp",
                &["listen"],
                &[
                    (".clj", "clojure"),
                    (".cljs", "clojure"),
                    (".cljc", "clojure"),
                    (".edn", "clojure"),
                ],
                &[
                    "deps.edn",
                    "project.clj",
                    "shadow-cljs.edn",
                    "bb.edn",
                    "build.boot",
                ],
                &[],
            ),
            server_config(
                "nixd",
                "nixd",
                &[],
                &[(".nix", "nix")],
                &["flake.nix", "default.nix", "shell.nix"],
                &[],
            ),
            server_config(
                "tinymist",
                "tinymist",
                &[],
                &[(".typ", "typst"), (".typc", "typst")],
                &["typst.toml"],
                &[],
            ),
            server_config(
                "haskell-language-server",
                "haskell-language-server-wrapper",
                &["--lsp"],
                &[(".hs", "haskell"), (".lhs", "haskell")],
                &["stack.yaml", "cabal.project", "hie.yaml", "*.cabal"],
                &[],
            ),
            server_config(
                "pyright",
                "pyright-langserver",
                &["--stdio"],
                &[(".py", "python"), (".pyi", "python")],
                &[
                    "pyproject.toml",
                    "setup.py",
                    "setup.cfg",
                    "requirements.txt",
                    "Pipfile",
                    "pyrightconfig.json",
                ],
                &[],
            ),
            server_config(
                "ty",
                "ty",
                &["server"],
                &[(".py", "python"), (".pyi", "python")],
                &[
                    "pyproject.toml",
                    "ty.toml",
                    "setup.py",
                    "setup.cfg",
                    "requirements.txt",
                    "Pipfile",
                    "pyrightconfig.json",
                ],
                &[],
            ),
            server_config(
                "oxlint",
                "oxlint",
                &["--lsp"],
                &[
                    (".ts", "typescript"),
                    (".tsx", "typescriptreact"),
                    (".js", "javascript"),
                    (".jsx", "javascriptreact"),
                    (".mjs", "javascript"),
                    (".cjs", "javascript"),
                    (".mts", "typescript"),
                    (".cts", "typescript"),
                    (".vue", "vue"),
                    (".astro", "astro"),
                    (".svelte", "svelte"),
                ],
                &[".oxlintrc.json", "package.json"],
                &[],
            ),
            server_config(
                "biome",
                "biome",
                &["lsp-proxy", "--stdio"],
                &[
                    (".ts", "typescript"),
                    (".tsx", "typescriptreact"),
                    (".js", "javascript"),
                    (".jsx", "javascriptreact"),
                    (".mjs", "javascript"),
                    (".cjs", "javascript"),
                    (".mts", "typescript"),
                    (".cts", "typescript"),
                    (".json", "json"),
                    (".jsonc", "jsonc"),
                    (".vue", "vue"),
                    (".astro", "astro"),
                    (".svelte", "svelte"),
                    (".css", "css"),
                    (".graphql", "graphql"),
                    (".gql", "graphql"),
                    (".html", "html"),
                ],
                &[
                    "biome.json",
                    "biome.jsonc",
                    "package-lock.json",
                    "bun.lockb",
                    "bun.lock",
                    "pnpm-lock.yaml",
                    "yarn.lock",
                ],
                &[],
            ),
        ]
    }
}

// ---------------------------------------------------------------------------
// Diagnostics
// ---------------------------------------------------------------------------

/// A single diagnostic emitted by an LSP server.
#[derive(Debug, Clone)]
pub struct LspDiagnostic {
    /// Workspace-relative or absolute file path
    pub file: String,
    /// 1-based line number
    pub line: u32,
    /// 1-based column number
    pub column: u32,
    pub severity: DiagnosticSeverity,
    pub message: String,
    /// The LSP server that produced this diagnostic (e.g. "rust-analyzer")
    pub source: Option<String>,
    /// Diagnostic code (e.g. "E0308"), if provided by the server
    pub code: Option<String>,
}

/// Severity level of a diagnostic, matching the LSP spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DiagnosticSeverity {
    Error = 1,
    Warning = 2,
    Information = 3,
    Hint = 4,
}

impl DiagnosticSeverity {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Information => "info",
            Self::Hint => "hint",
        }
    }

    fn from_lsp_int(n: u64) -> Self {
        match n {
            1 => Self::Error,
            2 => Self::Warning,
            3 => Self::Information,
            _ => Self::Hint,
        }
    }
}

// ---------------------------------------------------------------------------
// JSON-RPC framing helpers
// ---------------------------------------------------------------------------

async fn send_message(writer: &mut BufWriter<ChildStdin>, body: &str) -> anyhow::Result<()> {
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    writer.write_all(header.as_bytes()).await?;
    writer.write_all(body.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

async fn read_message(reader: &mut BufReader<ChildStdout>) -> anyhow::Result<serde_json::Value> {
    let mut content_length: usize = 0;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Err(anyhow::anyhow!("LSP server closed stdout"));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some(val) = trimmed.strip_prefix("Content-Length: ") {
            content_length = val.trim().parse()?;
        }
    }
    if content_length == 0 {
        return Err(anyhow::anyhow!("LSP message missing Content-Length header"));
    }
    let mut buf = vec![0u8; content_length];
    reader.read_exact(&mut buf).await?;
    Ok(serde_json::from_slice(&buf)?)
}

// ---------------------------------------------------------------------------
// LspClient
// ---------------------------------------------------------------------------

type PendingMap = Arc<DashMap<u64, oneshot::Sender<serde_json::Value>>>;

/// A running LSP client connected to a single server process.
pub struct LspClient {
    pub server_name: String,
    pub server_config: LspServerConfig,
    /// The child process handle; `None` after shutdown.
    process: Option<Child>,
    request_id: Arc<AtomicU64>,
    pending: PendingMap,
    /// Diagnostics indexed by URI.
    pub diagnostics: Arc<DashMap<String, Vec<LspDiagnostic>>>,
    is_initialized: bool,
    /// Shared writer — wrapped in a Mutex so `start_receiver_task` and the
    /// public `send_*` methods can both hold it.
    writer: Option<Arc<Mutex<BufWriter<ChildStdin>>>>,
    /// Last document version sent per URI; a second open sends `didChange`.
    document_versions: HashMap<String, i64>,
}

impl LspClient {
    /// Spawn the server process and return a connected client.  The I/O pump
    /// task is started in the background.
    pub async fn start(config: LspServerConfig) -> anyhow::Result<Self> {
        let mut cmd = Command::new(&config.command);
        cmd.args(&config.args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        // Inject environment variables
        for (k, v) in &config.env {
            cmd.env(k, v);
        }

        // On Windows, suppress the console window (CREATE_NO_WINDOW = 0x0800_0000).
        // tokio::process::Command exposes creation_flags() directly on Windows.
        #[cfg(target_os = "windows")]
        {
            cmd.creation_flags(0x0800_0000u32);
        }

        let mut child = cmd.spawn().map_err(|e| {
            anyhow::anyhow!("Failed to start LSP server '{}': {}", config.command, e)
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("LSP server stdin not available"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("LSP server stdout not available"))?;

        let pending: PendingMap = Arc::new(DashMap::new());
        let diagnostics: Arc<DashMap<String, Vec<LspDiagnostic>>> = Arc::new(DashMap::new());

        let writer = Arc::new(Mutex::new(BufWriter::new(stdin)));
        let pending_clone = pending.clone();
        let diagnostics_clone = diagnostics.clone();
        let server_name = config.name.clone();

        // Consume stderr in the background so the OS pipe buffer never fills up
        if let Some(stderr) = child.stderr.take() {
            let name = server_name.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!("[LSP SERVER {}] {}", name, line);
                }
            });
        }

        // I/O pump: reads messages from stdout and resolves pending requests
        // or stores incoming diagnostics.
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            loop {
                match read_message(&mut reader).await {
                    Ok(msg) => {
                        dispatch_incoming(msg, &pending_clone, &diagnostics_clone, &server_name);
                    }
                    Err(e) => {
                        tracing::debug!("LSP server {} reader exited: {}", server_name, e);
                        break;
                    }
                }
            }
        });

        Ok(Self {
            server_name: config.name.clone(),
            server_config: config,
            process: Some(child),
            request_id: Arc::new(AtomicU64::new(1)),
            pending,
            diagnostics,
            is_initialized: false,
            writer: Some(writer),
            document_versions: HashMap::new(),
        })
    }

    fn next_id(&self) -> u64 {
        self.request_id.fetch_add(1, Ordering::SeqCst)
    }

    /// Send a JSON-RPC request and wait for the matching response.
    async fn send_request_inner(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        let id = self.next_id();
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let body = serde_json::to_string(&msg)?;

        let (tx, rx) = oneshot::channel();
        self.pending.insert(id, tx);

        {
            let writer = self
                .writer
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("LSP client already shut down"))?;
            let mut w = writer.lock().await;
            send_message(&mut w, &body).await?;
        }

        let response = tokio::time::timeout(std::time::Duration::from_secs(30), rx)
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "LSP request '{}' timed out (server: {})",
                    method,
                    self.server_name
                )
            })?
            .map_err(|_| {
                anyhow::anyhow!(
                    "LSP request '{}' channel closed (server: {})",
                    method,
                    self.server_name
                )
            })?;

        if let Some(err) = response.get("error") {
            return Err(anyhow::anyhow!(
                "LSP error from {}: {}",
                self.server_name,
                err
            ));
        }
        Ok(response["result"].clone())
    }

    /// Send a JSON-RPC notification (fire-and-forget, no response expected).
    async fn send_notification_inner(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> anyhow::Result<()> {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let body = serde_json::to_string(&msg)?;
        let writer = self
            .writer
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("LSP client already shut down"))?;
        let mut w = writer.lock().await;
        send_message(&mut w, &body).await
    }

    /// Perform the LSP `initialize` / `initialized` handshake.
    pub async fn initialize(&mut self, root_uri: &str) -> anyhow::Result<()> {
        let params = json!({
            "processId": std::process::id(),
            "clientInfo": { "name": "clawde", "version": "1.0" },
            "rootUri": root_uri,
            "capabilities": {
                "textDocument": {
                    "publishDiagnostics": {
                        "relatedInformation": true,
                        "versionSupport": false,
                        "codeDescriptionSupport": false
                    },
                    "synchronization": {
                        "dynamicRegistration": false,
                        "willSave": false,
                        "willSaveWaitUntil": false,
                        "didSave": true
                    }
                },
                "workspace": {
                    "configuration": false,
                    "didChangeConfiguration": { "dynamicRegistration": false }
                }
            },
            "initializationOptions": self.server_config.initialization_options,
        });

        self.send_request_inner("initialize", params).await?;

        // Send the `initialized` notification to complete the handshake
        self.send_notification_inner("initialized", json!({}))
            .await?;

        self.is_initialized = true;
        tracing::debug!("LSP server '{}' initialized", self.server_name);
        Ok(())
    }

    /// Notify the server that a document has been opened, or send `didChange`
    /// with the next version when the document is already open on this client.
    pub async fn open_document(
        &mut self,
        uri: &str,
        language_id: &str,
        content: &str,
    ) -> anyhow::Result<()> {
        let previous_version = self.document_versions.get(uri).copied();
        let version = previous_version
            .map(|version| version.saturating_add(1))
            .unwrap_or(1);
        if previous_version.is_some() {
            self.change_document(uri, content, version).await?;
        } else {
            self.send_notification_inner(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": language_id,
                        "version": version,
                        "text": content,
                    }
                }),
            )
            .await?;
        }
        self.document_versions.insert(uri.to_string(), version);
        Ok(())
    }

    /// Notify the server that a document has been changed.
    pub async fn change_document(
        &mut self,
        uri: &str,
        content: &str,
        version: i64,
    ) -> anyhow::Result<()> {
        self.send_notification_inner(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": uri, "version": version },
                "contentChanges": [{ "text": content }],
            }),
        )
        .await
    }

    /// Notify the server that a document has been saved.
    #[allow(dead_code)]
    pub async fn save_document(&mut self, uri: &str) -> anyhow::Result<()> {
        self.send_notification_inner(
            "textDocument/didSave",
            json!({ "textDocument": { "uri": uri } }),
        )
        .await
    }

    /// Notify the server that a document has been closed.
    #[allow(dead_code)]
    pub async fn close_document(&mut self, uri: &str) -> anyhow::Result<()> {
        self.send_notification_inner(
            "textDocument/didClose",
            json!({ "textDocument": { "uri": uri } }),
        )
        .await?;
        self.document_versions.remove(uri);
        Ok(())
    }

    /// Get hover information at a position (1-based line/column).
    pub async fn hover(
        &self,
        uri: &str,
        line: u32,
        character: u32,
    ) -> anyhow::Result<Option<String>> {
        let result = self
            .send_request_inner(
                "textDocument/hover",
                text_document_position_params(uri, line, character),
            )
            .await?;

        if result.is_null() {
            return Ok(None);
        }

        // The result can be { contents: MarkupContent | MarkedString | MarkedString[] }
        let contents = &result["contents"];
        let text = if let Some(value) = contents.get("value").and_then(|v| v.as_str()) {
            // MarkupContent { kind, value }
            value.to_string()
        } else if let Some(s) = contents.as_str() {
            // Plain string
            s.to_string()
        } else if let Some(arr) = contents.as_array() {
            // Array of MarkedStrings
            arr.iter()
                .filter_map(|item| {
                    item.get("value")
                        .and_then(|v| v.as_str())
                        .or_else(|| item.as_str())
                })
                .collect::<Vec<_>>()
                .join("\n\n")
        } else {
            return Ok(None);
        };

        if text.trim().is_empty() {
            Ok(None)
        } else {
            Ok(Some(text))
        }
    }

    /// Get definition locations for a position (1-based line/column).
    /// Returns a list of `"file_path:line"` strings.
    pub async fn definition(
        &self,
        uri: &str,
        line: u32,
        character: u32,
    ) -> anyhow::Result<Vec<String>> {
        let result = self
            .send_request_inner(
                "textDocument/definition",
                text_document_position_params(uri, line, character),
            )
            .await?;

        Ok(extract_locations(&result))
    }

    /// Get type definition locations for a position (1-based line/column).
    pub async fn type_definition(
        &self,
        uri: &str,
        line: u32,
        character: u32,
    ) -> anyhow::Result<Vec<String>> {
        let result = self
            .send_request_inner(
                "textDocument/typeDefinition",
                text_document_position_params(uri, line, character),
            )
            .await?;
        Ok(extract_locations(&result))
    }

    /// Get implementation locations for a position (1-based line/column).
    pub async fn implementation(
        &self,
        uri: &str,
        line: u32,
        character: u32,
    ) -> anyhow::Result<Vec<String>> {
        let result = self
            .send_request_inner(
                "textDocument/implementation",
                text_document_position_params(uri, line, character),
            )
            .await?;
        Ok(extract_locations(&result))
    }

    /// Get completion items at a position (1-based line/column).
    pub async fn completion(
        &self,
        uri: &str,
        line: u32,
        character: u32,
    ) -> anyhow::Result<Vec<String>> {
        let mut params = text_document_position_params(uri, line, character);
        params["context"] = json!({ "triggerKind": 1 });
        let result = self
            .send_request_inner("textDocument/completion", params)
            .await?;
        Ok(extract_completions(&result))
    }

    /// Search workspace symbols by query.
    pub async fn workspace_symbol(&self, query: &str) -> anyhow::Result<Vec<String>> {
        let result = self
            .send_request_inner("workspace/symbol", json!({ "query": query }))
            .await?;
        Ok(extract_workspace_symbols(&result))
    }

    /// Request a rename preview (workspace edit) at a position.
    pub async fn rename(
        &self,
        uri: &str,
        line: u32,
        character: u32,
        new_name: &str,
    ) -> anyhow::Result<Option<serde_json::Value>> {
        let mut params = text_document_position_params(uri, line, character);
        params["newName"] = json!(new_name);
        let result = self
            .send_request_inner("textDocument/rename", params)
            .await?;
        if result.is_null() {
            Ok(None)
        } else {
            Ok(Some(result))
        }
    }

    /// Return raw call-hierarchy items for a position.
    pub async fn prepare_call_hierarchy(
        &self,
        uri: &str,
        line: u32,
        character: u32,
    ) -> anyhow::Result<Vec<serde_json::Value>> {
        let result = self
            .send_request_inner(
                "textDocument/prepareCallHierarchy",
                text_document_position_params(uri, line, character),
            )
            .await?;
        Ok(extract_call_hierarchy_items(&result))
    }

    /// Incoming calls for one prepared call-hierarchy item.
    pub async fn incoming_calls(&self, item: &serde_json::Value) -> anyhow::Result<Vec<String>> {
        let result = self
            .send_request_inner("callHierarchy/incomingCalls", json!({ "item": item }))
            .await?;
        Ok(format_call_hierarchy_entries(&result, "from"))
    }

    /// Outgoing calls for one prepared call-hierarchy item.
    pub async fn outgoing_calls(&self, item: &serde_json::Value) -> anyhow::Result<Vec<String>> {
        let result = self
            .send_request_inner("callHierarchy/outgoingCalls", json!({ "item": item }))
            .await?;
        Ok(format_call_hierarchy_entries(&result, "to"))
    }

    /// Get all references for a symbol at a position (1-based line/column).
    pub async fn references(
        &self,
        uri: &str,
        line: u32,
        character: u32,
    ) -> anyhow::Result<Vec<String>> {
        let mut params = text_document_position_params(uri, line, character);
        params["context"] = json!({ "includeDeclaration": true });
        let result = self
            .send_request_inner("textDocument/references", params)
            .await?;

        Ok(extract_locations(&result))
    }

    /// List document symbols for a file.
    pub async fn document_symbols(&self, uri: &str) -> anyhow::Result<Vec<String>> {
        let result = self
            .send_request_inner(
                "textDocument/documentSymbol",
                json!({ "textDocument": { "uri": uri } }),
            )
            .await?;

        let mut symbols = Vec::new();
        if let serde_json::Value::Array(arr) = &result {
            for sym in arr {
                collect_symbol(sym, 0, &mut symbols);
            }
        }
        Ok(symbols)
    }

    /// Get cached diagnostics for `file_path`.
    pub fn get_diagnostics(&self, file_path: &str) -> Vec<LspDiagnostic> {
        let uri = path_to_uri(file_path);
        self.diagnostics
            .get(&uri)
            .map(|v| v.clone())
            .unwrap_or_default()
    }

    /// Get all cached diagnostics across every file.
    pub fn all_diagnostics(&self) -> Vec<LspDiagnostic> {
        self.diagnostics
            .iter()
            .flat_map(|entry| entry.value().clone())
            .collect()
    }

    /// Returns `true` if `initialize` has completed successfully.
    pub fn is_initialized(&self) -> bool {
        self.is_initialized
    }

    /// Gracefully shut down the server.
    pub async fn shutdown(&mut self) -> anyhow::Result<()> {
        if !self.is_initialized {
            return Ok(());
        }
        // Attempt graceful shutdown; ignore errors since we kill anyway.
        let _ = self.send_request_inner("shutdown", json!(null)).await;
        let _ = self.send_notification_inner("exit", json!(null)).await;

        // Drop the writer so the pipe closes cleanly before we wait.
        self.writer.take();

        if let Some(mut child) = self.process.take() {
            // Give the process a moment to exit cleanly.
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await;
            let _ = child.kill().await;
        }
        self.is_initialized = false;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Incoming message dispatch
// ---------------------------------------------------------------------------

fn dispatch_incoming(
    msg: serde_json::Value,
    pending: &PendingMap,
    diagnostics: &Arc<DashMap<String, Vec<LspDiagnostic>>>,
    server_name: &str,
) {
    // Response to a request we sent
    if let Some(id) = msg.get("id").and_then(|v| v.as_u64()) {
        if let Some((_, tx)) = pending.remove(&id) {
            let _ = tx.send(msg);
        }
        return;
    }

    // Notification or request from the server
    if let Some(method) = msg.get("method").and_then(|v| v.as_str()) {
        match method {
            "textDocument/publishDiagnostics" => {
                handle_publish_diagnostics(&msg["params"], diagnostics, server_name);
            }
            _ => {
                tracing::trace!(
                    "LSP server {}: unhandled notification '{}'",
                    server_name,
                    method
                );
            }
        }
    }
}

fn handle_publish_diagnostics(
    params: &serde_json::Value,
    diagnostics: &Arc<DashMap<String, Vec<LspDiagnostic>>>,
    server_name: &str,
) {
    let uri = match params.get("uri").and_then(|v| v.as_str()) {
        Some(u) => u.to_string(),
        None => return,
    };

    let raw_diags = match params.get("diagnostics").and_then(|v| v.as_array()) {
        Some(d) => d,
        None => {
            diagnostics.insert(uri, Vec::new());
            return;
        }
    };

    // Convert the URI back to a file path for storage
    let file_path = uri_to_path(&uri);

    let parsed: Vec<LspDiagnostic> = raw_diags
        .iter()
        .filter_map(|d| parse_diagnostic(d, &file_path, server_name))
        .collect();

    tracing::debug!(
        "LSP server {}: {} diagnostics for {}",
        server_name,
        parsed.len(),
        file_path
    );

    diagnostics.insert(uri, parsed);
}

fn parse_diagnostic(
    d: &serde_json::Value,
    file_path: &str,
    server_name: &str,
) -> Option<LspDiagnostic> {
    let range = d.get("range")?;
    let start = range.get("start")?;
    let line = start.get("line")?.as_u64()? as u32 + 1; // LSP is 0-based
    let column = start.get("character")?.as_u64()? as u32 + 1;
    let message = d.get("message")?.as_str()?.to_string();

    let severity = d
        .get("severity")
        .and_then(|v| v.as_u64())
        .map(DiagnosticSeverity::from_lsp_int)
        .unwrap_or(DiagnosticSeverity::Error);

    let source = d
        .get("source")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| Some(server_name.to_string()));

    let code = d.get("code").map(|v| match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        other => other.to_string(),
    });

    Some(LspDiagnostic {
        file: file_path.to_string(),
        line,
        column,
        severity,
        message,
        source,
        code,
    })
}

// ---------------------------------------------------------------------------
// Location / symbol helpers
// ---------------------------------------------------------------------------

/// LSP `TextDocumentPositionParams` with 1-based input converted to 0-based.
fn text_document_position_params(uri: &str, line: u32, character: u32) -> serde_json::Value {
    json!({
        "textDocument": { "uri": uri },
        "position": {
            "line": line.saturating_sub(1),
            "character": character.saturating_sub(1),
        }
    })
}

/// Extract `"path:line:col"` strings from an LSP `Location | Location[] |
/// LocationLink[]` result. Location links use `targetUri` and prefer
/// `targetSelectionRange` over `targetRange`.
fn extract_locations(result: &serde_json::Value) -> Vec<String> {
    let items: Vec<&serde_json::Value> = if let Some(arr) = result.as_array() {
        arr.iter().collect()
    } else if result.is_object() {
        vec![result]
    } else {
        return Vec::new();
    };

    items
        .into_iter()
        .filter_map(|loc| {
            let uri = loc.get("uri").or_else(|| loc.get("targetUri"))?.as_str()?;
            let start = loc
                .pointer("/range/start")
                .or_else(|| loc.pointer("/targetSelectionRange/start"))
                .or_else(|| loc.pointer("/targetRange/start"));
            let line = start
                .and_then(|s| s.get("line"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
                + 1; // convert to 1-based
            let col = start
                .and_then(|s| s.get("character"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
                + 1;
            let path = uri_to_path(uri);
            Some(format!("{}:{}:{}", path, line, col))
        })
        .collect()
}

/// Format completion items from either a `CompletionItem[]` array or a
/// `CompletionList { items: [...] }` object.
fn extract_completions(result: &serde_json::Value) -> Vec<String> {
    let items: &[serde_json::Value] = if let Some(arr) = result.as_array() {
        arr
    } else if let Some(arr) = result.get("items").and_then(|v| v.as_array()) {
        arr
    } else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let label = item.get("label")?.as_str()?;
            let mut out = String::from(label);
            if let Some(kind) = item.get("kind").and_then(|v| v.as_u64()) {
                out.push_str(&format!(" ({})", completion_kind_name(kind)));
            }
            if let Some(detail) = item
                .get("detail")
                .and_then(|v| v.as_str())
                .filter(|detail| !detail.is_empty())
            {
                out.push_str(&format!(" — {detail}"));
            }
            Some(out)
        })
        .collect()
}

fn completion_kind_name(kind: u64) -> &'static str {
    match kind {
        1 => "text",
        2 => "method",
        3 => "function",
        4 => "constructor",
        5 => "field",
        6 => "variable",
        7 => "class",
        8 => "interface",
        9 => "module",
        10 => "property",
        11 => "unit",
        12 => "value",
        13 => "enum",
        14 => "keyword",
        15 => "snippet",
        16 => "color",
        17 => "file",
        18 => "reference",
        19 => "folder",
        20 => "enum-member",
        21 => "constant",
        22 => "struct",
        23 => "event",
        24 => "operator",
        25 => "type-parameter",
        _ => "item",
    }
}

/// Format `workspace/symbol` results (`WorkspaceSymbol[]` or
/// `SymbolInformation[]`) as `path:line:col name (kind)`.
fn extract_workspace_symbols(result: &serde_json::Value) -> Vec<String> {
    let Some(items) = result.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|sym| {
            let name = sym
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("<unnamed>");
            let kind = symbol_kind_name(sym.get("kind").and_then(|v| v.as_u64()).unwrap_or(0));
            let location = sym.get("location")?;
            let uri = location.get("uri")?.as_str()?;
            let path = uri_to_path(uri);
            if let Some(start) = location.pointer("/range/start") {
                let line = start.get("line").and_then(|v| v.as_u64()).unwrap_or(0) + 1;
                let col = start.get("character").and_then(|v| v.as_u64()).unwrap_or(0) + 1;
                Some(format!("{}:{}:{} {} ({})", path, line, col, name, kind))
            } else {
                Some(format!("{} {} ({})", path, name, kind))
            }
        })
        .collect()
}

/// Extract raw call-hierarchy items from a prepare response.
fn extract_call_hierarchy_items(result: &serde_json::Value) -> Vec<serde_json::Value> {
    if let Some(arr) = result.as_array() {
        arr.iter()
            .filter(|item| item.is_object())
            .cloned()
            .collect()
    } else if result.is_object() {
        vec![result.clone()]
    } else {
        Vec::new()
    }
}

/// Format one `CallHierarchyItem` as `name (kind) — detail @ path:line:col`.
fn format_call_hierarchy_item(item: &serde_json::Value) -> String {
    let name = item
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("<unnamed>");
    let kind = symbol_kind_name(item.get("kind").and_then(|v| v.as_u64()).unwrap_or(0));
    let uri = item.get("uri").and_then(|v| v.as_str()).unwrap_or("");
    let line = item
        .pointer("/selectionRange/start/line")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
        + 1;
    let col = item
        .pointer("/selectionRange/start/character")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
        + 1;
    let mut out = format!("{} ({})", name, kind);
    if let Some(detail) = item
        .get("detail")
        .and_then(|v| v.as_str())
        .filter(|detail| !detail.is_empty())
    {
        out.push_str(&format!(" — {detail}"));
    }
    out.push_str(&format!(" @ {}:{}:{}", uri_to_path(uri), line, col));
    out
}

/// Format incoming (`from`) or outgoing (`to`) call-hierarchy entries.
fn format_call_hierarchy_entries(result: &serde_json::Value, side: &str) -> Vec<String> {
    let Some(entries) = result.as_array() else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let item = entry.get(side)?;
            let mut out = format_call_hierarchy_item(item);
            if let Some(ranges) = entry.get("fromRanges").and_then(|v| v.as_array()) {
                if !ranges.is_empty() {
                    let sites: Vec<String> = ranges
                        .iter()
                        .map(|range| {
                            let line = range
                                .pointer("/start/line")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0)
                                + 1;
                            let col = range
                                .pointer("/start/character")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0)
                                + 1;
                            format!("{}:{}", line, col)
                        })
                        .collect();
                    out.push_str(&format!(
                        " ({} call site(s): {})",
                        sites.len(),
                        sites.join(", ")
                    ));
                }
            }
            Some(out)
        })
        .collect()
}

/// Recursively collect symbol names from a DocumentSymbol or SymbolInformation node.
fn collect_symbol(sym: &serde_json::Value, depth: usize, out: &mut Vec<String>) {
    let indent = "  ".repeat(depth);
    let name = sym
        .get("name")
        .and_then(|n| n.as_str())
        .unwrap_or("<unnamed>");
    let kind = sym.get("kind").and_then(|k| k.as_u64()).unwrap_or(0);
    let kind_str = symbol_kind_name(kind);
    out.push(format!("{}{} ({})", indent, name, kind_str));

    // DocumentSymbol may have nested children
    if let Some(children) = sym.get("children").and_then(|c| c.as_array()) {
        for child in children {
            collect_symbol(child, depth + 1, out);
        }
    }
}

fn symbol_kind_name(kind: u64) -> &'static str {
    match kind {
        1 => "file",
        2 => "module",
        3 => "namespace",
        4 => "package",
        5 => "class",
        6 => "method",
        7 => "property",
        8 => "field",
        9 => "constructor",
        10 => "enum",
        11 => "interface",
        12 => "function",
        13 => "variable",
        14 => "constant",
        15 => "string",
        16 => "number",
        17 => "boolean",
        18 => "array",
        19 => "object",
        20 => "key",
        21 => "null",
        22 => "enum-member",
        23 => "struct",
        24 => "event",
        25 => "operator",
        26 => "type-parameter",
        _ => "symbol",
    }
}

// ---------------------------------------------------------------------------
// URI helpers
// ---------------------------------------------------------------------------

fn path_to_uri(path: &str) -> String {
    // Simple heuristic; for full correctness callers should pass pre-formed URIs
    if path.starts_with("file://") {
        return path.to_string();
    }
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| std::path::PathBuf::from(path));
    let s = canonical.to_string_lossy();
    if cfg!(target_os = "windows") {
        // Drive letters need a leading slash: file:///C:/...
        format!("file:///{}", s.replace('\\', "/"))
    } else {
        format!("file://{}", s)
    }
}

fn uri_to_path(uri: &str) -> String {
    if cfg!(target_os = "windows") {
        let stripped = uri
            .strip_prefix("file:///")
            .or_else(|| uri.strip_prefix("file://"))
            .unwrap_or(uri);
        stripped.replace('/', "\\")
    } else {
        // Keep the leading slash of a file:///absolute/path URI.
        uri.strip_prefix("file://").unwrap_or(uri).to_string()
    }
}

// ---------------------------------------------------------------------------
// Diagnostic formatting (shared utility)
// ---------------------------------------------------------------------------

impl LspManager {
    /// Format a slice of diagnostics into a human-readable multi-line string
    /// suitable for inclusion in tool output or TUI display.
    pub fn format_diagnostics(diagnostics: &[LspDiagnostic]) -> String {
        if diagnostics.is_empty() {
            return "No diagnostics.".to_string();
        }
        diagnostics
            .iter()
            .map(|d| {
                format!(
                    "[{}] {}:{}:{} - {}{}{}",
                    d.severity.as_str().to_uppercase(),
                    d.file,
                    d.line,
                    d.column,
                    d.message,
                    d.source
                        .as_deref()
                        .map(|s| format!(" ({})", s))
                        .unwrap_or_default(),
                    d.code
                        .as_deref()
                        .map(|c| format!(" [{}]", c))
                        .unwrap_or_default(),
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

// ---------------------------------------------------------------------------
// LspManager — registry and multi-server coordination
// ---------------------------------------------------------------------------

/// Manages a collection of [`LspClient`] instances, routing file operations
/// to the correct server based on extension mappings.
pub struct LspManager {
    /// Registered configs (used for lookup before a client is started)
    configs: Vec<LspServerConfig>,
    /// Running clients keyed by server name
    clients: HashMap<String, LspClient>,
    /// Map of file extension → list of server names that handle it
    extension_map: HashMap<String, Vec<String>>,
    /// Map of exact file name (lowercase) → server names that handle it
    filename_map: HashMap<String, Vec<String>>,
    /// Set of file URIs that have been opened on a specific server (URI → server name)
    opened_files: HashMap<String, String>,
}

impl LspManager {
    pub fn new() -> Self {
        Self {
            configs: Vec::new(),
            clients: HashMap::new(),
            extension_map: HashMap::new(),
            filename_map: HashMap::new(),
            opened_files: HashMap::new(),
        }
    }

    /// Register an LSP server configuration.
    pub fn register_server(&mut self, config: LspServerConfig) {
        // Build extension → server mapping
        for ext in config.extension_to_language.keys() {
            let normalized = ext.to_lowercase();
            self.extension_map
                .entry(normalized)
                .or_default()
                .push(config.name.clone());
        }
        // Also handle glob patterns like "*.rs" → ".rs" and exact names
        // such as "Dockerfile".
        for pattern in &config.file_patterns {
            if let Some(ext) = pattern.strip_prefix("*.") {
                let normalized = format!(".{}", ext.to_lowercase());
                let entry = self.extension_map.entry(normalized).or_default();
                if !entry.contains(&config.name) {
                    entry.push(config.name.clone());
                }
            } else if !pattern.contains('*') {
                let entry = self.filename_map.entry(pattern.to_lowercase()).or_default();
                if !entry.contains(&config.name) {
                    entry.push(config.name.clone());
                }
            }
        }
        self.configs.push(config);
    }

    /// Return all registered server configurations.
    pub fn servers(&self) -> &[LspServerConfig] {
        &self.configs
    }

    /// Look up a server configuration by name.
    pub fn server_by_name(&self, name: &str) -> Option<&LspServerConfig> {
        self.configs.iter().find(|s| s.name == name)
    }

    /// Public wrapper: find the first server name that handles `file_path` based on extension.
    /// Returns `None` when no server is configured for the file's extension.
    pub fn server_name_for_file_pub(&self, file_path: &str) -> Option<&str> {
        self.server_name_for_file(file_path)
    }

    /// Find the first server name that handles `file_path` by exact file name
    /// (e.g. `Dockerfile`) or, failing that, by extension.
    fn server_name_for_file(&self, file_path: &str) -> Option<&str> {
        let path = Path::new(file_path);
        if let Some(file_name) = path.file_name().and_then(|name| name.to_str()) {
            if let Some(name) = self
                .filename_map
                .get(&file_name.to_lowercase())
                .and_then(|names| names.first())
            {
                return Some(name.as_str());
            }
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_lowercase()))
            .unwrap_or_default();
        self.extension_map
            .get(&ext)
            .and_then(|names| names.first())
            .map(|s| s.as_str())
    }

    /// Spawn and initialize the server for `file_path` if it is not already
    /// running.  Returns `None` when no server is configured for this file type.
    async fn ensure_started(
        &mut self,
        file_path: &str,
        root_dir: &Path,
    ) -> anyhow::Result<Option<&mut LspClient>> {
        let server_name = match self.server_name_for_file(file_path) {
            Some(n) => n.to_string(),
            None => return Ok(None),
        };

        if !self.clients.contains_key(&server_name) {
            let config = match self.configs.iter().find(|c| c.name == server_name) {
                Some(c) => c.clone(),
                None => return Ok(None),
            };
            match LspClient::start(config).await {
                Ok(mut client) => {
                    let root_uri = path_to_uri(&root_dir.to_string_lossy());
                    if let Err(e) = client.initialize(&root_uri).await {
                        tracing::warn!("Failed to initialize LSP server '{}': {}", server_name, e);
                        // Don't insert — allow retry on next call
                        return Ok(None);
                    }
                    self.clients.insert(server_name.clone(), client);
                }
                Err(e) => {
                    tracing::warn!("Failed to start LSP server '{}': {}", server_name, e);
                    return Ok(None);
                }
            }
        }

        Ok(self.clients.get_mut(&server_name))
    }

    /// Spawn and initialize servers for all registered configurations.
    pub async fn start_servers(&mut self, root_dir: &Path) {
        let configs: Vec<LspServerConfig> = self.configs.clone();
        for config in configs {
            let name = config.name.clone();
            if self.clients.contains_key(&name) {
                continue;
            }
            match LspClient::start(config).await {
                Ok(mut client) => {
                    let root_uri = path_to_uri(&root_dir.to_string_lossy());
                    if let Err(e) = client.initialize(&root_uri).await {
                        tracing::warn!("Failed to initialize LSP server '{}': {}", name, e);
                        continue;
                    }
                    self.clients.insert(name.clone(), client);
                    tracing::info!("LSP server '{}' started", name);
                }
                Err(e) => {
                    tracing::warn!("Failed to start LSP server '{}': {}", name, e);
                }
            }
        }
    }

    /// Open a file on the appropriate LSP server.
    pub async fn open_file(&mut self, file_path: &str, root_dir: &Path) -> anyhow::Result<()> {
        let uri = path_to_uri(file_path);
        let server_name = match self.server_name_for_file(file_path) {
            Some(n) => n.to_string(),
            None => return Ok(()),
        };

        // Skip if already opened on this server
        if self.opened_files.get(&uri).map(|s| s.as_str()) == Some(server_name.as_str()) {
            return Ok(());
        }

        let content = match tokio::fs::read_to_string(file_path).await {
            Ok(c) => c,
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "Cannot read '{}' for LSP: {}",
                    file_path,
                    e
                ))
            }
        };

        // Ensure the server is running first (borrows self mutably, so must
        // finish before we borrow opened_files).
        self.ensure_started(file_path, root_dir).await?;

        if let Some(client) = self.clients.get_mut(&server_name) {
            let lang = client.server_config.language_for_file(file_path);
            client.open_document(&uri, &lang, &content).await?;
            self.opened_files.insert(uri, server_name);
        }
        Ok(())
    }

    /// Re-read `file_path` from disk and send `didOpen`/`didChange` to an
    /// already running server for its type. Never starts a server. Waits 200 ms
    /// for diagnostics when requested. Returns true when a running server got
    /// the update.
    pub async fn touch_file(
        &mut self,
        file_path: &str,
        wait_for_diagnostics: bool,
    ) -> anyhow::Result<bool> {
        let Some(server_name) = self.server_name_for_file(file_path).map(str::to_string) else {
            return Ok(false);
        };
        if !self.clients.contains_key(&server_name) {
            return Ok(false);
        }
        let content = tokio::fs::read_to_string(file_path)
            .await
            .map_err(|e| anyhow::anyhow!("Cannot read '{}' for LSP touch: {}", file_path, e))?;
        let uri = path_to_uri(file_path);
        {
            let client = self
                .clients
                .get_mut(&server_name)
                .ok_or_else(|| anyhow::anyhow!("LSP server '{}' not running", server_name))?;
            let lang = client.server_config.language_for_file(file_path);
            client.open_document(&uri, &lang, &content).await?;
        }
        self.opened_files.insert(uri, server_name);
        if wait_for_diagnostics {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        Ok(true)
    }

    /// Register all servers from a config slice if not already registered.
    /// Idempotent: servers already present by name are skipped.
    pub fn seed_from_config(&mut self, configs: &[LspServerConfig]) {
        for cfg in configs {
            if !self.configs.iter().any(|c| c.name == cfg.name) {
                self.register_server(cfg.clone());
            }
        }
    }

    /// Register built-in default LSP servers for languages that have no
    /// user-configured server registered yet. Idempotent — skips a server when
    /// any of its extensions or exact file names already has a server.
    pub fn seed_with_defaults(&mut self) {
        for cfg in LspServerConfig::default_configs() {
            let has_server = cfg.file_patterns.iter().any(|pattern| {
                if let Some(ext) = pattern.strip_prefix("*.") {
                    self.extension_map
                        .contains_key(&format!(".{}", ext.to_lowercase()))
                } else if !pattern.contains('*') {
                    self.filename_map.contains_key(&pattern.to_lowercase())
                } else {
                    false
                }
            });
            if !has_server {
                self.register_server(cfg);
            }
        }
    }

    /// Get hover information for `file_path` at the given 1-based position.
    pub async fn hover(
        &mut self,
        file_path: &str,
        root_dir: &Path,
        line: u32,
        character: u32,
    ) -> anyhow::Result<Option<String>> {
        let uri = path_to_uri(file_path);
        let server_name = self
            .server_name_for_file(file_path)
            .ok_or_else(|| anyhow::anyhow!("No LSP server configured for '{}'", file_path))?
            .to_string();
        self.ensure_started(file_path, root_dir).await?;
        let client = self
            .clients
            .get(&server_name)
            .ok_or_else(|| anyhow::anyhow!("LSP server '{}' not running", server_name))?;
        client.hover(&uri, line, character).await
    }

    /// Resolve `file_path` to its URI and running client, starting the server
    /// when needed.
    async fn client_for(
        &mut self,
        file_path: &str,
        root_dir: &Path,
    ) -> anyhow::Result<(&mut LspClient, String)> {
        let uri = path_to_uri(file_path);
        let server_name = self
            .server_name_for_file(file_path)
            .ok_or_else(|| anyhow::anyhow!("No LSP server configured for '{}'", file_path))?
            .to_string();
        self.ensure_started(file_path, root_dir).await?;
        let client = self
            .clients
            .get_mut(&server_name)
            .ok_or_else(|| anyhow::anyhow!("LSP server '{}' not running", server_name))?;
        Ok((client, uri))
    }

    /// Get type definition locations for `file_path` at the given 1-based position.
    pub async fn type_definition(
        &mut self,
        file_path: &str,
        root_dir: &Path,
        line: u32,
        character: u32,
    ) -> anyhow::Result<Vec<String>> {
        let (client, uri) = self.client_for(file_path, root_dir).await?;
        client.type_definition(&uri, line, character).await
    }

    /// Get implementation locations for `file_path` at the given 1-based position.
    pub async fn implementation(
        &mut self,
        file_path: &str,
        root_dir: &Path,
        line: u32,
        character: u32,
    ) -> anyhow::Result<Vec<String>> {
        let (client, uri) = self.client_for(file_path, root_dir).await?;
        client.implementation(&uri, line, character).await
    }

    /// Get completion items for `file_path` at the given 1-based position.
    pub async fn completion(
        &mut self,
        file_path: &str,
        root_dir: &Path,
        line: u32,
        character: u32,
    ) -> anyhow::Result<Vec<String>> {
        let (client, uri) = self.client_for(file_path, root_dir).await?;
        client.completion(&uri, line, character).await
    }

    /// Search workspace symbols in the server for `file_path`'s language.
    pub async fn workspace_symbol(
        &mut self,
        file_path: &str,
        root_dir: &Path,
        query: &str,
    ) -> anyhow::Result<Vec<String>> {
        let (client, _uri) = self.client_for(file_path, root_dir).await?;
        client.workspace_symbol(query).await
    }

    /// Request a rename preview (workspace edit) at the given 1-based position.
    pub async fn rename(
        &mut self,
        file_path: &str,
        root_dir: &Path,
        line: u32,
        character: u32,
        new_name: &str,
    ) -> anyhow::Result<Option<serde_json::Value>> {
        let (client, uri) = self.client_for(file_path, root_dir).await?;
        client.rename(&uri, line, character, new_name).await
    }

    /// List prepared call-hierarchy items at the given 1-based position.
    pub async fn prepare_call_hierarchy(
        &mut self,
        file_path: &str,
        root_dir: &Path,
        line: u32,
        character: u32,
    ) -> anyhow::Result<Vec<String>> {
        let (client, uri) = self.client_for(file_path, root_dir).await?;
        let items = client.prepare_call_hierarchy(&uri, line, character).await?;
        Ok(items.iter().map(format_call_hierarchy_item).collect())
    }

    /// Find incoming calls for the symbol at `file_path`'s position.
    pub async fn incoming_calls(
        &mut self,
        file_path: &str,
        root_dir: &Path,
        line: u32,
        character: u32,
    ) -> anyhow::Result<Vec<String>> {
        let (client, uri) = self.client_for(file_path, root_dir).await?;
        let items = client.prepare_call_hierarchy(&uri, line, character).await?;
        let mut results = Vec::new();
        for item in &items {
            results.extend(client.incoming_calls(item).await?);
        }
        Ok(results)
    }

    /// Find outgoing calls for the symbol at `file_path`'s position.
    pub async fn outgoing_calls(
        &mut self,
        file_path: &str,
        root_dir: &Path,
        line: u32,
        character: u32,
    ) -> anyhow::Result<Vec<String>> {
        let (client, uri) = self.client_for(file_path, root_dir).await?;
        let items = client.prepare_call_hierarchy(&uri, line, character).await?;
        let mut results = Vec::new();
        for item in &items {
            results.extend(client.outgoing_calls(item).await?);
        }
        Ok(results)
    }

    /// Get definition locations for `file_path` at the given 1-based position.
    pub async fn definition(
        &mut self,
        file_path: &str,
        root_dir: &Path,
        line: u32,
        character: u32,
    ) -> anyhow::Result<Vec<String>> {
        let uri = path_to_uri(file_path);
        let server_name = self
            .server_name_for_file(file_path)
            .ok_or_else(|| anyhow::anyhow!("No LSP server configured for '{}'", file_path))?
            .to_string();
        self.ensure_started(file_path, root_dir).await?;
        let client = self
            .clients
            .get(&server_name)
            .ok_or_else(|| anyhow::anyhow!("LSP server '{}' not running", server_name))?;
        client.definition(&uri, line, character).await
    }

    /// Get references for a symbol in `file_path` at the given 1-based position.
    pub async fn references(
        &mut self,
        file_path: &str,
        root_dir: &Path,
        line: u32,
        character: u32,
    ) -> anyhow::Result<Vec<String>> {
        let uri = path_to_uri(file_path);
        let server_name = self
            .server_name_for_file(file_path)
            .ok_or_else(|| anyhow::anyhow!("No LSP server configured for '{}'", file_path))?
            .to_string();
        self.ensure_started(file_path, root_dir).await?;
        let client = self
            .clients
            .get(&server_name)
            .ok_or_else(|| anyhow::anyhow!("LSP server '{}' not running", server_name))?;
        client.references(&uri, line, character).await
    }

    /// List document symbols for `file_path`.
    pub async fn document_symbols(
        &mut self,
        file_path: &str,
        root_dir: &Path,
    ) -> anyhow::Result<Vec<String>> {
        let uri = path_to_uri(file_path);
        let server_name = self
            .server_name_for_file(file_path)
            .ok_or_else(|| anyhow::anyhow!("No LSP server configured for '{}'", file_path))?
            .to_string();
        self.ensure_started(file_path, root_dir).await?;
        let client = self
            .clients
            .get(&server_name)
            .ok_or_else(|| anyhow::anyhow!("LSP server '{}' not running", server_name))?;
        client.document_symbols(&uri).await
    }

    /// Get cached diagnostics for `file_path` across all running servers.
    pub fn get_diagnostics_for_file(&self, file_path: &str) -> Vec<LspDiagnostic> {
        self.clients
            .values()
            .flat_map(|c| c.get_diagnostics(file_path))
            .collect()
    }

    /// Get all cached diagnostics from all running servers.
    pub fn all_diagnostics(&self) -> Vec<LspDiagnostic> {
        self.clients
            .values()
            .flat_map(|c| c.all_diagnostics())
            .collect()
    }

    /// Shut down all running servers.
    pub async fn shutdown_all(&mut self) {
        let names: Vec<String> = self.clients.keys().cloned().collect();
        for name in names {
            if let Some(mut client) = self.clients.remove(&name) {
                if let Err(e) = client.shutdown().await {
                    tracing::warn!("Error shutting down LSP server '{}': {}", name, e);
                }
            }
        }
        self.opened_files.clear();
    }

    /// Get a legacy-compatible async diagnostic query (returns cached results).
    pub async fn get_diagnostics(&self, file: &str) -> Vec<LspDiagnostic> {
        self.get_diagnostics_for_file(file)
    }
}

impl Default for LspManager {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Global singleton
// ---------------------------------------------------------------------------

use once_cell::sync::Lazy;

static GLOBAL_LSP_MANAGER: Lazy<Arc<tokio::sync::Mutex<LspManager>>> =
    Lazy::new(|| Arc::new(tokio::sync::Mutex::new(LspManager::new())));

/// Access the global [`LspManager`] instance.
pub fn global_lsp_manager() -> Arc<tokio::sync::Mutex<LspManager>> {
    GLOBAL_LSP_MANAGER.clone()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn make_config(name: &str) -> LspServerConfig {
        LspServerConfig {
            name: name.to_string(),
            command: name.to_string(),
            args: vec![],
            file_patterns: vec!["*.rs".to_string()],
            initialization_options: None,
            extension_to_language: {
                let mut m = HashMap::new();
                m.insert(".rs".to_string(), "rust".to_string());
                m
            },
            env: HashMap::new(),
            root_markers: vec!["Cargo.toml".to_string()],
        }
    }

    fn make_diagnostic(
        file: &str,
        line: u32,
        col: u32,
        severity: DiagnosticSeverity,
        message: &str,
    ) -> LspDiagnostic {
        LspDiagnostic {
            file: file.to_string(),
            line,
            column: col,
            severity,
            message: message.to_string(),
            source: None,
            code: None,
        }
    }

    #[test]
    fn test_new_manager_empty() {
        let mgr = LspManager::new();
        assert!(mgr.servers().is_empty());
    }

    #[test]
    fn test_register_server() {
        let mut mgr = LspManager::new();
        mgr.register_server(make_config("rust-analyzer"));
        assert_eq!(mgr.servers().len(), 1);
        assert_eq!(mgr.servers()[0].name, "rust-analyzer");
    }

    #[test]
    fn test_register_multiple_servers() {
        let mut mgr = LspManager::new();
        mgr.register_server(make_config("rust-analyzer"));
        mgr.register_server(make_config("pyright"));
        assert_eq!(mgr.servers().len(), 2);
    }

    #[test]
    fn test_server_by_name_found() {
        let mut mgr = LspManager::new();
        mgr.register_server(make_config("rust-analyzer"));
        mgr.register_server(make_config("pyright"));
        let s = mgr.server_by_name("pyright");
        assert!(s.is_some());
        assert_eq!(s.unwrap().name, "pyright");
    }

    #[test]
    fn test_server_by_name_not_found() {
        let mgr = LspManager::new();
        assert!(mgr.server_by_name("missing").is_none());
    }

    #[tokio::test]
    async fn test_get_diagnostics_empty_when_no_servers() {
        let mgr = LspManager::new();
        let diags = mgr.get_diagnostics("src/main.rs").await;
        assert!(diags.is_empty());
    }

    #[test]
    fn test_format_diagnostics_empty() {
        let result = LspManager::format_diagnostics(&[]);
        assert_eq!(result, "No diagnostics.");
    }

    #[test]
    fn test_format_diagnostics_single_error() {
        let diags = vec![make_diagnostic(
            "src/lib.rs",
            10,
            5,
            DiagnosticSeverity::Error,
            "type mismatch",
        )];
        let result = LspManager::format_diagnostics(&diags);
        assert!(result.contains("[ERROR]"));
        assert!(result.contains("src/lib.rs"));
        assert!(result.contains("10:5"));
        assert!(result.contains("type mismatch"));
    }

    #[test]
    fn test_format_diagnostics_multiple() {
        let diags = vec![
            make_diagnostic("a.rs", 1, 1, DiagnosticSeverity::Error, "err1"),
            make_diagnostic("b.rs", 2, 3, DiagnosticSeverity::Warning, "warn1"),
        ];
        let result = LspManager::format_diagnostics(&diags);
        let lines: Vec<&str> = result.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("[ERROR]"));
        assert!(lines[1].contains("[WARNING]"));
    }

    #[test]
    fn test_format_diagnostics_with_source_and_code() {
        let mut d = make_diagnostic(
            "main.rs",
            5,
            1,
            DiagnosticSeverity::Error,
            "mismatched types",
        );
        d.source = Some("rust-analyzer".to_string());
        d.code = Some("E0308".to_string());
        let result = LspManager::format_diagnostics(&[d]);
        assert!(result.contains("(rust-analyzer)"), "result = {}", result);
        assert!(result.contains("[E0308]"), "result = {}", result);
    }

    #[test]
    fn test_diagnostic_severity_ordering() {
        assert!(DiagnosticSeverity::Error < DiagnosticSeverity::Warning);
        assert!(DiagnosticSeverity::Warning < DiagnosticSeverity::Information);
        assert!(DiagnosticSeverity::Information < DiagnosticSeverity::Hint);
    }

    #[test]
    fn test_diagnostic_severity_as_str() {
        assert_eq!(DiagnosticSeverity::Error.as_str(), "error");
        assert_eq!(DiagnosticSeverity::Warning.as_str(), "warning");
        assert_eq!(DiagnosticSeverity::Information.as_str(), "info");
        assert_eq!(DiagnosticSeverity::Hint.as_str(), "hint");
    }

    #[test]
    fn test_lsp_server_config_serialization() {
        let cfg = make_config("rust-analyzer");
        let json = serde_json::to_string(&cfg).unwrap();
        let back: LspServerConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.name, "rust-analyzer");
    }

    #[test]
    fn test_default_trait() {
        let mgr = LspManager::default();
        assert!(mgr.servers().is_empty());
    }

    #[test]
    fn test_extension_routing() {
        let mut mgr = LspManager::new();
        mgr.register_server(make_config("rust-analyzer"));
        // .rs maps to rust-analyzer
        assert_eq!(
            mgr.server_name_for_file("src/main.rs"),
            Some("rust-analyzer")
        );
        // .py has no mapping
        assert_eq!(mgr.server_name_for_file("app.py"), None);
    }

    #[test]
    fn test_path_to_uri_roundtrip() {
        // On the current platform, converting a relative path to URI and back
        // should not panic.
        let uri = path_to_uri("src/main.rs");
        assert!(
            uri.starts_with("file://"),
            "expected file:// URI, got {}",
            uri
        );
        let _back = uri_to_path(&uri);
        if !cfg!(target_os = "windows") {
            assert_eq!(uri_to_path("file:///tmp/a.rs"), "/tmp/a.rs");
        }
    }

    #[test]
    fn test_language_for_file() {
        let cfg = make_config("rust-analyzer");
        assert_eq!(cfg.language_for_file("src/main.rs"), "rust");
        assert_eq!(cfg.language_for_file("README.md"), "plaintext");
    }

    #[test]
    fn test_severity_from_lsp_int() {
        assert_eq!(
            DiagnosticSeverity::from_lsp_int(1),
            DiagnosticSeverity::Error
        );
        assert_eq!(
            DiagnosticSeverity::from_lsp_int(2),
            DiagnosticSeverity::Warning
        );
        assert_eq!(
            DiagnosticSeverity::from_lsp_int(3),
            DiagnosticSeverity::Information
        );
        assert_eq!(
            DiagnosticSeverity::from_lsp_int(4),
            DiagnosticSeverity::Hint
        );
        assert_eq!(
            DiagnosticSeverity::from_lsp_int(99),
            DiagnosticSeverity::Hint
        );
    }

    #[test]
    fn test_global_lsp_manager_consistent() {
        let m1 = global_lsp_manager();
        let m2 = global_lsp_manager();
        assert!(Arc::ptr_eq(&m1, &m2));
    }

    #[test]
    fn test_parse_diagnostic_valid() {
        let raw = serde_json::json!({
            "range": {
                "start": { "line": 4, "character": 2 },
                "end":   { "line": 4, "character": 10 }
            },
            "severity": 1,
            "message": "type mismatch",
            "source": "rust-analyzer",
            "code": "E0308"
        });
        let d = parse_diagnostic(&raw, "src/main.rs", "rust-analyzer").unwrap();
        assert_eq!(d.line, 5); // 0-based → 1-based
        assert_eq!(d.column, 3);
        assert_eq!(d.message, "type mismatch");
        assert_eq!(d.severity, DiagnosticSeverity::Error);
        assert_eq!(d.code.as_deref(), Some("E0308"));
    }

    #[test]
    fn test_parse_diagnostic_missing_range_returns_none() {
        let raw = serde_json::json!({ "message": "oops" });
        assert!(parse_diagnostic(&raw, "f.rs", "lsp").is_none());
    }

    #[test]
    fn test_position_params_convert_to_zero_based() {
        let params = text_document_position_params("file:///tmp/a.rs", 5, 3);
        assert_eq!(params["position"]["line"], 4);
        assert_eq!(params["position"]["character"], 2);
        assert_eq!(params["textDocument"]["uri"], "file:///tmp/a.rs");
    }

    #[test]
    fn test_extract_locations_handles_locations_and_location_links() {
        let raw = serde_json::json!([
            {
                "uri": "file:///tmp/a.rs",
                "range": { "start": { "line": 9, "character": 4 }, "end": { "line": 9, "character": 8 } }
            },
            {
                "targetUri": "file:///tmp/b.rs",
                "targetRange": { "start": { "line": 1, "character": 1 }, "end": { "line": 3, "character": 1 } },
                "targetSelectionRange": { "start": { "line": 2, "character": 5 }, "end": { "line": 2, "character": 9 } }
            }
        ]);
        let locations = extract_locations(&raw);
        assert_eq!(locations, vec!["/tmp/a.rs:10:5", "/tmp/b.rs:3:6"]);
    }

    #[test]
    fn test_extract_completions_handles_list_and_item_array() {
        let list = serde_json::json!({
            "isIncomplete": false,
            "items": [
                { "label": "println", "kind": 3, "detail": "macro" },
                { "label": "print" }
            ]
        });
        assert_eq!(
            extract_completions(&list),
            vec!["println (function) — macro", "print"]
        );
        let bare = serde_json::json!([{ "label": "Some", "kind": 4 }]);
        assert_eq!(extract_completions(&bare), vec!["Some (constructor)"]);
        assert!(extract_completions(&serde_json::Value::Null).is_empty());
    }

    #[test]
    fn test_extract_workspace_symbols_formats_locations() {
        let raw = serde_json::json!([
            {
                "name": "run_query",
                "kind": 12,
                "location": {
                    "uri": "file:///tmp/lib.rs",
                    "range": { "start": { "line": 6, "character": 2 } }
                }
            },
            {
                "name": "WorkspaceOnly",
                "kind": 5,
                "location": { "uri": "file:///tmp/work.rs" }
            }
        ]);
        assert_eq!(
            extract_workspace_symbols(&raw),
            vec![
                "/tmp/lib.rs:7:3 run_query (function)",
                "/tmp/work.rs WorkspaceOnly (class)"
            ]
        );
    }

    #[test]
    fn test_call_hierarchy_formatting_uses_from_and_to_items() {
        let item = |name: &str, line: u64| {
            serde_json::json!({
                "name": name,
                "kind": 12,
                "detail": "crate::mod",
                "uri": "file:///tmp/lib.rs",
                "selectionRange": { "start": { "line": line, "character": 4 }, "end": { "line": line, "character": 8 } }
            })
        };
        let prepared = serde_json::json!([item("caller", 3), item("callee", 7)]);
        let items = extract_call_hierarchy_items(&prepared);
        assert_eq!(items.len(), 2);
        assert_eq!(
            format_call_hierarchy_item(&items[0]),
            "caller (function) — crate::mod @ /tmp/lib.rs:4:5"
        );
        let incoming = serde_json::json!([{
            "from": item("caller", 3),
            "fromRanges": [{ "start": { "line": 10, "character": 2 }, "end": { "line": 10, "character": 9 } }]
        }]);
        let lines = format_call_hierarchy_entries(&incoming, "from");
        assert!(lines[0].contains("caller (function)"), "{lines:?}");
        assert!(lines[0].contains("1 call site(s): 11:3"), "{lines:?}");
        let outgoing = serde_json::json!([{
            "to": item("callee", 7),
            "fromRanges": []
        }]);
        let lines = format_call_hierarchy_entries(&outgoing, "to");
        assert!(lines[0].contains("callee (function)"), "{lines:?}");
    }

    #[test]
    fn test_default_server_table_seeds_broad_language_coverage() {
        let mut mgr = LspManager::new();
        mgr.seed_with_defaults();
        assert!(
            mgr.servers().len() >= 25,
            "expected broad default table, got {}",
            mgr.servers().len()
        );
        assert_eq!(
            mgr.server_name_for_file("src/main.rs"),
            Some("rust-analyzer")
        );
        assert_eq!(
            mgr.server_name_for_file("web/app.ts"),
            Some("typescript-language-server")
        );
        assert_eq!(mgr.server_name_for_file("app.py"), Some("pylsp"));
        assert_eq!(mgr.server_name_for_file("main.go"), Some("gopls"));
        assert_eq!(mgr.server_name_for_file("lib.java"), Some("jdtls"));
        assert_eq!(
            mgr.server_name_for_file("Dockerfile"),
            Some("docker-langserver")
        );
        let rust = mgr
            .server_by_name("rust-analyzer")
            .expect("rust-analyzer default");
        assert!(!rust.root_markers.is_empty());
        assert!(rust.root_markers.iter().any(|m| m == "Cargo.toml"));
        // Seeding is idempotent.
        let count = mgr.servers().len();
        mgr.seed_with_defaults();
        assert_eq!(mgr.servers().len(), count);
    }

    #[test]
    fn test_user_server_overrides_matching_default_extension() {
        let mut mgr = LspManager::new();
        mgr.register_server(make_config("my-rust"));
        mgr.seed_with_defaults();
        assert_eq!(mgr.server_name_for_file("main.rs"), Some("my-rust"));
        assert!(mgr.server_by_name("rust-analyzer").is_none());
        assert!(mgr.server_by_name("gopls").is_some());
    }

    #[tokio::test]
    async fn test_touch_file_without_running_server_is_noop() {
        let mut mgr = LspManager::new();
        mgr.seed_with_defaults();
        assert!(!mgr
            .touch_file("src/main.rs", true)
            .await
            .expect("touch should not fail without a running client"));
    }
}
