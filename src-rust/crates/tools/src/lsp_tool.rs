// LspTool — code intelligence via Language Server Protocol.
//
// Supports hover, definition, type definition, implementation, references,
// document and workspace symbols, completion, rename preview, call hierarchy,
// and diagnostics. Portions adapted from the TypeScript LSPTool and
// OpenCodeRust's lsp_tool; see the repository NOTICE file for donor terms.

use crate::{PermissionLevel, Tool, ToolContext, ToolResult};
use async_trait::async_trait;
use serde_json::Value;

/// Upper bound on completion rows returned to the model in one call.
const MAX_COMPLETION_ITEMS: usize = 50;

pub struct LspTool;

#[async_trait]
impl Tool for LspTool {
    // Gates itself: calls `ctx.check_permission_for_path` in `execute()` (#210).
    fn self_gates(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "LSP"
    }

    fn description(&self) -> &str {
        "Query a language server for code intelligence. Supports hover documentation, \
         go-to-definition, type definitions, implementations, find-references, \
         document and workspace symbols, completion, rename previews, call hierarchy, \
         and diagnostics. Language servers come from settings (lsp_servers) or the \
         built-in defaults for common languages."
    }

    fn permission_level(&self) -> PermissionLevel {
        PermissionLevel::ReadOnly
    }

    fn network_capable(&self) -> bool {
        // Configured language servers may be external processes or remote
        // endpoints, so isolated mode must not start or query them.
        true
    }

