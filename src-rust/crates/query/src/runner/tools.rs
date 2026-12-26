// Tool execution helpers: argument parsing, permission gating, and the
// single-tool / batch execution paths. Extracted from lib.rs (issue #232).
// Behavior-preserving move.

use crate::*;
use clawde_tools::ToolErrorCode;

/// Parse the accumulated JSON arguments of a streamed tool call.
///
/// Providers stream a tool call's arguments as a sequence of partial-JSON
/// deltas which we concatenate into a single buffer. A well-behaved
/// no-argument call yields an empty (or whitespace-only) buffer, which we
/// map to an empty object. Any *non-empty* buffer that fails to parse is
/// returned as an error rather than being silently replaced with `{}` — a
/// truncated stream must never cause a tool (e.g. Edit/Write) to run with
/// empty arguments (issue #215).
pub(crate) fn parse_tool_args(json_str: &str) -> Result<Value, serde_json::Error> {
    let trimmed = json_str.trim();
    if trimmed.is_empty() {
        return Ok(serde_json::json!({}));
    }
    serde_json::from_str(trimmed)
}

/// Validate parsed tool arguments against the tool's advertised JSON Schema.
///
/// Covers the structural keywords the built-in schemas use (type, required,
/// properties, items, enum, anyOf/oneOf, additionalProperties) plus common
/// constraint keywords: local `$ref`, `allOf`, `not`, `const`, `nullable`,
/// string length/pattern, numeric bounds/multipleOf, array/object cardinality,
/// `uniqueItems`, `prefixItems` and `additionalProperties` schemas. Unknown
/// keywords are ignored conservatively so a schema feature the tool interprets
/// differently never rejects a valid call.
pub(crate) fn validate_tool_input(schema: &Value, input: &Value) -> Result<(), String> {
    let mut errors = Vec::new();
    validate_schema_value(schema, input, "$", schema, 0, &mut errors);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

const MAX_SCHEMA_DEPTH: usize = 32;

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn schema_type_matches(expected: &str, value: &Value) -> bool {
    match expected {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        "integer" => {
            value.is_i64()
                || value.is_u64()
                || value.as_f64().is_some_and(|number| number.fract() == 0.0)
        }
        // Unknown type names are ignored rather than rejected.
        _ => true,
    }
}

fn describe_schema_type(schema_type: &Value) -> String {
    match schema_type {
        Value::String(expected) => expected.clone(),
        Value::Array(types) => types
            .iter()
            .filter_map(|entry| entry.as_str().map(String::from))
            .collect::<Vec<_>>()
            .join(" or "),
        _ => "a valid type".to_string(),
    }
}

fn resolve_local_ref<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    let pointer = reference.strip_prefix('#')?;
    if pointer.is_empty() {
        return Some(root);
    }
    if !pointer.starts_with('/') {
        return None;
    }
    root.pointer(pointer)
}

fn alternative_matches(
    alternative: &Value,
    value: &Value,
    path: &str,
    root: &Value,
    depth: usize,
) -> bool {
    let mut alternative_errors = Vec::new();
    validate_schema_value(
        alternative,
        value,
        path,
        root,
        depth + 1,
        &mut alternative_errors,
    );
    alternative_errors.is_empty()
}

fn validate_schema_value(
    schema: &Value,
    value: &Value,
    path: &str,
    root: &Value,
    depth: usize,
    errors: &mut Vec<String>,
) {
    let Some(schema_obj) = schema.as_object() else {
        return;
    };
    if depth >= MAX_SCHEMA_DEPTH {
        return;
    }

    if schema_obj.get("nullable").and_then(Value::as_bool) == Some(true) && value.is_null() {
        return;
    }

    if let Some(reference) = schema_obj.get("$ref").and_then(Value::as_str) {
        if let Some(target) = resolve_local_ref(root, reference) {
            validate_schema_value(target, value, path, root, depth + 1, errors);
        }
    }

    if let Some(all_of) = schema_obj.get("allOf").and_then(Value::as_array) {
        for subschema in all_of {
            validate_schema_value(subschema, value, path, root, depth + 1, errors);
        }
    }

    // anyOf: at least one alternative must validate.
    if let Some(any_of) = schema_obj.get("anyOf").and_then(Value::as_array) {
        if !any_of.is_empty()
            && !any_of
                .iter()
                .any(|alternative| alternative_matches(alternative, value, path, root, depth))
        {
            errors.push(format!("{path}: does not match any allowed anyOf schema"));
        }
    }

    // oneOf: exactly one alternative must validate.
    if let Some(one_of) = schema_obj.get("oneOf").and_then(Value::as_array) {
        if !one_of.is_empty() {
            let matches = one_of
                .iter()
                .filter(|alternative| alternative_matches(alternative, value, path, root, depth))
                .count();
            if matches == 0 {
                errors.push(format!("{path}: does not match any allowed oneOf schema"));
            } else if matches > 1 {
                errors.push(format!("{path}: matches more than one oneOf schema"));
            }
        }
    }

    if let Some(not_schema) = schema_obj.get("not") {
        if alternative_matches(not_schema, value, path, root, depth) {
            errors.push(format!("{path}: matches a disallowed 'not' schema"));
        }
    }

    if let Some(expected) = schema_obj.get("const") {
        if expected != value {
            errors.push(format!("{path}: must equal {expected}"));
        }
    }

    if let Some(type_schema) = schema_obj.get("type") {
        let matches = match type_schema {
            Value::String(expected) => schema_type_matches(expected, value),
            Value::Array(types) => types
                .iter()
                .filter_map(|entry| entry.as_str())
                .any(|expected| schema_type_matches(expected, value)),
            _ => true,
        };
        if !matches {
            errors.push(format!(
                "{path}: expected {}, got {}",
                describe_schema_type(type_schema),
                json_type_name(value)
            ));
            return;
        }
    }

    if let Some(enum_values) = schema_obj.get("enum").and_then(|v| v.as_array()) {
        if !enum_values.iter().any(|allowed| allowed == value) {
            let allowed_list = enum_values
                .iter()
                .map(|allowed| allowed.to_string())
                .collect::<Vec<_>>()
                .join(" | ");
            errors.push(format!("{path}: must be one of {allowed_list}"));
        }
    }

    match value {
        Value::String(text) => {
            let length = text.chars().count() as u64;
            if let Some(min) = schema_obj.get("minLength").and_then(Value::as_u64) {
                if length < min {
                    errors.push(format!("{path}: must be at least {min} characters"));
                }
            }
            if let Some(max) = schema_obj.get("maxLength").and_then(Value::as_u64) {
                if length > max {
                    errors.push(format!("{path}: must be at most {max} characters"));
                }
            }
            if let Some(pattern) = schema_obj.get("pattern").and_then(Value::as_str) {
                if let Ok(regex) = regex::Regex::new(pattern) {
                    if !regex.is_match(text) {
                        errors.push(format!("{path}: must match pattern {pattern:?}"));
                    }
                }
            }
        }
        Value::Number(number) => {
            if let Some(number) = number.as_f64() {
                if let Some(min) = schema_obj.get("minimum").and_then(Value::as_f64) {
                    if number < min {
                        errors.push(format!("{path}: must be at least {min}"));
                    }
                }
                if let Some(max) = schema_obj.get("maximum").and_then(Value::as_f64) {
                    if number > max {
                        errors.push(format!("{path}: must be at most {max}"));
                    }
                }
                if let Some(min) = schema_obj.get("exclusiveMinimum").and_then(Value::as_f64) {
                    if number <= min {
                        errors.push(format!("{path}: must be greater than {min}"));
                    }
                }
                if let Some(max) = schema_obj.get("exclusiveMaximum").and_then(Value::as_f64) {
                    if number >= max {
                        errors.push(format!("{path}: must be less than {max}"));
                    }
                }
                if let Some(step) = schema_obj.get("multipleOf").and_then(Value::as_f64) {
                    if step > 0.0 {
                        let quotient = number / step;
                        if (quotient - quotient.round()).abs() > 1e-9 {
                            errors.push(format!("{path}: must be a multiple of {step}"));
                        }
                    }
                }
            }
        }
        Value::Object(object) => {
            if let Some(min) = schema_obj.get("minProperties").and_then(Value::as_u64) {
                if (object.len() as u64) < min {
                    errors.push(format!("{path}: must have at least {min} properties"));
                }
            }
            if let Some(max) = schema_obj.get("maxProperties").and_then(Value::as_u64) {
                if (object.len() as u64) > max {
                    errors.push(format!("{path}: must have at most {max} properties"));
                }
            }
            if let Some(required) = schema_obj.get("required").and_then(|v| v.as_array()) {
                for field in required.iter().filter_map(|v| v.as_str()) {
                    if !object.contains_key(field) {
                        errors.push(format!("{path}.{field}: missing required field"));
                    }
                }
            }
            let properties = schema_obj.get("properties").and_then(|v| v.as_object());
            let additional_schema = match schema_obj.get("additionalProperties") {
                Some(Value::Bool(false)) => Some(None),
                Some(schema @ Value::Object(_)) => Some(Some(schema)),
                _ => None,
            };
            for (key, field_value) in object {
                match properties.and_then(|map| map.get(key)) {
                    Some(field_schema) => validate_schema_value(
                        field_schema,
                        field_value,
                        &format!("{path}.{key}"),
                        root,
                        depth + 1,
                        errors,
                    ),
                    None => match additional_schema {
                        Some(None) => errors.push(format!("{path}.{key}: unknown field")),
                        Some(Some(field_schema)) => validate_schema_value(
                            field_schema,
                            field_value,
                            &format!("{path}.{key}"),
                            root,
                            depth + 1,
                            errors,
                        ),
                        None => {}
                    },
                }
            }
        }
        Value::Array(items) => {
            if let Some(min) = schema_obj.get("minItems").and_then(Value::as_u64) {
                if (items.len() as u64) < min {
                    errors.push(format!("{path}: must have at least {min} items"));
                }
            }
            if let Some(max) = schema_obj.get("maxItems").and_then(Value::as_u64) {
                if (items.len() as u64) > max {
                    errors.push(format!("{path}: must have at most {max} items"));
                }
            }
            if schema_obj.get("uniqueItems").and_then(Value::as_bool) == Some(true) {
                let mut duplicate = false;
                'outer: for (index, item) in items.iter().enumerate() {
                    for other in &items[index + 1..] {
                        if item == other {
                            duplicate = true;
                            break 'outer;
                        }
                    }
                }
                if duplicate {
                    errors.push(format!("{path}: items must be unique"));
                }
            }
            let prefix_len = schema_obj
                .get("prefixItems")
                .and_then(Value::as_array)
                .map(|prefix| {
                    for (index, (item, schema)) in items.iter().zip(prefix.iter()).enumerate() {
                        validate_schema_value(
                            schema,
                            item,
                            &format!("{path}[{index}]"),
                            root,
                            depth + 1,
                            errors,
                        );
                    }
                    prefix.len()
                })
                .unwrap_or(0);
            if let Some(item_schema) = schema_obj.get("items") {
                if item_schema.is_object() {
                    for (index, item) in items.iter().enumerate().skip(prefix_len) {
                        validate_schema_value(
                            item_schema,
                            item,
                            &format!("{path}[{index}]"),
                            root,
                            depth + 1,
                            errors,
                        );
                    }
                }
            }
            if let Some(contains) = schema_obj.get("contains") {
                let matched = items
                    .iter()
                    .any(|item| alternative_matches(contains, item, path, root, depth));
                if !matched {
                    errors.push(format!(
                        "{path}: must contain an item matching the contains schema"
                    ));
                }
            }
        }
        _ => {}
    }
}

