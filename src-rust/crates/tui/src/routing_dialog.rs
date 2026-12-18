// routing_dialog.rs — Task-routing dialog (`/routing edit`), audit spec §8.6.
//
// A modal that shows the current task-to-upstream assignments and lets the
// user pin specific upstreams per task. Pins are written to
// `providers.free.options.routing.task_preferences` (settings.json); saving
// with any pin also flips the routing strategy to `task_based` so the pins
// take effect (pinning implies task routing).
//
// Layout (centered modal):
//
//     ┌─ Task routing · strategy: auto ────────────────────── esc ┐
//     │  Tasks                  │  Upstreams for code generation │
//     │  ▸ code generation  …   │  [x] groq       Groq ·128K      │
//     │    code edit        …   │  [ ] google     Google ·vision ·128K │
//     │    reasoning        …   │  [ ] huggingface Hugging Face   │
//     │    …                   │   … (default)                   │
//     │                         │  ·128K = context window, ·vision = images │
//     │                         │                                 │
//     │  ↑/↓ j/k navigate · Tab/←/→ pane · p perf · space pin ·   │
//     │  r reset · a reset all · enter save · esc cancel          │
//     └───────────────────────────────────────────────────────────┘
//
// The left column shows each task's effective assignment: the pinned list
// when overridden, otherwise the built-in default preferences ("auto · …").
// Tab cycles the right pane between the pin list (Upstreams) and the
// model-performance leaderboard (Perf), which ranks every upstream by the
// same success-rate + latency key the router uses to auto-prioritize.

use std::cell::Cell;
use std::collections::HashMap;

use clawde_api::providers::free::{task_preference_ids, FreeProvider, TaskType, FREE_CATALOG};
use clawde_core::config::Config;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Widget};
use ratatui::Frame;

use crate::overlays::centered_rect;

// ---------------------------------------------------------------------------
// Palette
// ---------------------------------------------------------------------------

/// Border accent — violet, distinct from the clawde-pink used elsewhere.
const BORDER: Color = Color::Rgb(150, 120, 210);
/// Selected row background.
const SEL_BG: Color = Color::Rgb(66, 58, 96);
/// Pinned checkbox.
const PINNED: Color = Color::Rgb(110, 200, 140);
/// Unpinned checkbox / dim text.
const DIM: Color = Color::Rgb(120, 120, 132);
/// Built-in-default tag on an unpinned upstream.
const DEFAULT_TAG: Color = Color::Rgb(140, 150, 190);
/// Highlight text on the selected row.
const SEL_FG: Color = Color::Rgb(238, 238, 240);

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// Per-upstream per-task dispatch success rates
/// `(upstream_id, [(task_key, rate)])`, captured at open time for the
/// model-performance view (spec §8.6).
pub type TaskSuccessRates = Vec<(String, Vec<(String, Option<f64>)>)>;

/// Which pane the keyboard focus is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingPane {
    /// The seven task types.
    Tasks,
    /// The upstream checkbox list for the selected task.
    Upstreams,
    /// The ranked model-performance leaderboard for the selected task
    /// (spec §8.6): upstreams ordered by the same success-rate + latency
    /// key the router uses to auto-prioritize its plan.
    Perf,
}

/// Interactive state for the `/routing edit` task-pinning dialog.
#[derive(Debug)]
pub struct RoutingDialogState {
    pub visible: bool,
    /// Area used by the modal in the last render (click-outside detection).
    pub last_rect: Cell<Rect>,
    /// Index into `TaskType::ALL`.
    pub selected_task: usize,
    pub pane: RoutingPane,
    /// Index into `FREE_CATALOG` for the upstream pane.
    pub upstream_idx: usize,
    /// Scroll offset for the upstream pane.
    pub upstream_scroll: usize,
    /// Row count of the upstream pane in the last render, used to keep the
    /// cursor visible when the pane is shorter than the catalog.
    pub last_upstream_visible: Cell<usize>,
    /// Task key (`TaskType::key()`) → pinned upstream ids. An absent entry
    /// means "auto" (the built-in `task_preference_ids` apply).
    pub overrides: HashMap<String, Vec<String>>,
    /// Routing strategy when the dialog opened (shown in the header).
    pub strategy: String,
    /// Per-upstream average latency in seconds (`None` = no samples yet),
    /// captured at open time for the model-performance view (spec §8.6).
    pub latencies: Vec<(String, Option<f64>)>,
    /// Per-upstream dispatch success rate 0.0–1.0 (`None` = no dispatches
    /// yet), captured at open time for the model-performance view (spec
    /// §8.6).
    pub success_rates: Vec<(String, Option<f64>)>,
    /// Per-upstream per-task dispatch success rates (see [`TaskSuccessRates`]),
    /// captured at open time. When a task is selected in the left pane, the
    /// upstream pane's % column shows each upstream's rate FOR that task
    /// (falling back to the aggregate `success_rates` when the task has no
    /// recorded dispatches on that upstream).
    pub task_success_rates: TaskSuccessRates,
    /// Per-upstream capability metadata `(upstream_id, vision,
    /// context_window)` captured at open time, shown as badges in the
    /// upstream pane so users see why image/large requests skip some
    /// upstreams (spec §8.4 "capability match").
    pub capabilities: Vec<(String, bool, u32)>,
    /// Per-upstream cooldown state `(upstream_id, kind, retry_secs)` where
    /// `kind` is `"5xx"`, `"empty"`, or `"tool-cap"` (a short-lived routing
    /// demotion after the upstream ended a turn at its own tool-call cap),
    /// captured at open time so the upstream pane can show why a provider is
    /// currently being skipped or ordered lower.
    pub cooldowns: Vec<(String, String, Option<u64>)>,
    /// Per-upstream key-ring health `(upstream_id, active, total, retry)` for
    /// upstreams wrapped in a KeyRotatingProvider (2+ keys), captured at open
    /// time for the upstream pane's key-health dots.
    pub key_health: Vec<(String, usize, usize, Option<u64>)>,
    /// Per-upstream recorded dispatch counts `(upstream_id, n)` — the trust
    /// signal behind each success rate, captured at open time for the perf
    /// view's ranking tiers (spec §8.6).
    pub dispatch_counts: Vec<(String, u32)>,
}