    fn input_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": [
                        "hover",
                        "definition",
                        "type_definition",
                        "implementation",
                        "references",
                        "symbols",
                        "workspace_symbol",
                        "completion",
                        "rename",
                        "prepare_call_hierarchy",
                        "incoming_calls",
                        "outgoing_calls",
                        "diagnostics"
                    ],
                    "description": "The LSP action to perform."
                },
                "file": {
                    "type": "string",
                    "description": "Absolute or working-directory-relative path to the source file."
                },
                "line": {
                    "type": "integer",
                    "description": "1-based line number (required for position-based actions)."
                },
                "column": {
                    "type": "integer",
                    "description": "1-based column number (required for position-based actions)."
                },
                "new_name": {
                    "type": "string",
                    "description": "New symbol name (required for rename)."
                },
                "query": {
                    "type": "string",
                    "description": "Symbol search query for workspace_symbol (empty lists all)."
                }
            },
            "required": ["action", "file"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult {
        // --- Parse inputs ---------------------------------------------------
        let action = match input.get("action").and_then(|v| v.as_str()) {
            Some(a) => a.to_string(),
            None => return ToolResult::error("'action' is required"),
        };

        let file_raw = match input.get("file").and_then(|v| v.as_str()) {
            Some(f) => f.to_string(),
            None => return ToolResult::error("'file' is required"),
        };

        // Resolve to absolute path
        let file_path = if std::path::Path::new(&file_raw).is_absolute() {
            file_raw.clone()
        } else {
            ctx.working_dir
                .join(&file_raw)
                .to_string_lossy()
                .into_owned()
        };

        if let Err(e) = ctx.check_permission_for_tool_path(
            self,
            &format!("LSP {} {}", action, file_path),
            std::path::PathBuf::from(&file_path),
            true,
        ) {
            return ToolResult::error(e.to_string());
        }

        // line/column only required for position-based actions
        let line = input.get("line").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
        let column = input.get("column").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
        let query = input.get("query").and_then(|v| v.as_str()).unwrap_or("");
        let new_name = input.get("new_name").and_then(|v| v.as_str()).unwrap_or("");

        // --- Seed the global LSP manager with configs from current session ---
        let lsp_manager_arc = clawde_core::lsp::global_lsp_manager();
        {
            let mut manager = lsp_manager_arc.lock().await;
            manager.seed_from_config(&ctx.config.lsp_servers);
            manager.seed_with_defaults();
            // Start all configured LSP servers on first use.
            manager.start_servers(&ctx.working_dir).await;
        }

        // Check that at least one server is registered for this file before
        // doing expensive I/O.
        {
            let manager = lsp_manager_arc.lock().await;
            if manager.server_name_for_file_pub(&file_path).is_none() {
                return ToolResult::success(format!(
                    "No LSP server configured for '{}'. \
                     Add a server entry to lsp_servers in your settings to enable \
                     code intelligence for this file type.",
                    file_path
                ));
            }
        }

        // --- Ensure the file is opened on its LSP server --------------------
        {
            let mut manager = lsp_manager_arc.lock().await;
            if let Err(e) = manager.open_file(&file_path, &ctx.working_dir).await {
                return ToolResult::error(format!("Failed to open file in LSP: {}", e));
            }
        }

        // --- Dispatch action ------------------------------------------------
        match action.as_str() {
            "hover" => {
                let result = {
                    let mut manager = lsp_manager_arc.lock().await;
                    manager
                        .hover(&file_path, &ctx.working_dir, line, column)
                        .await
                };
                match result {
                    Ok(Some(text)) => ToolResult::success(text),
                    Ok(None) => ToolResult::success(format!(
                        "No hover information at {}:{}:{}",
                        file_path, line, column
                    )),
                    Err(e) => ToolResult::error(format!("hover failed: {}", e)),
                }
            }

            "definition" => {
                let result = {
                    let mut manager = lsp_manager_arc.lock().await;
                    manager
                        .definition(&file_path, &ctx.working_dir, line, column)
                        .await
                };
                match result {
                    Ok(locs) if locs.is_empty() => ToolResult::success(format!(
                        "No definition found at {}:{}:{}",
                        file_path, line, column
                    )),
                    Ok(locs) => ToolResult::success(locs.join("\n")),
                    Err(e) => ToolResult::error(format!("definition failed: {}", e)),
                }
            }

            "type_definition" => {
                let result = {
                    let mut manager = lsp_manager_arc.lock().await;
                    manager
                        .type_definition(&file_path, &ctx.working_dir, line, column)
                        .await
                };
                match result {
                    Ok(locs) if locs.is_empty() => ToolResult::success(format!(
                        "No type definitions found at {}:{}:{}",
                        file_path, line, column
                    )),
                    Ok(locs) => ToolResult::success(locs.join("\n")),
                    Err(e) => ToolResult::error(format!("type_definition failed: {}", e)),
                }
            }

            "implementation" => {
                let result = {
                    let mut manager = lsp_manager_arc.lock().await;
                    manager
                        .implementation(&file_path, &ctx.working_dir, line, column)
                        .await
                };
                match result {
                    Ok(locs) if locs.is_empty() => ToolResult::success(format!(
                        "No implementations found at {}:{}:{}",
                        file_path, line, column
                    )),
                    Ok(locs) => ToolResult::success(locs.join("\n")),
                    Err(e) => ToolResult::error(format!("implementation failed: {}", e)),
                }
            }

            "completion" => {
                let result = {
                    let mut manager = lsp_manager_arc.lock().await;
                    manager
                        .completion(&file_path, &ctx.working_dir, line, column)
                        .await
                };
                match result {
                    Ok(items) if items.is_empty() => ToolResult::success(format!(
                        "No completions at {}:{}:{}",
                        file_path, line, column
                    )),
                    Ok(items) => {
                        let total = items.len();
                        let mut out = items
                            .into_iter()
                            .take(MAX_COMPLETION_ITEMS)
                            .collect::<Vec<_>>()
                            .join("\n");
                        if total > MAX_COMPLETION_ITEMS {
                            out.push_str(&format!(
                                "\n... ({} more completions)",
                                total - MAX_COMPLETION_ITEMS
                            ));
                        }
                        ToolResult::success(out)
                    }
                    Err(e) => ToolResult::error(format!("completion failed: {}", e)),
                }
            }

            "workspace_symbol" => {
                let result = {
                    let mut manager = lsp_manager_arc.lock().await;
                    manager
                        .workspace_symbol(&file_path, &ctx.working_dir, query)
                        .await
                };
                match result {
                    Ok(syms) if syms.is_empty() => {
                        ToolResult::success(format!("No workspace symbols found for '{}'", query))
                    }
                    Ok(syms) => ToolResult::success(syms.join("\n")),
                    Err(e) => ToolResult::error(format!("workspace_symbol failed: {}", e)),
                }
            }

            "rename" => {
                if new_name.trim().is_empty() {
                    return ToolResult::error("'new_name' is required for rename");
                }
                let result = {
                    let mut manager = lsp_manager_arc.lock().await;
                    manager
                        .rename(&file_path, &ctx.working_dir, line, column, new_name)
                        .await
                };
                match result {
                    Ok(Some(edit)) => match serde_json::to_string_pretty(&edit) {
                        Ok(json) => ToolResult::success(format!(
                            "Rename preview for '{}' (not applied):\n{}",
                            new_name, json
                        )),
                        Err(e) => ToolResult::error(format!("rename preview failed: {}", e)),
                    },
                    Ok(None) => ToolResult::success(format!(
                        "Cannot rename symbol at {}:{}:{}",
                        file_path, line, column
                    )),
                    Err(e) => ToolResult::error(format!("rename failed: {}", e)),
                }
            }

            "prepare_call_hierarchy" => {
                let result = {
                    let mut manager = lsp_manager_arc.lock().await;
                    manager
                        .prepare_call_hierarchy(&file_path, &ctx.working_dir, line, column)
                        .await
                };
                match result {
                    Ok(items) if items.is_empty() => ToolResult::success(format!(
                        "No call hierarchy items found at {}:{}:{}",
                        file_path, line, column
                    )),
                    Ok(items) => ToolResult::success(items.join("\n")),
                    Err(e) => ToolResult::error(format!("prepare_call_hierarchy failed: {}", e)),
                }
            }

            "incoming_calls" => {
                let result = {
                    let mut manager = lsp_manager_arc.lock().await;
                    manager
                        .incoming_calls(&file_path, &ctx.working_dir, line, column)
                        .await
                };
                match result {
                    Ok(calls) if calls.is_empty() => ToolResult::success(format!(
                        "No incoming calls found at {}:{}:{}",
                        file_path, line, column
                    )),
                    Ok(calls) => ToolResult::success(calls.join("\n")),
                    Err(e) => ToolResult::error(format!("incoming_calls failed: {}", e)),
                }
            }

            "outgoing_calls" => {
                let result = {
                    let mut manager = lsp_manager_arc.lock().await;
                    manager
                        .outgoing_calls(&file_path, &ctx.working_dir, line, column)
                        .await
                };
                match result {
                    Ok(calls) if calls.is_empty() => ToolResult::success(format!(
                        "No outgoing calls found at {}:{}:{}",
                        file_path, line, column
                    )),
                    Ok(calls) => ToolResult::success(calls.join("\n")),
                    Err(e) => ToolResult::error(format!("outgoing_calls failed: {}", e)),
                }
            }

            "references" => {
                let result = {
                    let mut manager = lsp_manager_arc.lock().await;
                    manager
                        .references(&file_path, &ctx.working_dir, line, column)
                        .await
                };
                match result {
                    Ok(locs) if locs.is_empty() => ToolResult::success(format!(
                        "No references found at {}:{}:{}",
                        file_path, line, column
                    )),
                    Ok(locs) => ToolResult::success(format!(
                        "{} reference(s):\n{}",
                        locs.len(),
                        locs.join("\n")
                    )),
                    Err(e) => ToolResult::error(format!("references failed: {}", e)),
                }
            }

            "symbols" => {
                let result = {
                    let mut manager = lsp_manager_arc.lock().await;
                    manager.document_symbols(&file_path, &ctx.working_dir).await
                };
                match result {
                    Ok(syms) if syms.is_empty() => {
                        ToolResult::success(format!("No symbols found in '{}'.", file_path))
                    }
                    Ok(syms) => ToolResult::success(syms.join("\n")),
                    Err(e) => ToolResult::error(format!("symbols failed: {}", e)),
                }
            }

            "diagnostics" => {
                // Refresh the document and give the server a short window to
                // deliver diagnostics via textDocument/publishDiagnostics.
                {
                    let mut manager = lsp_manager_arc.lock().await;
                    let _ = manager.touch_file(&file_path, true).await;
                }

                let diagnostics = {
                    let manager = lsp_manager_arc.lock().await;
                    manager.get_diagnostics_for_file(&file_path)
                };

                if diagnostics.is_empty() {
                    return ToolResult::success(format!("No diagnostics for '{}'.", file_path));
                }

                let output = clawde_core::lsp::LspManager::format_diagnostics(&diagnostics);
                ToolResult::success(output)
            }

            other => ToolResult::error(format!(
                "Unknown action '{}'. Valid actions: hover, definition, type_definition, \
                 implementation, references, symbols, workspace_symbol, completion, rename, \
                 prepare_call_hierarchy, incoming_calls, outgoing_calls, diagnostics",
                other
            )),
        }
    }
}