/// Whether a permission tier must be gated by the central backstop.
pub(crate) fn permission_level_is_gated(level: PermissionLevel) -> bool {
    level.requires_approval()
}

/// Whether a tool must be gated by the central backstop. Stateful coordination
/// tools are gated even when their capability tier is `None`.
fn tool_requires_backstop(tool: &dyn Tool) -> bool {
    tool.stateful() || permission_level_is_gated(tool.permission_level())
}

/// Synthesize a human-readable permission description for a tool that does not
/// gate itself, surfacing the tool name and a truncated preview of its input so
/// the user can see what is about to run.
pub(crate) fn synthesize_permission_description(name: &str, input: &Value) -> String {
    let rendered = serde_json::to_string(input).unwrap_or_default();
    let preview: String = rendered.chars().take(200).collect();
    if preview.is_empty() || preview == "{}" || preview == "null" {
        format!("Run tool '{}'", name)
    } else {
        format!("Run tool '{}' with input: {}", name, preview)
    }
}

/// Return whether a built-in file-mutator tool requires a structured spec when
/// spec-driven mode is enabled. Shell and interpreter tools are intentionally
/// outside this first slice because their arbitrary commands cannot be safely
/// classified here without duplicating the shell policy.
fn requires_plan_artifact(name: &str) -> bool {
    matches!(
        name,
        clawde_core::constants::TOOL_NAME_FILE_EDIT
            | clawde_core::constants::TOOL_NAME_FILE_WRITE
            | clawde_core::constants::TOOL_NAME_BATCH_EDIT
            | clawde_core::constants::TOOL_NAME_NOTEBOOK_EDIT
            | clawde_core::constants::TOOL_NAME_APPLY_PATCH
    )
}

/// Return a plan-gate error when spec-driven mode is enabled without a valid
/// structured spec in the current repository. This is intentionally checked
/// at the shared dispatcher rather than inside each file-mutator tool so every
/// covered mutator follows the same policy without duplicating tool semantics.
/// The spec review flow persists approval for the exact generated artifact and
/// active session. A stale, edited, unreviewed, or differently-generated spec
/// therefore cannot authorize this write.
fn plan_gate_error(
    name: &str,
    ctx: &ToolContext,
    active_task_id: Option<&str>,
) -> Option<ToolResult> {
    if !requires_plan_artifact(name) {
        return None;
    }
    // Normal sessions remain unchanged. An accepted implementation turn is
    // enforced even after the UI turns spec_mode off, because its task marker
    // explicitly carries the approval contract into the queued turn.
    if !ctx.config.spec_mode && active_task_id.is_none() {
        return None;
    }

    let project_root = clawde_core::git_utils::project_root(&ctx.working_dir);
    let approved = clawde_core::spec::Spec::approved_in(&project_root, &ctx.session_id);
    let Some((approved_path, approved_spec)) = approved.as_ref() else {
        return Some(ToolResult::error_with_code(
            ToolErrorCode::PlanBlocked,
            format!(
                "Plan approval required before '{}': spec-driven mode is enabled, but no current task-bound spec has been accepted for session '{}' in {}/specs/. Run /spec <task>, then accept it with /spec-review before making file changes.",
                name,
                ctx.session_id,
                project_root.display()
            ),
        ));
    };
    if active_task_id != Some(approved_spec.task_id.as_str()) {
        return Some(ToolResult::error_with_code(
            ToolErrorCode::PlanBlocked,
            format!(
                "Plan approval required before '{}': the accepted spec is bound to task '{}', not the current task. Generate and review a new /spec for this task.",
                name, approved_spec.task_id
            ),
        ));
    }
    // Phase D fail-closed boundary: an approved plan whose replan budget is
    // exhausted is Blocked, and a blocked plan must not authorize further
    // writes. Shell/interpreter tools remain outside this gate, so manual
    // recovery is still possible; continuing implementation requires a new
    // approved spec.
    if let Ok(raw_spec) = std::fs::read_to_string(approved_path) {
        let spec_hash = clawde_core::spec::Spec::content_hash(&raw_spec);
        if let Ok(Some(progress)) = clawde_core::PlanProgress::load_for(
            &project_root,
            &approved_spec.task_id,
            &ctx.session_id,
            &spec_hash,
        ) {
            match progress.status {
                clawde_core::PlanStatus::Blocked => {
                    return Some(ToolResult::error_with_code(
                        ToolErrorCode::PlanBlocked,
                        format!(
                            "Plan approval required before '{}': the approved plan for task '{}' is BLOCKED after exhausting its replan budget. Generate and accept a new /spec before making file changes.",
                            name, approved_spec.task_id
                        ),
                    ));
                }
                clawde_core::PlanStatus::Complete => {
                    return Some(ToolResult::error_with_code(
                        ToolErrorCode::PlanBlocked,
                        format!(
                            "Plan approval required before '{}': the approved plan for task '{}' is COMPLETE. Generate and accept a new /spec before making further file changes.",
                            name, approved_spec.task_id
                        ),
                    ));
                }
                clawde_core::PlanStatus::Active => {}
            }
        }
    }
    None
}