/// One row of the perf leaderboard: an upstream ranked by the same
/// success-rate + latency key the router uses to order its task-preferred
/// group (spec §8.4 criterion 2 + §8.6 model-performance view).
#[derive(Debug, Clone)]
pub struct PerfRow {
    pub upstream_id: String,
    pub title: &'static str,
    /// 0 = confident (`is_confident_routing_history`, at least 5 effective
    /// dispatches), ordered by success rate then latency; 1 = learning (some
    /// history below the confidence threshold), ordered by latency; 2 = no
    /// history, trailing in catalog order.
    pub tier: u8,
    /// Task-aware success rate (0.0–1.0), falling back to the aggregate when
    /// the selected task has no recorded dispatch on this upstream.
    pub success_rate: Option<f64>,
    pub avg_latency: Option<f64>,
    pub dispatches: u32,
}

impl Default for RoutingDialogState {
    fn default() -> Self {
        Self {
            visible: false,
            last_rect: Cell::new(Rect::default()),
            selected_task: 0,
            pane: RoutingPane::Tasks,
            upstream_idx: 0,
            upstream_scroll: 0,
            last_upstream_visible: Cell::new(0),
            overrides: HashMap::new(),
            strategy: "auto".to_string(),
            latencies: Vec::new(),
            success_rates: Vec::new(),
            task_success_rates: Vec::new(),
            capabilities: Vec::new(),
            cooldowns: Vec::new(),
            key_health: Vec::new(),
            dispatch_counts: Vec::new(),
        }
    }
}

