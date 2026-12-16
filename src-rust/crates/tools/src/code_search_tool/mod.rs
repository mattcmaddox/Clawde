// Local BM25 code index: tree-sitter symbol extraction (13 languages) plus a
// BM25 inverted index. Adapted from IronCode packages/ironcode/native/tool/src
// (bm25.rs, indexer.rs, codesearch.rs; https://github.com/KSD-CO/IronCode,
// commit 3f4577e32f68fb2394deb19a4274cdbcb569c9f1, MIT). See NOTICE.

mod bm25;
mod indexer;

use crate::{PermissionLevel, Tool, ToolContext, ToolResult};
use async_trait::async_trait;
use bm25::{tokenize, Bm25Index};
use ignore::WalkBuilder;
use indexer::{detect_language, extract_symbols, CodeSymbol, Language};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use tracing::debug;

/// Max file size to index (512 KB).
const MAX_FILE_BYTES: u64 = 512 * 1024;
const DEFAULT_TOP_K: usize = 10;
const MAX_TOP_K: usize = 50;

pub struct CodeSearchTool;

#[derive(Debug, Deserialize)]
struct CodeSearchInput {
    query: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    top_k: Option<usize>,
    #[serde(default)]
    refresh: bool,
}

struct SearchResult {
    symbol: CodeSymbol,
    score: f64,
}

struct Inner {
    bm25: Bm25Index,
    /// doc_id -> symbol (None = deleted slot)
    symbols: Vec<Option<CodeSymbol>>,
    /// file path -> list of doc_ids
    file_docs: HashMap<String, Vec<usize>>,
    /// Freed doc_id slots for reuse
    free_ids: Vec<usize>,
    next_id: usize,
    file_count: usize,
}

impl Inner {
    fn new() -> Self {
        Self {
            bm25: Bm25Index::new(),
            symbols: Vec::new(),
            file_docs: HashMap::new(),
            free_ids: Vec::new(),
            next_id: 0,
            file_count: 0,
        }
    }

    fn alloc_id(&mut self) -> usize {
        if let Some(id) = self.free_ids.pop() {
            id
        } else {
            let id = self.next_id;
            self.next_id += 1;
            self.symbols.resize(self.next_id, None);
            id
        }
    }

    fn add_file(&mut self, file_path: &str, source: &[u8], lang: Language) {
        self.remove_file(file_path);

        let syms = extract_symbols(file_path, source, lang);
        if syms.is_empty() {
            return;
        }
        self.file_count += 1;

        let mut doc_ids = Vec::with_capacity(syms.len());
        for sym in syms {
            let doc_id = self.alloc_id();
            // Index: name + kind + content.
            let text = format!("{} {} {}", sym.name, sym.kind, sym.content);
            let tokens = tokenize(&text);
            self.bm25.add_document(doc_id, &tokens);
            self.symbols[doc_id] = Some(sym);
            doc_ids.push(doc_id);
        }
        self.file_docs.insert(file_path.to_string(), doc_ids);
    }

    fn remove_file(&mut self, file_path: &str) {
        if let Some(doc_ids) = self.file_docs.remove(file_path) {
            for doc_id in &doc_ids {
                self.bm25.remove_document(*doc_id);
                if *doc_id < self.symbols.len() && self.symbols[*doc_id].take().is_some() {
                    self.free_ids.push(*doc_id);
                }
            }
            self.file_count = self.file_count.saturating_sub(1);
        }
    }

    fn search(&self, query: &str, top_k: usize) -> Vec<SearchResult> {
        let tokens = tokenize(query);
        self.bm25
            .search(&tokens, top_k)
            .into_iter()
            .filter_map(|(doc_id, score)| {
                self.symbols.get(doc_id)?.as_ref().map(|sym| SearchResult {
                    symbol: sym.clone(),
                    score,
                })
            })
            .collect()
    }

    /// `(files, symbols, terms)` counts for the tool output.
    fn counts(&self) -> (usize, usize, usize) {
        (
            self.file_count,
            self.bm25.doc_count(),
            self.bm25.term_count(),
        )
    }
}

struct CachedIndex {
    root: PathBuf,
    inner: Inner,
}