/// Execute a single tool invocation.
///
/// Test-only convenience wrapper (the query loop dispatches through
/// `execute_tool_for_task` with a task classification).
#[cfg(test)]
pub(crate) async fn execute_tool(
    name: &str,
    input: &Value,
    tools: &[Box<dyn Tool>],
    ctx: &ToolContext,
) -> ToolResult {
    execute_tool_for_task(name, input, tools, ctx, None).await
}

pub(crate) async fn execute_tool_for_task(
    name: &str,
    input: &Value,
    tools: &[Box<dyn Tool>],
    ctx: &ToolContext,
    active_task_id: Option<&str>,
) -> ToolResult {
    let requested_name = name.trim();
    let tool = find_tool_for_name(requested_name, tools);

    match tool {
        Some(tool) => {
            debug!(
                requested_tool = requested_name,
                resolved_tool = tool.name(),
                "Executing tool"
            );
            let explicitly_denied = ctx
                .config
                .disallowed_tools
                .iter()
                .any(|name| name.eq_ignore_ascii_case(tool.name()));
            let explicitly_allowed = ctx
                .config
                .allowed_tools
                .iter()
                .any(|name| name.eq_ignore_ascii_case(tool.name()));
            if explicitly_denied || (!ctx.config.allowed_tools.is_empty() && !explicitly_allowed) {
                warn!(
                    tool = tool.name(),
                    "Tool blocked by configured tool access rules"
                );
                return ToolResult::error_with_code(
                    ToolErrorCode::PermissionDenied,
                    format!(
                        "Tool '{}' is blocked by the configured tool access rules.",
                        tool.name()
                    ),
                );
            }
            let schema = tool.input_schema();
            if let Err(errors) = validate_tool_input(&schema, input) {
                warn!(
                    tool = tool.name(),
                    errors = %errors,
                    "Tool arguments failed schema validation"
                );
                return ToolResult::error_with_code(
                    ToolErrorCode::InvalidInput,
                    format!(
                        "Invalid arguments for tool '{}': {}. {}",
                        tool.name(),
                        errors,
                        ToolErrorCode::InvalidInput.recovery_hint()
                    ),
                );
            }
            if let Err(reason) = ctx.check_workspace_scope(tool, input) {
                warn!(
                    tool = tool.name(),
                    "Tool blocked outside configured workspace roots"
                );
                return ToolResult::error_with_code(ToolErrorCode::PermissionDenied, reason);
            }
            if let Some(blocked) = plan_gate_error(tool.name(), ctx, active_task_id) {
                warn!(tool = tool.name(), "Tool blocked by plan-artifact gate");
                return blocked;
            }

            // Offline and private network modes are a hard boundary for
            // outbound tools. Keep this before the permission handler so
            // bypass/allow rules cannot turn a restricted session back online.
            if unavailable_in_network_mode(&ctx.config, tool) {
                let mode = ctx.config.resolve_network_mode();
                warn!(
                    tool = tool.name(),
                    mode = mode.as_str(),
                    "Tool blocked by network mode"
                );
                return ToolResult::error_with_code(
                    ToolErrorCode::NetworkIsolationBlocked,
                    network_tool_blocked_message(tool.name(), mode),
                );
            }

            // Central permission backstop (issue #210): if a tool does not gate
            // itself (`self_gates() == false`) and requires a gated permission
            // level, prompt here BEFORE executing. On denial, return a blocked
            // result WITHOUT running the tool. Tools that already prompt
            // internally opt out via `self_gates() == true` (no double-prompt),
            // and read-only / no-permission tools are skipped. This makes a tool
            // that forgets to gate itself secure by default.
            if !tool.self_gates() && tool_requires_backstop(tool) && !explicitly_allowed {
                let canonical_name = tool.name();
                let description = synthesize_permission_description(canonical_name, input);
                if let Err(e) = ctx.check_permission_for_tool(tool, &description, false) {
                    warn!(
                        tool = canonical_name,
                        requested_tool = requested_name,
                        "Tool blocked by central permission backstop"
                    );
                    return ToolResult::error_with_code(
                        ToolErrorCode::PermissionDenied,
                        e.to_string(),
                    );
                }
            }
            let contract = tool.contract();
            let mut result = tool.execute(input.clone(), ctx).await;
            if contract.permits_automatic_retry()
                && result.error_code == Some(ToolErrorCode::Timeout)
                && !ctx.cancel_token.is_cancelled()
            {
                debug!(tool = tool.name(), "Retrying retry-safe tool after timeout");
                result = tool.execute(input.clone(), ctx).await;
            }
            result
        }
        None => {
            warn!(tool = requested_name, "Unknown or inactive tool requested");
            let hint = tool_name_hint(requested_name, tools);
            let registered_tool = clawde_tools::find_tool(requested_name);
            if registered_tool
                .as_deref()
                .is_some_and(|tool| unavailable_in_network_mode(&ctx.config, tool))
            {
                return ToolResult::error_with_code(
                    ToolErrorCode::NetworkIsolationBlocked,
                    network_tool_blocked_message(requested_name, ctx.config.resolve_network_mode()),
                );
            }
            let registered_elsewhere = registered_tool.is_some()
                || requested_name.eq_ignore_ascii_case(clawde_core::constants::TOOL_NAME_AGENT);
            if registered_elsewhere {
                ToolResult::error_with_code(
                    ToolErrorCode::ToolUnavailable,
                    format!(
                        "Tool '{}' is registered but not active in this session. {} Enable it in the agent/tool settings or use one of the active tools.",
                        requested_name,
                        active_tool_list(tools)
                    ),
                )
            } else if hint.is_empty() {
                ToolResult::error_with_code(
                    ToolErrorCode::UnknownTool,
                    format!(
                        "Unknown tool: {}. This tool is not available in the active tool set. {}",
                        requested_name,
                        active_tool_list(tools)
                    ),
                )
            } else {
                ToolResult::error_with_code(
                    ToolErrorCode::UnknownTool,
                    format!("Unknown tool: {}. {}", requested_name, hint),
                )
            }
        }
    }
}

/// Resolve a provider-supplied tool name against the registered tools.
/// Exact names win; a unique case-insensitive match is accepted as a recovery
/// path for providers that normalize tool names unexpectedly.
fn find_tool_for_name<'a>(name: &str, tools: &'a [Box<dyn Tool>]) -> Option<&'a dyn Tool> {
    let requested = name.trim();
    if let Some(tool) = tools.iter().find(|tool| tool.name() == requested) {
        return Some(tool.as_ref());
    }

    let mut matches = tools
        .iter()
        .filter(|tool| tool.name().eq_ignore_ascii_case(requested));
    let first = matches.next();
    if first.is_some() && matches.next().is_none() {
        first.map(|tool| tool.as_ref())
    } else {
        None
    }
}

fn unavailable_in_network_mode(config: &clawde_core::config::Config, tool: &dyn Tool) -> bool {
    clawde_core::network_mode_blocks_tool(
        config,
        tool.name(),
        tool.network_capable(),
        tool.available_in_ollama_isolated_mode(),
    )
}