impl RoutingDialogState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Open the dialog, seeding the overrides from the live config's
    /// `providers.free.options.routing.task_preferences` plus the per-upstream
    /// model snapshots for the model-performance view (spec §8.6): latency,
    /// success rate (aggregate + per-task), capability badges, cooldown
    /// state, and key-ring health.
    pub fn open(
        &mut self,
        config: &Config,
        latencies: Vec<(String, Option<f64>)>,
        success_rates: Vec<(String, Option<f64>)>,
        task_success_rates: TaskSuccessRates,
        capabilities: Vec<(String, bool, u32)>,
        cooldowns: Vec<(String, String, Option<u64>)>,
        key_health: Vec<(String, usize, usize, Option<u64>)>,
        dispatch_counts: Vec<(String, u32)>,
    ) {
        self.overrides = parse_task_preferences(config);
        self.strategy = parse_routing_strategy(config);
        self.latencies = latencies;
        self.success_rates = success_rates;
        self.task_success_rates = task_success_rates;
        self.capabilities = capabilities;
        self.cooldowns = cooldowns;
        self.key_health = key_health;
        self.dispatch_counts = dispatch_counts;
        self.selected_task = 0;
        self.pane = RoutingPane::Tasks;
        self.upstream_idx = 0;
        self.upstream_scroll = 0;
        self.visible = true;
    }

    /// The recorded average latency for an upstream id, if any.
    pub fn latency_for(&self, upstream_id: &str) -> Option<f64> {
        self.latencies
            .iter()
            .find(|(id, _)| id == upstream_id)
            .and_then(|(_, avg)| *avg)
    }

    /// The recorded dispatch success rate for an upstream id, if any.
    pub fn success_rate_for(&self, upstream_id: &str) -> Option<f64> {
        self.success_rates
            .iter()
            .find(|(id, _)| id == upstream_id)
            .and_then(|(_, rate)| *rate)
    }

    /// The recorded per-task dispatch success rate for an upstream id and
    /// task key, if that upstream has any dispatch of the task.
    pub fn task_success_rate_for(&self, upstream_id: &str, task_key: &str) -> Option<f64> {
        self.task_success_rates
            .iter()
            .find(|(id, _)| id == upstream_id)
            .and_then(|(_, rates)| {
                rates
                    .iter()
                    .find(|(key, _)| key == task_key)
                    .and_then(|(_, rate)| *rate)
            })
    }

    /// The recorded dispatch count for an upstream id (0 when the snapshot
    /// has no entry — no recorded dispatches).
    pub fn dispatch_count_for(&self, upstream_id: &str) -> u32 {
        self.dispatch_counts
            .iter()
            .find(|(id, _)| id == upstream_id)
            .map(|(_, n)| *n)
            .unwrap_or(0)
    }

    /// The recorded capability metadata `(vision, context_window)` for an
    /// upstream id, if the snapshot captured it.
    pub fn capability_for(&self, upstream_id: &str) -> Option<(bool, u32)> {
        self.capabilities
            .iter()
            .find(|(id, _, _)| id == upstream_id)
            .map(|(_, vision, ctx)| (*vision, *ctx))
    }

    /// The recorded key-ring health `(active, total)` for an upstream id, if
    /// it has a key ring (2+ keys). `None` when the upstream has no ring.
    pub fn key_health_for(&self, upstream_id: &str) -> Option<(usize, usize)> {
        self.key_health
            .iter()
            .find(|(id, _, _, _)| id == upstream_id)
            .map(|(_, active, total, _)| (*active, *total))
    }

    /// The shortest remaining cooldown `(kind, retry_secs)` for an upstream
    /// id, if it is currently cooling down or carrying a tool-call-cap penalty
    /// (`kind` is `"5xx"`, `"empty"`, or `"tool-cap"`). `None` when the
    /// upstream has neither.
    pub fn cooldown_for(&self, upstream_id: &str) -> Option<(String, u64)> {
        self.cooldowns
            .iter()
            .filter(|(id, _, _)| id == upstream_id)
            .filter_map(|(_, kind, secs)| secs.map(|s| (kind.clone(), s)))
            .min_by_key(|(_, secs)| *secs)
    }

    pub fn close(&mut self) {
        self.visible = false;
    }

    /// The task currently selected in the left pane.
    pub fn current_task(&self) -> TaskType {
        TaskType::ALL[self.selected_task.min(TaskType::ALL.len() - 1)]
    }

    /// The pinned upstream ids for `task` (empty when the task is auto).
    pub fn task_override(&self, task: TaskType) -> &[String] {
        self.overrides
            .get(task.key())
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// The effective assignment summary shown in the left pane: the pinned
    /// list, or "auto · <top-2 built-in defaults>" when not overridden.
    pub fn assignment_summary(&self, task: TaskType) -> String {
        let pinned = self.task_override(task);
        if pinned.is_empty() {
            let defaults = task_preference_ids(task);
            let top: Vec<&str> = defaults.iter().take(2).copied().collect();
            format!("auto \u{b7} {}", top.join(","))
        } else {
            let ids: Vec<&str> = pinned.iter().map(|s| s.as_str()).collect();
            format!("pinned \u{b7} {}", ids.join(","))
        }
    }

    pub fn is_pinned(&self, upstream_id: &str) -> bool {
        self.task_override(self.current_task())
            .iter()
            .any(|id| id == upstream_id)
    }

    /// Pin/unpin the upstream at the current upstream-pane cursor position.
    pub fn toggle_selected_upstream(&mut self) {
        if let Some(upstream) = FREE_CATALOG.get(self.upstream_idx) {
            self.toggle_pin(upstream.id);
        }
    }

    pub fn toggle_pin(&mut self, upstream_id: &str) {
        let task = self.current_task();
        let entry = self.overrides.entry(task.key().to_string()).or_default();
        if let Some(pos) = entry.iter().position(|id| id == upstream_id) {
            entry.remove(pos);
        } else {
            entry.push(upstream_id.to_string());
        }
        if entry.is_empty() {
            self.overrides.remove(task.key());
        }
    }

    /// Clear the selected task's override (back to auto).
    pub fn reset_task(&mut self) {
        self.overrides.remove(self.current_task().key());
    }

    /// Clear every task's override.
    pub fn reset_all(&mut self) {
        self.overrides.clear();
    }

    pub fn has_pins(&self) -> bool {
        self.overrides.values().any(|v| !v.is_empty())
    }

    /// The non-empty override map, ready to persist as `task_preferences`.
    pub fn build_task_preferences(&self) -> HashMap<String, Vec<String>> {
        self.overrides
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// The model-performance leaderboard for `task`: every catalog upstream
    /// ranked by the same reliability key the router applies inside its
    /// task-preferred group (spec §8.4 criterion 2 + success-rate
    /// refinement) — tier 0 first (enough dispatches → success rate desc,
    /// then latency asc), then tier 1 (a couple of samples → latency asc),
    /// then tier 2 (no history → trailing, catalog order via the stable
    /// sort).
    ///
    /// The sort rate is the selected task's OWN success rate when recorded
    /// (falling back to the aggregate) — so for a task with dispatch history
    /// the ranking shows who performs best AT THAT TASK, which refines the
    /// router's aggregate-based ordering of its preferred group. The % and
    /// the ranking therefore always agree.
    pub fn perf_ranking_for(&self, task: TaskType) -> Vec<PerfRow> {
        let task_key = task.key();
        let mut rows: Vec<PerfRow> = FREE_CATALOG
            .iter()
            .map(|u| {
                let dispatches = self.dispatch_count_for(u.id);
                let rate = self
                    .task_success_rate_for(u.id, task_key)
                    .or_else(|| self.success_rate_for(u.id));
                let tier = match (dispatches, rate) {
                    (n, Some(_)) if FreeProvider::is_confident_routing_history(n) => 0,
                    (n, _) if n > 0 => 1,
                    _ => 2,
                };
                PerfRow {
                    upstream_id: u.id.to_string(),
                    title: u.title,
                    tier,
                    success_rate: rate,
                    avg_latency: self.latency_for(u.id),
                    dispatches,
                }
            })
            .collect();
        rows.sort_by(|a, b| {
            Self::perf_order_key(a)
                .partial_cmp(&Self::perf_order_key(b))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        rows
    }

    /// Ordering key for the perf leaderboard — mirrors the router's
    /// `preferred_order_key` tiering (see `FreeProvider::preferred_order_key`),
    /// with the task-aware rate substituted for the aggregate.
    fn perf_order_key(row: &PerfRow) -> (u8, f64, f64) {
        let avg = row.avg_latency.unwrap_or(f64::MAX);
        match (row.dispatches, row.success_rate) {
            (n, Some(rate)) if FreeProvider::is_confident_routing_history(n) => (0, -rate, avg),
            (n, _) if n > 0 => (1, 0.0, avg),
            _ => (2, 0.0, avg),
        }
    }

    // -----------------------------------------------------------------------
    // Navigation
    // -----------------------------------------------------------------------

    /// Move up within the active pane. The perf pane is a static ranked list
    /// (every upstream fits in the modal), so navigation is a no-op there.
    pub fn select_prev(&mut self) {
        match self.pane {
            RoutingPane::Tasks => {
                self.selected_task = self.selected_task.saturating_sub(1);
            }
            RoutingPane::Upstreams => {
                if self.upstream_idx > 0 {
                    self.upstream_idx -= 1;
                }
                self.scroll_upstream_into_view(self.last_upstream_visible.get().max(1));
            }
            RoutingPane::Perf => {}
        }
    }

    /// Move down within the active pane. The perf pane is a static ranked list
    /// (every upstream fits in the modal), so navigation is a no-op there.
    pub fn select_next(&mut self) {
        match self.pane {
            RoutingPane::Tasks => {
                if self.selected_task + 1 < TaskType::ALL.len() {
                    self.selected_task += 1;
                }
            }
            RoutingPane::Upstreams => {
                if self.upstream_idx + 1 < FREE_CATALOG.len() {
                    self.upstream_idx += 1;
                }
                self.scroll_upstream_into_view(self.last_upstream_visible.get().max(1));
            }
            RoutingPane::Perf => {}
        }
    }

    /// Keep the upstream cursor visible given a pane height of `visible` rows
    /// (called from the renderer with the computed list height).
    pub fn scroll_upstream_into_view(&mut self, visible: usize) {
        let visible = visible.max(1);
        if self.upstream_idx < self.upstream_scroll {
            self.upstream_scroll = self.upstream_idx;
        } else if self.upstream_idx >= self.upstream_scroll + visible {
            self.upstream_scroll = self.upstream_idx + 1 - visible;
        }
        self.upstream_scroll = self
            .upstream_scroll
            .min(FREE_CATALOG.len().saturating_sub(visible));
    }

    /// Switch the focused pane: Tasks → Upstreams → Perf → Tasks.
    pub fn switch_pane(&mut self) {
        self.pane = match self.pane {
            RoutingPane::Tasks => RoutingPane::Upstreams,
            RoutingPane::Upstreams => RoutingPane::Perf,
            RoutingPane::Perf => RoutingPane::Tasks,
        };
    }

    /// Jump straight to the perf (ranking) pane.
    pub fn show_perf(&mut self) {
        self.pane = RoutingPane::Perf;
    }
}

// ---------------------------------------------------------------------------
// Config parsing
// ---------------------------------------------------------------------------

fn routing_value(config: &Config) -> Option<&serde_json::Value> {
    config
        .provider_configs
        .get("free")
        .and_then(|pc| pc.options.get("routing"))
}

fn parse_task_preferences(config: &Config) -> HashMap<String, Vec<String>> {
    routing_value(config)
        .and_then(|v| v.get("task_preferences"))
        .and_then(|v| serde_json::from_value::<HashMap<String, Vec<String>>>(v.clone()).ok())
        .unwrap_or_default()
}

fn parse_routing_strategy(config: &Config) -> String {
    routing_value(config)
        .and_then(|v| v.get("strategy"))
        .and_then(|v| v.as_str())
        .unwrap_or("auto")
        .to_string()
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// Render the task-routing dialog as a centered modal.
pub fn render_routing_dialog(
    frame: &mut Frame,
    state: &RoutingDialogState,
    _vim_enabled: bool,
    size: Rect,
) {
    if !state.visible {
        return;
    }
    let width = 100.min(size.width.saturating_sub(2));
    let height = 22.min(size.height.saturating_sub(2));
    let area = centered_rect(width, height, size);
    state.last_rect.set(area);
    // auto and task_based both route by task, so neither needs the
    // "saving pins switches to task" note (that only applies when the
    // current strategy is sequential/random/latency).
    let strategy_note = if state.strategy == "task_based" || state.strategy == "auto" {
        format!("strategy: {}", state.strategy)
    } else {
        format!(
            "strategy: {} \u{b7} saving pins switches to task",
            state.strategy
        )
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(BORDER))
        .title(Line::from(vec![
            Span::styled(
                " Task routing \u{b7} ",
                Style::default().fg(SEL_FG).add_modifier(Modifier::BOLD),
            ),
            Span::styled(strategy_note, Style::default().fg(DEFAULT_TAG)),
        ]))
        .title_alignment(ratatui::layout::Alignment::Left);
    frame.render_widget(Clear, area);
    frame.render_widget(block.clone(), area);

    let inner = Rect {
        x: area.x + 1,
        y: area.y + 1,
        width: area.width.saturating_sub(2),
        height: area.height.saturating_sub(3), // reserve the hint row
    };
    let left_width = 40.min(inner.width.saturating_div(2));
    let right_area = Rect {
        x: inner.x + left_width,
        y: inner.y,
        width: inner.width.saturating_sub(left_width),
        height: inner.height,
    };
    let left_area = Rect {
        x: inner.x,
        y: inner.y,
        width: left_width,
        height: inner.height,
    };

    let buf = frame.buffer_mut();
    render_tasks_pane(buf, left_area, state);
    match state.pane {
        RoutingPane::Perf => render_perf_pane(buf, right_area, state),
        RoutingPane::Tasks | RoutingPane::Upstreams => {
            render_upstreams_pane(buf, right_area, state)
        }
    }

    // Hint row — one row above the bottom border (the inner rect already
    // leaves `area.height - 3` for the panes, so this row is free).
    let hint = "\u{2191}/\u{2193} j/k nav \u{b7} Tab/\u{2190}/\u{2192} pane \u{b7} p perf \u{b7} space pin \u{b7} r reset \u{b7} a reset all \u{b7} enter save \u{b7} esc";
    let hint_y = area.y + area.height - 2;
    for (i, ch) in hint.chars().enumerate() {
        if area.x + i as u16 >= area.x + area.width {
            break;
        }
        buf[(area.x + i as u16, hint_y)]
            .set_symbol(&ch.to_string())
            .set_style(Style::default().fg(DIM));
    }
}

fn render_tasks_pane(buf: &mut Buffer, area: Rect, state: &RoutingDialogState) {
    let pane = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(BORDER))
        .title(Span::styled(" Tasks ", Style::default().fg(BORDER)));
    pane.render(area, buf);
    let rows_start = area.y + 1;

    for (i, task) in TaskType::ALL.iter().enumerate() {
        let row_y = rows_start + i as u16;
        if row_y >= area.y + area.height - 1 {
            break;
        }
        let focused = state.pane == RoutingPane::Tasks && i == state.selected_task;
        let marker = if focused { "\u{25b8} " } else { "  " };
        let label = format!("{:<15}", task.label());
        let summary = state.assignment_summary(*task);
        let mut row = String::with_capacity(area.width as usize);
        row.push_str(marker);
        row.push_str(&label);
        row.push(' ');
        row.push_str(&summary);

        let style = if focused {
            Style::default()
                .fg(SEL_FG)
                .bg(SEL_BG)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(DIM)
        };
        draw_clipped(
            buf,
            area.x + 1,
            row_y,
            area.width.saturating_sub(2),
            &row,
            style,
        );
    }
}

fn render_upstreams_pane(buf: &mut Buffer, area: Rect, state: &RoutingDialogState) {
    let task = state.current_task();
    let pane = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(BORDER))
        .title(Span::styled(
            format!(" Upstreams for {} ", task.label()),
            Style::default().fg(BORDER),
        ));
    pane.render(area, buf);

    let inner_h = area.height.saturating_sub(2) as usize;
    if inner_h == 0 {
        return;
    }
    state.last_upstream_visible.set(inner_h);
    let defaults = task_preference_ids(task);

    for (i, upstream) in FREE_CATALOG.iter().enumerate() {
        let rel = i as isize - state.upstream_scroll as isize;
        if rel < 0 || rel >= inner_h as isize {
            continue;
        }
        let row_y = area.y + 1 + rel as u16;
        let focused = state.pane == RoutingPane::Upstreams && i == state.upstream_idx;
        let pinned = state.is_pinned(upstream.id);
        let is_default = defaults.contains(&upstream.id);

        let mut row = String::with_capacity(area.width as usize);
        row.push_str(if focused { "\u{25b8} " } else { "  " });
        if pinned {
            row.push_str("[x] ");
        } else {
            row.push_str("[ ] ");
        }
        row.push_str(upstream.id);
        row.push(' ');
        row.push_str(upstream.title);
        if !pinned && is_default {
            row.push_str(" (default)");
        }
        // Capability badges (spec §8.6 / §8.4 "capability match"): compact
        // context-window tag plus a vision tag when the upstream accepts
        // images — the same metadata the router's capability gate uses.
        if let Some((vision, ctx)) = state.capability_for(upstream.id) {
            row.push_str(&format!(" \u{b7}{}K", ctx / 1_000));
            if vision {
                row.push_str(" \u{b7}vision");
            }
        }
        // Key-health dots (spec §8.6): only upstreams wrapped in a
        // KeyRotatingProvider (2+ keys) report a ring — show active/total so
        // the user sees at a glance how many keys are left.
        if let Some((active, total)) = state.key_health_for(upstream.id) {
            if total > 1 {
                row.push_str(&format!(" \u{b7}{}/{}", active, total));
            }
        }
        // Cooldown tag (spec §8.6): an upstream currently cooling down (5xx or
        // empty-completion) shows the shortest remaining retry — the same state
        // the router skips it for at dispatch time. A tool-cap penalty is a
        // distinct, short-lived routing demotion and gets its own label so it
        // is not mistaken for a health problem.
        if let Some((kind, secs)) = state.cooldown_for(upstream.id) {
            let label = match kind.as_str() {
                "5xx" => "cool",
                "tool-cap" => "cap",
                _ => "empty",
            };
            row.push_str(&format!(" \u{b7}{} {}s", label, secs));
        }
        // Model-performance column (spec §8.6): average latency when recorded,
        // then dispatch success rate when any dispatch has been recorded. The
        // % column is task-aware: since this pane shows the upstreams for the
        // task selected in the left pane, prefer that task's own success rate
        // and fall back to the aggregate when the task has no dispatches on
        // this upstream.
        match state.latency_for(upstream.id) {
            Some(secs) => row.push_str(&format!("  {:.1}s", secs)),
            None => row.push_str("  \u{2014}"),
        }
        let rate = state
            .task_success_rate_for(upstream.id, task.key())
            .or_else(|| state.success_rate_for(upstream.id));
        match rate {
            Some(rate) => row.push_str(&format!("  {:>3.0}%", rate * 100.0)),
            None => row.push_str("  \u{2014}"),
        }

        let style = if focused {
            Style::default()
                .fg(SEL_FG)
                .bg(SEL_BG)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(if pinned { PINNED } else { DIM })
        };
        draw_clipped(
            buf,
            area.x + 1,
            row_y,
            area.width.saturating_sub(2),
            &row,
            style,
        );
    }
}
/// Render the model-performance leaderboard for the selected task.
///
/// Lists every catalog upstream ranked by the router's reliability key
/// (see [`RoutingDialogState::perf_ranking_for`]) so the user sees, at a
/// glance, which upstreams perform best for this task and how much history
/// each ranking is based on.
fn render_perf_pane(buf: &mut Buffer, area: Rect, state: &RoutingDialogState) {
    let task = state.current_task();
    let pane = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(BORDER))
        .title(Span::styled(
            format!(" Perf ranking \u{b7} {} ", task.label()),
            Style::default().fg(BORDER),
        ));
    pane.render(area, buf);

    // Bottom note — what the ordering means.
    let note_y = area.y + area.height - 2;
    let note = "task ranking: reliable (\u{2265}3 dispatch) \u{2192} learning \u{2192} no history";
    for (i, ch) in note.chars().enumerate() {
        if i as u16 >= area.width.saturating_sub(2) {
            break;
        }
        buf[(area.x + 1 + i as u16, note_y)]
            .set_symbol(&ch.to_string())
            .set_style(Style::default().fg(DEFAULT_TAG));
    }

    let rows = state.perf_ranking_for(task);
    for (i, row) in rows.iter().enumerate() {
        let row_y = area.y + 1 + i as u16;
        if row_y >= note_y {
            break;
        }
        let rank = i + 1;
        let is_first = rank == 1;
        let rate = match row.success_rate {
            Some(r) => format!("{:>3.0}%", r * 100.0),
            None => "   \u{2014}".to_string(),
        };
        let latency = match row.avg_latency {
            Some(secs) => format!("{:.1}s", secs),
            None => "\u{2014}".to_string(),
        };
        let tier_label = match row.tier {
            0 => "reliable",
            1 => "learning",
            _ => "no history",
        };
        let text = format!(
            "#{:<3}{} \u{b7} {:<12}{} \u{b7} {} \u{b7} {} \u{b7} {}",
            rank, row.upstream_id, row.title, rate, latency, row.dispatches, tier_label,
        );
        let style = if is_first {
            Style::default()
                .fg(SEL_FG)
                .bg(SEL_BG)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(DIM)
        };
        draw_clipped(
            buf,
            area.x + 1,
            row_y,
            area.width.saturating_sub(2),
            &text,
            style,
        );
    }
}

/// Write `text` at (x, y), clipping to `max_chars` display columns with an
/// ellipsis when the text is cut short. Uses display width (not char count)
/// so wide characters (CJK, emoji) occupy the correct number of cells.
fn draw_clipped(buf: &mut Buffer, x: u16, y: u16, max_chars: u16, text: &str, style: Style) {
    use unicode_width::UnicodeWidthChar;

    if max_chars == 0 {
        return;
    }
    let max = max_chars as usize;
    let mut col = 0usize;
    let mut char_idx = 0usize;
    let chars: Vec<char> = text.chars().collect();
    // Find how many chars fit, reserving 1 column for the ellipsis when needed.
    let fits = if unicode_width::UnicodeWidthStr::width(text) > max {
        max.saturating_sub(1) // leave room for ellipsis
    } else {
        max
    };
    for (i, &ch) in chars.iter().enumerate() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(1);
        if col + cw > fits {
            break;
        }
        col += cw;
        char_idx = i + 1;
    }
    // Write each character at the correct column offset.
    let mut cx = x;
    for &ch in &chars[..char_idx] {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(1);
        buf[(cx, y)].set_symbol(&ch.to_string()).set_style(style);
        cx += cw as u16;
    }
    if unicode_width::UnicodeWidthStr::width(text) > max {
        buf[(cx, y)].set_symbol("\u{2026}").set_style(style);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn config_with(prefs: Option<serde_json::Value>, strategy: &str) -> Config {
        let mut routing = serde_json::json!({ "strategy": strategy });
        if let Some(p) = prefs {
            routing["task_preferences"] = p;
        }
        let mut options = std::collections::HashMap::new();
        options.insert("routing".to_string(), routing);
        let mut provider_configs = std::collections::HashMap::new();
        provider_configs.insert(
            "free".to_string(),
            clawde_core::config::ProviderConfig {
                options,
                ..Default::default()
            },
        );
        Config {
            provider_configs,
            ..Default::default()
        }
    }

    #[test]
    fn open_parses_existing_overrides_and_strategy() {
        let cfg = config_with(
            Some(serde_json::json!({ "code_generation": ["groq", "cerebras"] })),
            "task_based",
        );
        let mut dialog = RoutingDialogState::new();
        dialog.open(
            &cfg,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        assert!(dialog.visible);
        assert_eq!(dialog.strategy, "task_based");
        assert_eq!(
            dialog.task_override(TaskType::CodeGeneration),
            &["groq".to_string(), "cerebras".to_string()][..]
        );
        assert!(dialog.task_override(TaskType::Reasoning).is_empty());
    }

    #[test]
    fn toggle_pin_adds_and_removes() {
        let mut dialog = RoutingDialogState::new();
        dialog.open(
            &Config::default(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        dialog.selected_task = 0; // CodeGeneration
        assert!(!dialog.is_pinned("groq"));
        dialog.toggle_pin("groq");
        assert!(dialog.is_pinned("groq"));
        assert_eq!(
            dialog.task_override(TaskType::CodeGeneration),
            &["groq".to_string()][..]
        );
        dialog.toggle_pin("groq");
        assert!(!dialog.is_pinned("groq"));
        // Removing the last pin drops the override entry entirely.
        assert!(dialog.task_override(TaskType::CodeGeneration).is_empty());
        assert!(dialog.overrides.is_empty());
    }

    #[test]
    fn reset_task_and_reset_all_clear_overrides() {
        let cfg = config_with(
            Some(serde_json::json!({
                "code_generation": ["groq"],
                "reasoning": ["google"]
            })),
            "task_based",
        );
        let mut dialog = RoutingDialogState::new();
        dialog.open(
            &cfg,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        dialog.selected_task = 0;
        dialog.reset_task();
        assert!(dialog.task_override(TaskType::CodeGeneration).is_empty());
        assert!(dialog.has_pins());
        dialog.reset_all();
        assert!(!dialog.has_pins());
        assert!(dialog.build_task_preferences().is_empty());
    }

    #[test]
    fn build_task_preferences_drops_empty_entries() {
        let mut dialog = RoutingDialogState::new();
        dialog.open(
            &Config::default(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        dialog.toggle_pin("groq");
        dialog.toggle_pin("groq"); // back to empty
        assert!(dialog.build_task_preferences().is_empty());
        dialog.toggle_pin("groq");
        let prefs = dialog.build_task_preferences();
        assert_eq!(
            prefs.get("code_generation"),
            Some(&vec!["groq".to_string()])
        );
    }

    #[test]
    fn assignment_summary_shows_pins_or_auto_defaults() {
        let mut dialog = RoutingDialogState::new();
        dialog.open(
            &Config::default(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        let auto = dialog.assignment_summary(TaskType::Verification);
        assert!(auto.starts_with("auto \u{b7} "), "got: {auto}");
        dialog.toggle_pin("groq");
        let pinned = dialog.assignment_summary(TaskType::CodeGeneration);
        assert!(pinned.starts_with("pinned \u{b7} groq"), "got: {pinned}");
    }

    #[test]
    fn navigation_clamps_to_bounds() {
        let mut dialog = RoutingDialogState::new();
        dialog.open(
            &Config::default(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        dialog.select_prev();
        assert_eq!(dialog.selected_task, 0);
        for _ in 0..10 {
            dialog.select_next();
        }
        assert_eq!(dialog.selected_task, TaskType::ALL.len() - 1);

        dialog.switch_pane();
        assert_eq!(dialog.pane, RoutingPane::Upstreams);
        dialog.select_next();
        assert_eq!(dialog.upstream_idx, 1);
        for _ in 0..20 {
            dialog.select_next();
        }
        assert_eq!(dialog.upstream_idx, FREE_CATALOG.len() - 1);
        dialog.scroll_upstream_into_view(5);
        assert!(dialog.upstream_scroll <= FREE_CATALOG.len().saturating_sub(5));
    }

    #[test]
    fn open_captures_latency_snapshot() {
        let mut dialog = RoutingDialogState::new();
        dialog.open(
            &Config::default(),
            vec![
                ("groq".to_string(), Some(1.25)),
                ("cerebras".to_string(), None),
            ],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(dialog.latency_for("groq"), Some(1.25));
        assert_eq!(dialog.latency_for("cerebras"), None);
        // Unknown upstreams (e.g. not configured) are absent.
        assert_eq!(dialog.latency_for("google"), None);
    }

    #[test]
    fn open_captures_success_rate_snapshot() {
        let mut dialog = RoutingDialogState::new();
        dialog.open(
            &Config::default(),
            Vec::new(),
            vec![
                ("groq".to_string(), Some(0.8)),
                ("cerebras".to_string(), None),
            ],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(dialog.success_rate_for("groq"), Some(0.8));
        assert_eq!(dialog.success_rate_for("cerebras"), None);
        // Unknown upstreams (e.g. not configured) are absent.
        assert_eq!(dialog.success_rate_for("google"), None);
    }

    #[test]
    fn open_captures_task_success_rate_snapshot() {
        let mut dialog = RoutingDialogState::new();
        dialog.open(
            &Config::default(),
            Vec::new(),
            Vec::new(),
            vec![
                (
                    "groq".to_string(),
                    vec![
                        ("code_generation".to_string(), Some(0.5)),
                        ("verification".to_string(), Some(1.0)),
                    ],
                ),
                ("cerebras".to_string(), Vec::new()),
            ],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(
            dialog.task_success_rate_for("groq", "code_generation"),
            Some(0.5)
        );
        assert_eq!(
            dialog.task_success_rate_for("groq", "verification"),
            Some(1.0)
        );
        // Tasks without recorded dispatches on that upstream are absent.
        assert_eq!(dialog.task_success_rate_for("groq", "reasoning"), None);
        // Upstreams without any per-task data, and unknown upstreams, absent.
        assert_eq!(
            dialog.task_success_rate_for("cerebras", "code_generation"),
            None
        );
        assert_eq!(
            dialog.task_success_rate_for("google", "code_generation"),
            None
        );
    }

    #[test]
    fn open_captures_capability_snapshot() {
        let mut dialog = RoutingDialogState::new();
        dialog.open(
            &Config::default(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec![
                ("google".to_string(), true, 128_000),
                ("poolside".to_string(), false, 128_000),
            ],
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(dialog.capability_for("google"), Some((true, 128_000)));
        assert_eq!(dialog.capability_for("poolside"), Some((false, 128_000)));
        // Unknown upstreams (e.g. not configured) are absent.
        assert_eq!(dialog.capability_for("groq"), None);
    }

    #[test]
    fn open_captures_cooldown_and_key_health_snapshots() {
        let mut dialog = RoutingDialogState::new();
        dialog.open(
            &Config::default(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec![
                ("groq".to_string(), "5xx".to_string(), Some(45)),
                ("groq".to_string(), "empty".to_string(), Some(120)),
                ("cerebras".to_string(), "5xx".to_string(), None),
                ("google".to_string(), "tool-cap".to_string(), Some(90)),
            ],
            vec![("google".to_string(), 2, 3, Some(60))],
            Vec::new(),
        );
        // cooldown_for returns the SHORTEST remaining retry across kinds.
        assert_eq!(dialog.cooldown_for("groq"), Some(("5xx".to_string(), 45)));
        // A cooldown entry with retry None is treated as not active.
        assert_eq!(dialog.cooldown_for("cerebras"), None);
        // A tool-call-cap penalty rides the same snapshot with its own kind.
        assert_eq!(
            dialog.cooldown_for("google"),
            Some(("tool-cap".to_string(), 90))
        );
        // key_health_for exposes the ring only for key-rotating upstreams.
        assert_eq!(dialog.key_health_for("google"), Some((2, 3)));
        assert_eq!(dialog.key_health_for("groq"), None);
    }

    #[test]
    fn perf_ranking_orders_by_reliability_then_latency() {
        let mut dialog = RoutingDialogState::new();
        dialog.open(
            &Config::default(),
            vec![
                ("groq".to_string(), Some(0.4)),
                ("google".to_string(), Some(1.0)),
                ("nvidia".to_string(), Some(0.2)),
            ],
            vec![
                ("groq".to_string(), Some(1.0)),
                ("google".to_string(), Some(1.0)),
                ("nvidia".to_string(), Some(0.8)),
            ],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec![
                ("groq".to_string(), 5),
                ("google".to_string(), 5),
                ("nvidia".to_string(), 5),
            ],
        );
        let rows = dialog.perf_ranking_for(TaskType::CodeGeneration);
        // Tier-0 (reliable) upstreams lead: 100% groq before 100% google
        // (same rate, faster latency), then 80% nvidia. No-history
        // upstreams trail behind them.
        let ids: Vec<&str> = rows
            .iter()
            .take(3)
            .map(|r| r.upstream_id.as_str())
            .collect();
        assert_eq!(ids, vec!["groq", "google", "nvidia"]);
        assert!(rows.iter().all(|r| r.tier == 0 || r.tier == 2));
        assert!(rows.iter().skip(3).all(|r| r.tier == 2));
    }

    #[test]
    fn perf_ranking_tiers_by_dispatch_count() {
        let mut dialog = RoutingDialogState::new();
        dialog.open(
            &Config::default(),
            Vec::new(),
            vec![
                ("groq".to_string(), Some(1.0)),
                ("google".to_string(), Some(1.0)),
            ],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec![("groq".to_string(), 8), ("google".to_string(), 2)],
        );
        let rows = dialog.perf_ranking_for(TaskType::CodeGeneration);
        // groq has enough history (8 ≥ 3) → reliable; google (2) is still
        // learning; an upstream with no snapshot data → no history, trailing.
        let groq = rows.iter().find(|r| r.upstream_id == "groq").unwrap();
        let google = rows.iter().find(|r| r.upstream_id == "google").unwrap();
        let no_history = rows.iter().find(|r| r.upstream_id == "zai").unwrap();
        assert_eq!(groq.tier, 0);
        assert_eq!(google.tier, 1);
        assert_eq!(no_history.tier, 2);
        assert_eq!(groq.dispatches, 8);
        assert_eq!(google.dispatches, 2);
        let groq_pos = rows.iter().position(|r| r.upstream_id == "groq").unwrap();
        let google_pos = rows.iter().position(|r| r.upstream_id == "google").unwrap();
        let no_history_pos = rows.iter().position(|r| r.upstream_id == "zai").unwrap();
        assert!(groq_pos < google_pos);
        assert!(google_pos < no_history_pos);
    }

    #[test]
    fn perf_ranking_uses_task_specific_rate() {
        let mut dialog = RoutingDialogState::new();
        dialog.open(
            &Config::default(),
            Vec::new(),
            vec![("groq".to_string(), Some(1.0))],
            vec![(
                "groq".to_string(),
                vec![("code_generation".to_string(), Some(0.0))],
            )],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec![("groq".to_string(), 5)],
        );
        // The % shown is the SELECTED task's own rate (0% on code_generation)
        // even though groq's aggregate is 100% — the same task-aware rule the
        // upstream pane uses.
        let rows = dialog.perf_ranking_for(TaskType::CodeGeneration);
        let groq = rows.iter().find(|r| r.upstream_id == "groq").unwrap();
        assert_eq!(groq.success_rate, Some(0.0));
        // Switching to a task groq has no recorded dispatch for falls back to
        // the aggregate.
        let rows = dialog.perf_ranking_for(TaskType::Reasoning);
        let groq = rows.iter().find(|r| r.upstream_id == "groq").unwrap();
        assert_eq!(groq.success_rate, Some(1.0));
    }

    #[test]
    fn switch_pane_cycles_through_perf() {
        let mut dialog = RoutingDialogState::new();
        dialog.open(
            &Config::default(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(dialog.pane, RoutingPane::Tasks);
        dialog.switch_pane();
        assert_eq!(dialog.pane, RoutingPane::Upstreams);
        dialog.switch_pane();
        assert_eq!(dialog.pane, RoutingPane::Perf);
        dialog.show_perf();
        assert_eq!(dialog.pane, RoutingPane::Perf);
        dialog.switch_pane();
        assert_eq!(dialog.pane, RoutingPane::Tasks);
        // Navigation in the static perf pane is a no-op (no panic, no cursor
        // movement).
        dialog.show_perf();
        dialog.select_prev();
        dialog.select_next();
        assert_eq!(dialog.pane, RoutingPane::Perf);
    }

    #[test]
    fn scroll_keeps_cursor_visible() {
        let mut dialog = RoutingDialogState::new();
        dialog.open(
            &Config::default(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        dialog.switch_pane();
        dialog.last_upstream_visible.set(5);
        // Navigate past the window — select_next must scroll to keep the
        // cursor in view (production path, no manual scroll call).
        for _ in 0..10 {
            dialog.select_next();
        }
        assert!(dialog.upstream_idx < dialog.upstream_scroll + 5);
        assert!(dialog.upstream_idx >= dialog.upstream_scroll);
        // And back up again.
        for _ in 0..10 {
            dialog.select_prev();
        }
        assert!(dialog.upstream_idx < dialog.upstream_scroll + 5);
        assert!(dialog.upstream_idx >= dialog.upstream_scroll);
    }
}