fn index_cache() -> &'static Mutex<Option<CachedIndex>> {
    static CACHE: OnceLock<Mutex<Option<CachedIndex>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn build_index(root: &Path) -> Inner {
    let mut inner = Inner::new();
    for result in WalkBuilder::new(root)
        .follow_links(false)
        .hidden(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .build()
    {
        let entry = match result {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if let Ok(meta) = path.metadata() {
            if meta.len() > MAX_FILE_BYTES {
                continue;
            }
        }
        let Some(lang) = detect_language(path) else {
            continue;
        };
        let source = match std::fs::read(path) {
            Ok(source) => source,
            Err(_) => continue,
        };
        let path_str = path.to_string_lossy().into_owned();
        inner.add_file(&path_str, &source, lang);
    }
    inner
}

/// Search the project root, building or refreshing the cached index as needed.
fn search_project(
    root: &Path,
    query: &str,
    top_k: usize,
    refresh: bool,
) -> Result<(Vec<SearchResult>, (usize, usize, usize)), String> {
    let mut guard = index_cache()
        .lock()
        .map_err(|e| format!("code index lock poisoned: {}", e))?;
    let needs_rebuild = refresh || guard.as_ref().is_none_or(|cached| cached.root != root);
    if needs_rebuild {
        let inner = build_index(root);
        *guard = Some(CachedIndex {
            root: root.to_path_buf(),
            inner,
        });
    }
    let cached = guard
        .as_ref()
        .ok_or_else(|| "code index unavailable".to_string())?;
    let results = cached.inner.search(query, top_k);
    let counts = cached.inner.counts();
    Ok((results, counts))
}

fn summarize_content(content: &str) -> String {
    let flat = content.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = flat.chars().take(240).collect();
    if flat.chars().count() > 240 {
        out.push_str("...");
    }
    out
}

#[async_trait]
impl Tool for CodeSearchTool {
    // Gates itself: calls `ctx.check_permission_for_tool_path` in `execute()`.
    fn self_gates(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        clawde_core::constants::TOOL_NAME_CODE_SEARCH
    }

    fn description(&self) -> &str {
        "Search project code symbols with a local BM25 index built from \
         tree-sitter symbols (TypeScript, JavaScript, Python, Rust, Go, Java, \
         C#, Ruby, C, C++, PHP, Scala). Returns ranked symbols with file, line \
         range and a content snippet. Use Grep for exact text matches."
    }

    fn permission_level(&self) -> PermissionLevel {
        PermissionLevel::ReadOnly
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Symbol search query (identifier words, camelCase or snake_case)"
                },
                "path": {
                    "type": "string",
                    "description": "Directory to index and search. Defaults to working directory."
                },
                "top_k": {
                    "type": "number",
                    "description": "Number of results to return (default 10, max 50)"
                },
                "refresh": {
                    "type": "boolean",
                    "description": "Rebuild the cached index before searching (default false)"
                }
            },
            "required": ["query"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult {
        let params: CodeSearchInput = match serde_json::from_value(input) {
            Ok(params) => params,
            Err(e) => return ToolResult::error(format!("Invalid input: {}", e)),
        };

        let root = params
            .path
            .as_ref()
            .map(|p| ctx.resolve_path(p))
            .unwrap_or_else(|| ctx.working_dir.clone());
        if !root.is_dir() {
            return ToolResult::error(format!("Directory not found: {}", root.display()));
        }
        if let Err(e) = ctx.check_permission_for_tool_path(
            self,
            &format!("CodeSearch {} in {}", params.query, root.display()),
            root.clone(),
            true,
        ) {
            return ToolResult::error(e.to_string());
        }

        let top_k = params.top_k.unwrap_or(DEFAULT_TOP_K).clamp(1, MAX_TOP_K);
        debug!(
            query = %params.query,
            root = %root.display(),
            top_k,
            refresh = params.refresh,
            "Running code index search"
        );

        let (results, counts) = match search_project(&root, &params.query, top_k, params.refresh) {
            Ok(found) => found,
            Err(e) => return ToolResult::error(e),
        };
        let (files, symbols, terms) = counts;

        if results.is_empty() {
            return ToolResult::success(format!(
                "No symbols matched \"{}\" in {} ({} files, {} symbols, {} terms indexed).",
                params.query,
                root.display(),
                files,
                symbols,
                terms
            ));
        }

        let mut output = format!(
            "Found {} symbol(s) for \"{}\" in {} ({} files, {} symbols, {} terms indexed):\n",
            results.len(),
            params.query,
            root.display(),
            files,
            symbols,
            terms
        );
        for (index, result) in results.iter().enumerate() {
            let sym = &result.symbol;
            output.push_str(&format!(
                "{}. {}:{}-{} [{}] {} (score {:.2})\n",
                index + 1,
                sym.file_path,
                sym.line_start,
                sym.line_end,
                sym.kind,
                sym.name,
                result.score
            ));
            let snippet = summarize_content(&sym.content);
            if !snippet.is_empty() {
                output.push_str(&format!("   {}\n", snippet));
            }
        }
        ToolResult::success(output).with_metadata(json!({
            "count": results.len(),
            "files": files,
            "symbols": symbols,
            "terms": terms,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::allow_all_context;

    #[test]
    fn indexer_detects_and_extracts_rust_symbols() {
        let path = Path::new("sample.rs");
        let lang = detect_language(path).expect("rust extension is supported");
        assert_eq!(super::indexer::language_name(lang), "rust");
        let source = b"fn authenticate_user(name: &str) -> bool {\n    !name.is_empty()\n}\n\nstruct Session { id: u64 }\n";
        let symbols = extract_symbols("sample.rs", source, lang);
        assert!(symbols.iter().any(|s| s.name == "authenticate_user"));
        assert!(symbols.iter().any(|s| s.name == "Session"));
        assert!(symbols
            .iter()
            .all(|s| s.line_start >= 1 && s.line_end >= s.line_start));
    }

    #[test]
    fn indexer_chunks_non_utf8_and_long_files_safely() {
        let source = "é".repeat(200);
        let chunks = indexer::chunk_by_lines("long.rs", source.as_bytes(), "rust");
        assert!(!chunks.is_empty());
        // Non-UTF-8 input falls back to no symbols instead of panicking.
        assert!(indexer::chunk_by_lines("bad.rs", &[0xff, 0xfe], "rust").is_empty());
    }

    #[tokio::test]
    async fn code_search_finds_symbol_in_project() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("auth.rs"),
            "pub fn authenticate_user(token: &str) -> bool {\n    !token.is_empty()\n}\n\npub fn read_file(path: &str) -> String {\n    path.to_string()\n}\n",
        )
        .unwrap();
        let ctx = allow_all_context(dir.path().to_path_buf());
        let res = CodeSearchTool
            .execute(
                json!({
                    "query": "authenticate user",
                    "path": dir.path().to_string_lossy(),
                }),
                &ctx,
            )
            .await;
        assert!(!res.is_error, "code search failed: {}", res.content);
        assert!(res.content.contains("authenticate_user"), "{}", res.content);
        assert!(res.content.contains("auth.rs"), "{}", res.content);
        assert!(!res.content.contains("read_file"), "{}", res.content);
        assert_eq!(
            res.metadata.as_ref().and_then(|m| m.get("files")),
            Some(&json!(1))
        );
    }

    #[tokio::test]
    async fn code_search_reports_no_matches_with_index_counts() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("auth.rs"), "fn plain_name() {}\n").unwrap();
        let ctx = allow_all_context(dir.path().to_path_buf());
        let res = CodeSearchTool
            .execute(
                json!({
                    "query": "nonexistent_symbol_xyz",
                    "path": dir.path().to_string_lossy(),
                }),
                &ctx,
            )
            .await;
        assert!(!res.is_error, "{}", res.content);
        assert!(
            res.content.contains("No symbols matched"),
            "{}",
            res.content
        );
        assert!(res.content.contains("1 files"), "{}", res.content);
    }

    #[tokio::test]
    async fn code_search_missing_directory_errors() {
        let ctx = allow_all_context(std::path::PathBuf::from("."));
        let res = CodeSearchTool
            .execute(
                json!({
                    "query": "x",
                    "path": "/nonexistent/code-index-dir",
                }),
                &ctx,
            )
            .await;
        assert!(res.is_error);
        assert!(res.content.contains("not found"), "{}", res.content);
    }
}