/// Build a short recovery hint for a tool blocked by the session network mode.
fn network_tool_blocked_message(tool_name: &str, mode: clawde_core::NetworkMode) -> String {
    match mode {
        clawde_core::NetworkMode::Private => format!(
            "Tool '{}' is unavailable in network private mode because it is network-capable. Only WebSearch through strict SearXNG and MCP servers opted in with allowInPrivate are allowed; use /online for public access.",
            tool_name
        ),
        _ => format!(
            "Tool '{}' is unavailable in network offline mode because it is network-capable. Arbitrary shell and network tools remain blocked; use RunTests for validated local tests inside the network-isolated sandbox.",
            tool_name
        ),
    }
}

fn active_tool_list(tools: &[Box<dyn Tool>]) -> String {
    let mut names: Vec<&str> = tools.iter().map(|tool| tool.name()).collect();
    names.sort_unstable();
    names.truncate(12);
    if names.is_empty() {
        "No tools are active for this run.".to_string()
    } else {
        format!(
            "Active tools include: {}{}",
            names.join(", "),
            if tools.len() > names.len() {
                ", …"
            } else {
                "."
            }
        )
    }
}

/// Build a short recovery hint for an unknown provider-supplied tool name.
fn tool_name_hint(name: &str, tools: &[Box<dyn Tool>]) -> String {
    let requested = name.to_lowercase();
    let mut suggestions: Vec<(&str, usize)> = tools
        .iter()
        .filter_map(|tool| {
            let candidate = tool.name();
            let candidate_lower = candidate.to_lowercase();
            let score =
                if candidate_lower.contains(&requested) || requested.contains(&candidate_lower) {
                    100
                } else {
                    candidate_lower
                        .chars()
                        .zip(requested.chars())
                        .take_while(|(left, right)| left == right)
                        .count()
                };
            (score > 0).then_some((candidate, score))
        })
        .collect();
    suggestions.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    suggestions.truncate(3);

    if suggestions.is_empty() {
        String::new()
    } else {
        format!(
            "Available tools with a similar name: {}",
            suggestions
                .iter()
                .map(|(candidate, _)| *candidate)
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

/// Run a batch of tool-execution futures concurrently, abandoning them promptly
/// if `cancel_token` fires (issue #218).
///
/// Returns exactly one `ToolResult` per input future, in order, plus a bool that
/// is `true` iff the batch was cancelled before every tool finished. On the
/// happy path (no cancellation) this is `join_all` and the results are the real
/// tool outputs. On cancellation the in-flight futures are dropped (abandoned)
/// and every position is filled with a synthetic cancelled `ToolResult` so the
/// caller can still answer every `tool_use` and keep the message history valid.
pub(crate) async fn run_tool_batch<F>(
    exec_futures: Vec<F>,
    cancel_token: &tokio_util::sync::CancellationToken,
) -> (Vec<ToolResult>, bool)
where
    F: std::future::Future<Output = ToolResult>,
{
    let count = exec_futures.len();
    tokio::select! {
        results = futures::future::join_all(exec_futures) => (results, false),
        _ = cancel_token.cancelled() => {
            let cancelled = (0..count)
                .map(|_| ToolResult::error_with_code(ToolErrorCode::Cancelled, TOOL_CANCELLED_MSG))
                .collect();
            (cancelled, true)
        }
    }
}

/// Load persisted todos for `session_id` and return a nudge string if any are
/// incomplete (status != "completed"). Returns empty string otherwise.
pub(crate) fn build_todo_nudge(session_id: &str) -> String {
    let todos = clawde_tools::todo_write::load_todos(session_id);
    let incomplete_count = todos
        .iter()
        .filter(|t| t["status"].as_str() != Some("completed"))
        .count();
    if incomplete_count == 0 {
        String::new()
    } else {
        format!(
            "You have {} incomplete task{} in your TodoWrite list. \
             Make sure to complete all tasks before ending your response.",
            incomplete_count,
            if incomplete_count == 1 { "" } else { "s" }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    struct NamedTool(&'static str, PermissionLevel);

    struct RecordingPermissionHandler {
        seen_tool: Arc<parking_lot::Mutex<Option<String>>>,
    }

    struct DenyingPermissionHandler;

    impl clawde_core::permissions::PermissionHandler for DenyingPermissionHandler {
        fn check_permission(
            &self,
            _request: &clawde_core::permissions::PermissionRequest,
        ) -> clawde_core::permissions::PermissionDecision {
            clawde_core::permissions::PermissionDecision::Deny
        }

        fn request_permission(
            &self,
            _request: &clawde_core::permissions::PermissionRequest,
        ) -> clawde_core::permissions::PermissionDecision {
            clawde_core::permissions::PermissionDecision::Deny
        }
    }

    impl clawde_core::permissions::PermissionHandler for RecordingPermissionHandler {
        fn check_permission(
            &self,
            request: &clawde_core::permissions::PermissionRequest,
        ) -> clawde_core::permissions::PermissionDecision {
            *self.seen_tool.lock() = Some(request.tool_name.clone());
            clawde_core::permissions::PermissionDecision::Allow
        }

        fn request_permission(
            &self,
            request: &clawde_core::permissions::PermissionRequest,
        ) -> clawde_core::permissions::PermissionDecision {
            self.check_permission(request)
        }
    }

    #[async_trait::async_trait]
    impl Tool for NamedTool {
        fn name(&self) -> &str {
            self.0
        }

        fn description(&self) -> &str {
            "test tool"
        }

        fn permission_level(&self) -> PermissionLevel {
            self.1
        }

        fn input_schema(&self) -> Value {
            serde_json::json!({"type": "object"})
        }

        async fn execute(&self, _input: Value, _ctx: &ToolContext) -> ToolResult {
            ToolResult::success("named tool executed")
        }
    }

    fn test_context() -> ToolContext {
        ToolContext {
            working_dir: std::env::temp_dir(),
            permission_mode: clawde_core::config::PermissionMode::Default,
            permission_handler: Arc::new(clawde_core::permissions::AutoPermissionHandler {
                mode: clawde_core::config::PermissionMode::BypassPermissions,
            }),
            cost_tracker: clawde_core::cost::CostTracker::new(),
            session_id: "tool-dispatch-test".to_string(),
            file_history: Arc::new(parking_lot::Mutex::new(
                clawde_core::file_history::FileHistory::new(),
            )),
            current_turn: Arc::new(AtomicUsize::new(0)),
            non_interactive: true,
            mcp_manager: None,
            config: clawde_core::config::Config::default(),
            provider_registry: None,
            managed_agent_config: None,
            run_budget: None,
            effort: None,
            completion_notifier: None,
            pending_permissions: None,
            permission_manager: None,
            user_question_tx: None,
            autonomy: None,
            cancel_token: tokio_util::sync::CancellationToken::new(),
        }
    }

    #[test]
    fn every_builtin_definition_has_a_dispatch_match() {
        let tools = clawde_tools::all_tools();
        let advertised_names: Vec<String> =
            tools.iter().map(|tool| tool.to_definition().name).collect();

        assert!(advertised_names.iter().any(|name| name == "Bash"));
        for name in advertised_names {
            assert!(
                find_tool_for_name(&name, &tools).is_some(),
                "advertised tool must be executable: {name}"
            );
        }
    }

    #[tokio::test]
    async fn plan_gate_blocks_write_without_spec() {
        let mut ctx = test_context();
        ctx.config.spec_mode = true;
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(NamedTool("Edit", PermissionLevel::Write))];

        let result =
            execute_tool_for_task("Edit", &serde_json::json!({}), &tools, &ctx, None).await;

        assert!(result.is_error);
        assert!(result
            .content
            .contains("Plan approval required before 'Edit'"));
        assert!(result.content.contains("/spec <task>"));
        assert!(result.content.contains("/spec-review"));
    }

    #[tokio::test]
    async fn plan_gate_covers_all_concrete_file_mutators() {
        let dir = tempfile::tempdir().unwrap();
        let edit_path = dir.path().join("edit.txt");
        let batch_path = dir.path().join("batch.txt");
        let notebook_path = dir.path().join("notebook.ipynb");
        std::fs::write(&edit_path, "old\n").unwrap();
        std::fs::write(&batch_path, "old\n").unwrap();
        std::fs::write(
            &notebook_path,
            serde_json::json!({
                "cells": [{
                    "cell_type": "code",
                    "id": "c1",
                    "metadata": {},
                    "source": ["old\\n"],
                    "outputs": [],
                    "execution_count": null
                }],
                "metadata": {},
                "nbformat": 4,
                "nbformat_minor": 5
            })
            .to_string(),
        )
        .unwrap();

        let inputs = vec![
            (
                clawde_core::constants::TOOL_NAME_FILE_EDIT,
                serde_json::json!({
                    "file_path": edit_path,
                    "old_string": "old",
                    "new_string": "new"
                }),
            ),
            (
                clawde_core::constants::TOOL_NAME_FILE_WRITE,
                serde_json::json!({"file_path": dir.path().join("write.txt"), "content": "new"}),
            ),
            (
                clawde_core::constants::TOOL_NAME_BATCH_EDIT,
                serde_json::json!({"edits": [{
                    "file_path": batch_path,
                    "old_string": "old",
                    "new_string": "new"
                }]}),
            ),
            (
                clawde_core::constants::TOOL_NAME_NOTEBOOK_EDIT,
                serde_json::json!({
                    "notebook_path": notebook_path,
                    "cell_id": "cell-0",
                    "new_source": "new",
                    "edit_mode": "replace"
                }),
            ),
            (
                clawde_core::constants::TOOL_NAME_APPLY_PATCH,
                serde_json::json!({
                    "patch": r#"--- a/patch.txt
+++ b/patch.txt
@@ -0,0 +1,1 @@
+new
"#
                }),
            ),
        ];
        let tools: Vec<Box<dyn Tool>> = vec![
            Box::new(clawde_tools::FileEditTool),
            Box::new(clawde_tools::FileWriteTool),
            Box::new(clawde_tools::BatchEditTool),
            Box::new(clawde_tools::NotebookEditTool),
            Box::new(clawde_tools::ApplyPatchTool),
        ];

        let mut no_spec_ctx = test_context();
        no_spec_ctx.working_dir = dir.path().to_path_buf();
        no_spec_ctx.config.spec_mode = true;
        for (name, input) in &inputs {
            let result = execute_tool_for_task(name, input, &tools, &no_spec_ctx, None).await;
            assert!(result.is_error, "{name} must be blocked without a spec");
            assert!(
                result.content.contains("Plan approval required"),
                "{name} returned: {}",
                result.content
            );
        }

        let mut valid_spec_ctx = no_spec_ctx.clone();
        valid_spec_ctx.permission_handler = Arc::new(DenyingPermissionHandler);
        let accepted_spec_path = dir.path().join("specs/concrete-mutators.json");
        clawde_core::spec::Spec {
            task_id: "concrete-mutators-task".to_string(),
            task: "Exercise concrete mutators".to_string(),
            session_id: Some("tool-dispatch-test".to_string()),
            title: "Concrete mutator plan".to_string(),
            ..Default::default()
        }
        .write_to(&accepted_spec_path)
        .unwrap();
        clawde_core::spec::Spec::write_approval_for_session(
            &accepted_spec_path,
            "tool-dispatch-test",
        )
        .unwrap();
        for (name, input) in &inputs {
            let result = execute_tool_for_task(
                name,
                input,
                &tools,
                &valid_spec_ctx,
                Some("concrete-mutators-task"),
            )
            .await;
            assert!(
                result.is_error,
                "{name} must still reach normal permissions"
            );
            assert!(
                result.content.contains("Permission denied"),
                "{name} bypassed normal permissions: {}",
                result.content
            );
        }
    }

    #[tokio::test]
    async fn plan_gate_allows_write_with_valid_spec_and_preserves_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = test_context();
        ctx.working_dir = dir.path().to_path_buf();
        ctx.config.spec_mode = true;
        let spec_path = dir.path().join("specs/test-plan.json");
        clawde_core::spec::Spec {
            task_id: "test-plan-task".to_string(),
            task: "Test plan".to_string(),
            session_id: Some("tool-dispatch-test".to_string()),
            title: "Test plan".to_string(),
            ..Default::default()
        }
        .write_to(&spec_path)
        .unwrap();
        clawde_core::spec::Spec::write_approval_for_session(&spec_path, "tool-dispatch-test")
            .unwrap();
        let seen_tool = Arc::new(parking_lot::Mutex::new(None));
        ctx.permission_handler = Arc::new(RecordingPermissionHandler {
            seen_tool: seen_tool.clone(),
        });
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(NamedTool("Edit", PermissionLevel::Write))];

        let result = execute_tool_for_task(
            "Edit",
            &serde_json::json!({}),
            &tools,
            &ctx,
            Some("test-plan-task"),
        )
        .await;

        assert!(!result.is_error);
        assert_eq!(result.content, "named tool executed");
        assert_eq!(seen_tool.lock().as_deref(), Some("Edit"));
    }

    #[tokio::test]
    async fn plan_gate_blocks_writes_when_approved_plan_is_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = test_context();
        ctx.working_dir = dir.path().to_path_buf();
        ctx.config.spec_mode = true;
        let spec_path = dir.path().join("specs/test-plan.json");
        let spec = clawde_core::spec::Spec {
            task_id: "blocked-plan-task".to_string(),
            task: "Blocked plan".to_string(),
            session_id: Some("tool-dispatch-test".to_string()),
            title: "Blocked plan".to_string(),
            ..Default::default()
        };
        spec.write_to(&spec_path).unwrap();
        clawde_core::spec::Spec::write_approval_for_session(&spec_path, "tool-dispatch-test")
            .unwrap();
        // The approved plan exists but is fail-closed as Blocked (replan
        // budget exhausted) — a valid approval alone must not authorize
        // further structured writes.
        let raw = std::fs::read_to_string(&spec_path).unwrap();
        let mut progress = clawde_core::PlanProgress::initialize_for_spec(
            dir.path(),
            &spec_path,
            &raw,
            &spec,
            "tool-dispatch-test",
        )
        .unwrap();
        progress
            .block_active_step(clawde_core::PlanEvidence {
                kind: "blocked".to_string(),
                summary: "Replan budget exhausted.".to_string(),
                reference: Some("evidence/blocked.txt".to_string()),
            })
            .unwrap();
        progress.save(dir.path()).unwrap();
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(NamedTool("Edit", PermissionLevel::Write))];

        let result = execute_tool_for_task(
            "Edit",
            &serde_json::json!({}),
            &tools,
            &ctx,
            Some("blocked-plan-task"),
        )
        .await;

        assert!(
            result.is_error,
            "blocked plan must block writes: {}",
            result.content
        );
        assert!(result.content.contains("BLOCKED"));
        assert!(result.content.contains("Generate and accept a new /spec"));
    }

    #[tokio::test]
    async fn plan_gate_blocks_writes_when_approved_plan_is_complete() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = test_context();
        ctx.working_dir = dir.path().to_path_buf();
        ctx.config.spec_mode = true;
        let spec_path = dir.path().join("specs/test-plan.json");
        let spec = clawde_core::spec::Spec {
            task_id: "complete-plan-task".to_string(),
            task: "Complete plan".to_string(),
            session_id: Some("tool-dispatch-test".to_string()),
            title: "Complete plan".to_string(),
            ..Default::default()
        };
        spec.write_to(&spec_path).unwrap();
        clawde_core::spec::Spec::write_approval_for_session(&spec_path, "tool-dispatch-test")
            .unwrap();
        let raw = std::fs::read_to_string(&spec_path).unwrap();
        let mut progress = clawde_core::PlanProgress::initialize_for_spec(
            dir.path(),
            &spec_path,
            &raw,
            &spec,
            "tool-dispatch-test",
        )
        .unwrap();
        while progress.active_step_id.is_some() {
            progress
                .record_evidence(clawde_core::PlanEvidence {
                    kind: "complete".to_string(),
                    summary: "Approved step completed deterministically.".to_string(),
                    reference: Some("evidence/complete.txt".to_string()),
                })
                .unwrap();
            progress.complete_active_step().unwrap();
        }
        assert_eq!(progress.status, clawde_core::PlanStatus::Complete);
        progress.save(dir.path()).unwrap();
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(NamedTool("Edit", PermissionLevel::Write))];

        let result = execute_tool_for_task(
            "Edit",
            &serde_json::json!({}),
            &tools,
            &ctx,
            Some("complete-plan-task"),
        )
        .await;

        assert!(
            result.is_error,
            "complete plan must block writes: {}",
            result.content
        );
        assert!(result.content.contains("COMPLETE"));
        assert!(result.content.contains("Generate and accept a new /spec"));
    }

    #[tokio::test]
    async fn new_approved_spec_reopens_writes_after_terminal_plan() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = test_context();
        ctx.working_dir = dir.path().to_path_buf();
        ctx.config.spec_mode = true;
        let spec_path = dir.path().join("specs/test-plan.json");
        let session_id = "tool-dispatch-test";
        let initial_spec = clawde_core::spec::Spec {
            task_id: "complete-plan-task".to_string(),
            task: "Complete plan".to_string(),
            session_id: Some(session_id.to_string()),
            title: "Complete plan".to_string(),
            ..Default::default()
        };
        initial_spec.write_to(&spec_path).unwrap();
        clawde_core::spec::Spec::write_approval_for_session(&spec_path, session_id).unwrap();
        let raw = std::fs::read_to_string(&spec_path).unwrap();
        let mut progress = clawde_core::PlanProgress::initialize_for_spec(
            dir.path(),
            &spec_path,
            &raw,
            &initial_spec,
            session_id,
        )
        .unwrap();
        while progress.active_step_id.is_some() {
            progress
                .record_evidence(clawde_core::PlanEvidence {
                    kind: "complete".to_string(),
                    summary: "Initial approved plan completed.".to_string(),
                    reference: Some("evidence/complete.txt".to_string()),
                })
                .unwrap();
            progress.complete_active_step().unwrap();
        }
        assert_eq!(progress.status, clawde_core::PlanStatus::Complete);
        progress.save(dir.path()).unwrap();

        let replacement_spec = clawde_core::spec::Spec {
            task_id: "replacement-plan-task".to_string(),
            task: "Continue with a newly approved plan".to_string(),
            session_id: Some(session_id.to_string()),
            title: "Replacement plan".to_string(),
            ..Default::default()
        };
        replacement_spec.write_to(&spec_path).unwrap();
        clawde_core::spec::Spec::write_approval_for_session(&spec_path, session_id).unwrap();
        let replacement_raw = std::fs::read_to_string(&spec_path).unwrap();
        let replacement_progress = clawde_core::PlanProgress::load_for(
            dir.path(),
            &replacement_spec.task_id,
            session_id,
            &clawde_core::spec::Spec::content_hash(&replacement_raw),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            replacement_progress.status,
            clawde_core::PlanStatus::Active,
            "a fresh approval must initialize an active replacement plan"
        );
        assert_eq!(
            clawde_core::spec::Spec::approved_in(dir.path(), session_id)
                .unwrap()
                .1
                .task_id,
            replacement_spec.task_id
        );

        let tools: Vec<Box<dyn Tool>> = vec![Box::new(NamedTool("Edit", PermissionLevel::Write))];
        let result = execute_tool_for_task(
            "Edit",
            &serde_json::json!({}),
            &tools,
            &ctx,
            Some(&replacement_spec.task_id),
        )
        .await;
        assert!(
            !result.is_error,
            "a new approved spec must reopen writes: {}",
            result.content
        );
        assert_eq!(result.content, "named tool executed");
    }

    #[tokio::test]
    async fn plan_gate_rejects_unreviewed_and_stale_approval() {
        let dir = tempfile::tempdir().unwrap();
        let spec_path = dir.path().join("specs/task.json");
        let spec = clawde_core::spec::Spec {
            task_id: "task-one".to_string(),
            task: "Task one".to_string(),
            session_id: Some("tool-dispatch-test".to_string()),
            title: "Task one".to_string(),
            ..Default::default()
        };
        spec.write_to(&spec_path).unwrap();
        let mut ctx = test_context();
        ctx.working_dir = dir.path().to_path_buf();
        ctx.config.spec_mode = true;
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(NamedTool("Edit", PermissionLevel::Write))];

        let unreviewed = execute_tool("Edit", &serde_json::json!({}), &tools, &ctx).await;
        assert!(unreviewed.content.contains("Plan approval required"));

        clawde_core::spec::Spec::write_approval_for_session(&spec_path, &ctx.session_id).unwrap();
        let approved = execute_tool_for_task(
            "Edit",
            &serde_json::json!({}),
            &tools,
            &ctx,
            Some("task-one"),
        )
        .await;
        assert!(!approved.is_error);

        std::fs::write(
            &spec_path,
            spec.to_json().replace("Task one", "Task one changed"),
        )
        .unwrap();
        let stale = execute_tool("Edit", &serde_json::json!({}), &tools, &ctx).await;
        assert!(stale.content.contains("Plan approval required"));

        let mut wrong_session = ctx.clone();
        wrong_session.session_id = "different-session".to_string();
        let unrelated = execute_tool("Edit", &serde_json::json!({}), &tools, &wrong_session).await;
        assert!(unrelated.content.contains("Plan approval required"));
    }

    #[tokio::test]
    async fn plan_gate_is_disabled_by_default() {
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(NamedTool("Edit", PermissionLevel::Write))];

        let result = execute_tool("Edit", &serde_json::json!({}), &tools, &test_context()).await;

        assert!(!result.is_error);
        assert_eq!(result.content, "named tool executed");
    }

    #[tokio::test]
    async fn plan_gate_does_not_block_read_tools() {
        let mut ctx = test_context();
        ctx.config.spec_mode = true;
        let tools: Vec<Box<dyn Tool>> =
            vec![Box::new(NamedTool("Read", PermissionLevel::ReadOnly))];

        let result = execute_tool("Read", &serde_json::json!({}), &tools, &ctx).await;

        assert!(!result.is_error);
        assert_eq!(result.content, "named tool executed");
    }

    #[tokio::test]
    async fn dispatch_accepts_unique_case_insensitive_tool_name() {
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(clawde_tools::ToolSearchTool)];
        let result = execute_tool(
            " toolsearch ",
            &serde_json::json!({"query": ""}),
            &tools,
            &test_context(),
        )
        .await;
        assert!(
            !result.is_error,
            "case-insensitive dispatch failed: {}",
            result.content
        );
        assert!(result.content.contains("Empty query"));
    }

    #[test]
    fn offline_mode_blocks_arbitrary_shell_but_keeps_run_tests() {
        let offline = clawde_core::config::Config {
            network_mode: Some(clawde_core::NetworkMode::Offline),
            ..Default::default()
        };
        let private = clawde_core::config::Config {
            network_mode: Some(clawde_core::NetworkMode::Private),
            ..Default::default()
        };
        let bash = clawde_tools::find_tool("Bash").expect("Bash is registered");
        let run_tests = clawde_tools::find_tool("RunTests").expect("RunTests is registered");
        let run_lints = clawde_tools::find_tool("RunLints").expect("RunLints is registered");
        let web_search = clawde_tools::find_tool("WebSearch").expect("WebSearch is registered");
        let web_fetch = clawde_tools::find_tool("WebFetch").expect("WebFetch is registered");
        assert!(unavailable_in_network_mode(&offline, bash.as_ref()));
        assert!(!unavailable_in_network_mode(&offline, run_tests.as_ref()));
        assert!(!unavailable_in_network_mode(&offline, run_lints.as_ref()));
        // Private keeps only WebSearch; WebFetch connects directly and is blocked.
        assert!(!unavailable_in_network_mode(&private, web_search.as_ref()));
        assert!(unavailable_in_network_mode(&private, web_fetch.as_ref()));
        assert!(unavailable_in_network_mode(&private, bash.as_ref()));
    }

    #[test]
    fn network_tool_blocked_message_explains_the_mode() {
        let offline = network_tool_blocked_message("Bash", clawde_core::NetworkMode::Offline);
        assert!(offline.contains("network offline mode"));
        assert!(offline.contains("network-capable"));
        assert!(offline.contains("RunTests"));
        let private = network_tool_blocked_message("WebFetch", clawde_core::NetworkMode::Private);
        assert!(private.contains("network private mode"));
        assert!(private.contains("WebSearch"));
        assert!(private.contains("allowInPrivate"));
    }

    #[test]
    fn private_mode_admits_only_mcp_servers_opted_in_with_allow_in_private() {
        struct StubMcpTool;
        #[async_trait::async_trait]
        impl Tool for StubMcpTool {
            fn name(&self) -> &str {
                "searxng_web_url_read"
            }
            fn description(&self) -> &str {
                "stub MCP tool"
            }
            fn permission_level(&self) -> clawde_tools::PermissionLevel {
                clawde_tools::PermissionLevel::ReadOnly
            }
            fn network_capable(&self) -> bool {
                true
            }
            fn input_schema(&self) -> serde_json::Value {
                serde_json::json!({"type": "object"})
            }
            async fn execute(
                &self,
                _input: serde_json::Value,
                _ctx: &clawde_tools::ToolContext,
            ) -> clawde_tools::ToolResult {
                clawde_tools::ToolResult::success("ok")
            }
        }
        let mut config = clawde_core::config::Config {
            network_mode: Some(clawde_core::NetworkMode::Private),
            ..Default::default()
        };
        let tool = StubMcpTool;
        assert!(unavailable_in_network_mode(&config, &tool));
        config
            .mcp_servers
            .push(clawde_core::config::McpServerConfig {
                name: "searxng".to_string(),
                command: None,
                args: vec![],
                env: std::collections::HashMap::new(),
                url: Some("http://192.168.1.55:3008/mcp".to_string()),
                server_type: "http".to_string(),
                origin: clawde_core::config::McpServerOrigin::User,
                tools: vec![],
                read_only_tools: vec![],
                allow_in_private: true,
            });
        assert!(!unavailable_in_network_mode(&config, &tool));
        config.network_mode = Some(clawde_core::NetworkMode::Offline);
        assert!(unavailable_in_network_mode(&config, &tool));
    }

    #[tokio::test]
    async fn config_only_isolation_blocks_inactive_network_tool() {
        let mut ctx = test_context();
        ctx.config.provider_configs.insert(
            "ollama".to_string(),
            clawde_core::config::ProviderConfig {
                options: [("mode".to_string(), serde_json::json!("isolated"))]
                    .into_iter()
                    .collect(),
                ..Default::default()
            },
        );
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(clawde_tools::ToolSearchTool)];
        let result = execute_tool("Bash", &serde_json::json!({}), &tools, &ctx).await;
        assert!(result.is_error);
        assert_eq!(
            result.error_code,
            Some(ToolErrorCode::NetworkIsolationBlocked)
        );
        assert!(result.content.contains("network offline mode"));
    }

    #[tokio::test]
    async fn inactive_registered_tool_explains_how_to_recover() {
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(clawde_tools::ToolSearchTool)];
        let result = execute_tool("Bash", &serde_json::json!({}), &tools, &test_context()).await;
        assert!(result.is_error);
        assert!(result.content.contains("registered but not active"));
        assert!(result.content.contains("ToolSearch"));
    }

    #[tokio::test]
    async fn unknown_tool_error_suggests_similar_registered_name() {
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(clawde_tools::ToolSearchTool)];
        let result =
            execute_tool("ToolSeach", &serde_json::json!({}), &tools, &test_context()).await;
        assert!(result.is_error);
        assert!(result.content.contains("Unknown tool: ToolSeach."));
        assert!(
            result.content.contains("ToolSearch"),
            "missing recovery hint: {}",
            result.content
        );
    }

    #[tokio::test]
    async fn exact_name_wins_over_case_insensitive_candidates() {
        let tools: Vec<Box<dyn Tool>> = vec![
            Box::new(NamedTool("tool", PermissionLevel::None)),
            Box::new(NamedTool("Tool", PermissionLevel::None)),
        ];
        let result = execute_tool("Tool", &serde_json::json!({}), &tools, &test_context()).await;
        assert!(!result.is_error);
        assert_eq!(result.content, "named tool executed");
        assert_eq!(
            find_tool_for_name("Tool", &tools).map(Tool::name),
            Some("Tool")
        );
    }

    #[tokio::test]
    async fn ambiguous_case_insensitive_name_is_rejected() {
        let tools: Vec<Box<dyn Tool>> = vec![
            Box::new(NamedTool("tool", PermissionLevel::None)),
            Box::new(NamedTool("TOOL", PermissionLevel::None)),
        ];
        let result = execute_tool("ToOl", &serde_json::json!({}), &tools, &test_context()).await;
        assert!(result.is_error);
        assert!(result.content.starts_with("Unknown tool: ToOl."));
        assert!(result.content.contains("TOOL, tool"));
    }

    #[tokio::test]
    async fn unknown_name_without_match_keeps_legacy_error_text() {
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(NamedTool("Bash", PermissionLevel::None))];
        let result = execute_tool(
            "CompletelyUnknown",
            &serde_json::json!({}),
            &tools,
            &test_context(),
        )
        .await;
        assert!(result.is_error);
        assert!(result
            .content
            .starts_with("Unknown tool: CompletelyUnknown. This tool is not available"));
        assert!(result.content.contains("Active tools include: Bash."));
    }

    #[tokio::test]
    async fn case_insensitive_alias_uses_canonical_permission_name() {
        let seen_tool = Arc::new(parking_lot::Mutex::new(None));
        let mut ctx = test_context();
        ctx.permission_handler = Arc::new(RecordingPermissionHandler {
            seen_tool: seen_tool.clone(),
        });
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(NamedTool("Write", PermissionLevel::Write))];

        let result = execute_tool("write", &serde_json::json!({"path": "x"}), &tools, &ctx).await;
        assert!(!result.is_error);
        assert_eq!(seen_tool.lock().as_deref(), Some("Write"));
    }

    #[test]
    fn tool_schema_validation_reports_required_type_enum_and_nested_errors() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "timeout": {"type": "integer"},
                "mode": {"type": "string", "enum": ["fast", "slow"]},
                "items": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "required": ["id"],
                        "properties": {"id": {"type": "string"}}
                    }
                }
            },
            "required": ["command"]
        });
        let err = validate_tool_input(&schema, &serde_json::json!({})).unwrap_err();
        assert!(err.contains("$.command: missing required field"), "{err}");

        let err = validate_tool_input(
            &schema,
            &serde_json::json!({
                "command": 42,
                "timeout": "soon",
                "mode": "turbo",
                "items": [{"id": 1}]
            }),
        )
        .unwrap_err();
        assert!(
            err.contains("$.command: expected string, got number"),
            "{err}"
        );
        assert!(
            err.contains("$.timeout: expected integer, got string"),
            "{err}"
        );
        assert!(err.contains("$.mode: must be one of"), "{err}");
        assert!(
            err.contains("$.items[0].id: expected string, got number"),
            "{err}"
        );

        let ok = serde_json::json!({
            "command": "ls",
            "timeout": 5,
            "mode": "fast",
            "items": [{"id": "a"}]
        });
        assert!(validate_tool_input(&schema, &ok).is_ok());
    }

    #[test]
    fn tool_schema_validation_enforces_constraints_refs_and_unions() {
        let schema = serde_json::json!({
            "type": "object",
            "$defs": {
                "nonEmpty": {"type": "string", "minLength": 2, "maxLength": 4}
            },
            "properties": {
                "name": {"$ref": "#/$defs/nonEmpty"},
                "count": {"type": "integer", "minimum": 1, "maximum": 10, "multipleOf": 2},
                "ratio": {"type": "number", "exclusiveMinimum": 0, "exclusiveMaximum": 1},
                "code": {"type": "string", "pattern": "^[A-Z]{2}$"},
                "mode": {"type": "string", "nullable": true},
                "tags": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 2,
                    "uniqueItems": true,
                    "items": {"type": "string"}
                },
                "pair": {
                    "type": "array",
                    "prefixItems": [{"type": "string"}, {"type": "integer"}],
                    "items": false
                },
                "exact": {
                    "oneOf": [
                        {"type": "string", "const": "a"},
                        {"type": "string", "const": "b"}
                    ]
                },
                "both": {
                    "allOf": [{"type": "string", "minLength": 1}, {"pattern": "^x"}]
                },
                "extra": {
                    "type": "object",
                    "additionalProperties": {"type": "integer"}
                }
            },
            "required": ["name", "count"],
            "additionalProperties": false
        });
        let valid = serde_json::json!({
            "name": "ab",
            "count": 4,
            "ratio": 0.5,
            "code": "AB",
            "mode": null,
            "tags": ["x", "y"],
            "pair": ["a", 1],
            "exact": "b",
            "both": "xyz",
            "extra": {"k": 2}
        });
        assert!(validate_tool_input(&schema, &valid).is_ok());

        let err = validate_tool_input(
            &schema,
            &serde_json::json!({
                "name": "x",
                "count": 3,
                "ratio": 1.0,
                "code": "ab",
                "tags": ["x", "x"],
                "pair": ["a", "b"],
                "exact": "c",
                "both": "y",
                "extra": {"k": "no"}
            }),
        )
        .unwrap_err();
        assert!(
            err.contains("$.name: must be at least 2 characters"),
            "{err}"
        );
        assert!(err.contains("$.count: must be a multiple of 2"), "{err}");
        assert!(err.contains("$.ratio: must be less than 1"), "{err}");
        assert!(err.contains("$.code: must match pattern"), "{err}");
        assert!(err.contains("$.tags: items must be unique"), "{err}");
        assert!(
            err.contains("$.pair[1]: expected integer, got string"),
            "{err}"
        );
        assert!(
            err.contains("$.exact: does not match any allowed oneOf schema"),
            "{err}"
        );
        assert!(err.contains("$.both: must match pattern"), "{err}");
        assert!(
            err.contains("$.extra.k: expected integer, got string"),
            "{err}"
        );
        assert!(validate_tool_input(
            &schema,
            &serde_json::json!({"name": "ab", "count": 2, "hidden": 1})
        )
        .unwrap_err()
        .contains("$.hidden: unknown field"));
        assert!(validate_tool_input(
            &serde_json::json!({"oneOf": [{"type": "number"}, {"type": "integer"}]}),
            &serde_json::json!(1)
        )
        .unwrap_err()
        .contains("matches more than one oneOf schema"));
    }

    #[tokio::test]
    async fn workspace_scope_blocks_outside_paths_before_tool_execution() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let mut ctx = test_context();
        ctx.working_dir = workspace.path().to_path_buf();
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(NamedTool("Write", PermissionLevel::Write))];

        let blocked = execute_tool(
            "Write",
            &serde_json::json!({"file_path": outside.path().join("escape.txt")}),
            &tools,
            &ctx,
        )
        .await;
        assert!(blocked.is_error);
        assert_eq!(blocked.error_code, Some(ToolErrorCode::PermissionDenied));
        assert!(
            blocked.content.contains("outside the workspace roots"),
            "{}",
            blocked.content
        );

        let inside = execute_tool(
            "Write",
            &serde_json::json!({"file_path": workspace.path().join("ok.txt")}),
            &tools,
            &ctx,
        )
        .await;
        assert!(!inside.is_error, "{}", inside.content);

        ctx.config
            .additional_dirs
            .push(outside.path().to_path_buf());
        let allowed = execute_tool(
            "Write",
            &serde_json::json!({"file_path": outside.path().join("allowed.txt")}),
            &tools,
            &ctx,
        )
        .await;
        assert!(!allowed.is_error, "{}", allowed.content);
    }

    struct TimeoutProbeTool {
        name: &'static str,
        level: PermissionLevel,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Tool for TimeoutProbeTool {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            "timeout probe"
        }
        fn permission_level(&self) -> PermissionLevel {
            self.level
        }
        fn input_schema(&self) -> Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(&self, _input: Value, _ctx: &ToolContext) -> ToolResult {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ToolResult::error_with_code(ToolErrorCode::Timeout, "timed out")
        }
    }

    #[tokio::test]
    async fn automatic_retry_runs_only_for_retry_safe_tools() {
        let read_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let read_tools: Vec<Box<dyn Tool>> = vec![Box::new(TimeoutProbeTool {
            name: "Read",
            level: PermissionLevel::ReadOnly,
            calls: read_calls.clone(),
        })];
        let result =
            execute_tool("Read", &serde_json::json!({}), &read_tools, &test_context()).await;
        assert_eq!(result.error_code, Some(ToolErrorCode::Timeout));
        assert_eq!(
            read_calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "retry-safe tool gets one automatic retry on timeout"
        );

        let write_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let write_tools: Vec<Box<dyn Tool>> = vec![Box::new(TimeoutProbeTool {
            name: "Write",
            level: PermissionLevel::Write,
            calls: write_calls.clone(),
        })];
        let result = execute_tool(
            "Write",
            &serde_json::json!({}),
            &write_tools,
            &test_context(),
        )
        .await;
        assert_eq!(result.error_code, Some(ToolErrorCode::Timeout));
        assert_eq!(
            write_calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "mutating tool is never retried automatically"
        );
    }

    #[tokio::test]
    async fn isolated_mode_blocks_active_network_tool_even_if_allowlisted() {
        let mut ctx = test_context();
        ctx.config.provider_configs.insert(
            "ollama".to_string(),
            clawde_core::config::ProviderConfig {
                options: [("mode".to_string(), serde_json::json!("isolated"))]
                    .into_iter()
                    .collect(),
                ..Default::default()
            },
        );
        ctx.config.allowed_tools.push("Bash".to_string());
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(clawde_tools::PtyBashTool)];
        let result = execute_tool(
            "Bash",
            &serde_json::json!({"command": "echo hi"}),
            &tools,
            &ctx,
        )
        .await;
        assert_eq!(
            result.error_code,
            Some(ToolErrorCode::NetworkIsolationBlocked)
        );
        assert!(result.content.contains("network offline mode"));
    }

    #[tokio::test]
    async fn invalid_schema_arguments_return_invalid_input_before_execution() {
        struct SchemaTool;
        #[async_trait::async_trait]
        impl Tool for SchemaTool {
            fn name(&self) -> &str {
                "SchemaTool"
            }
            fn description(&self) -> &str {
                "schema test tool"
            }
            fn permission_level(&self) -> PermissionLevel {
                PermissionLevel::None
            }
            fn input_schema(&self) -> Value {
                serde_json::json!({
                    "type": "object",
                    "properties": {"path": {"type": "string"}},
                    "required": ["path"]
                })
            }
            async fn execute(&self, _input: Value, _ctx: &ToolContext) -> ToolResult {
                ToolResult::success("executed")
            }
        }

        let tools: Vec<Box<dyn Tool>> = vec![Box::new(SchemaTool)];
        let result = execute_tool(
            "SchemaTool",
            &serde_json::json!({}),
            &tools,
            &test_context(),
        )
        .await;
        assert!(result.is_error);
        assert_eq!(result.error_code, Some(ToolErrorCode::InvalidInput));
        assert!(
            result.content.contains("$.path: missing required field"),
            "{}",
            result.content
        );
        assert!(result.content.contains("recoverable"), "{}", result.content);
    }
}