/// Notify an already-running language server that `path` changed on disk.
/// Best-effort: never starts a server and never fails an edit when no LSP
/// server is running for the file type.
pub(crate) async fn touch_lsp_file(path: &std::path::Path) {
    let Some(path_str) = path.to_str() else {
        return;
    };
    let lsp_manager_arc = clawde_core::lsp::global_lsp_manager();
    let mut manager = lsp_manager_arc.lock().await;
    if let Err(e) = manager.touch_file(path_str, false).await {
        tracing::debug!("LSP touch_file failed for {}: {}", path.display(), e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_exposes_extended_lsp_actions_and_params() {
        let schema = LspTool.input_schema();
        let actions = schema["properties"]["action"]["enum"]
            .as_array()
            .expect("action enum");
        for expected in [
            "hover",
            "definition",
            "type_definition",
            "implementation",
            "references",
            "symbols",
            "workspace_symbol",
            "completion",
            "rename",
            "prepare_call_hierarchy",
            "incoming_calls",
            "outgoing_calls",
            "diagnostics",
        ] {
            assert!(
                actions.iter().any(|a| a.as_str() == Some(expected)),
                "missing action {expected}"
            );
        }
        assert!(schema["properties"].get("new_name").is_some());
        assert!(schema["properties"].get("query").is_some());
    }
}
