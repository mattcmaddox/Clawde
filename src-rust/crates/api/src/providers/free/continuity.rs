//! Phase 2 continuity metrics for free-mode dispatches.
//!
//! A *turn* is one logical request: one `FreeProvider::create_message` call or
//! one `RetryingFreeStream`. The counters are process-local and cumulative:
//!
//! - `fallback_turns` / `fallback_successes`: turns whose first attempt failed
//!   before completion and that ran another attempt (retry, next upstream,
//!   hedge, probe, or continuation). `fallback_success_rate` is the fraction
//!   of those turns that eventually completed.
//! - `visible_interruptions` / `continuity_preserved`: turns where a
//!   mid-stream failure arrived after visible output had been emitted.
//!   `continuity_preservation_rate` is the fraction of those turns that
//!   completed successfully (by continuing, never by replaying) instead of
//!   surfacing the error.
//! - `continuity_latency_overhead_ms`: average extra wall time spent on
//!   successful multi-attempt turns (total turn time minus the final attempt
//!   time, including pre-stream failures).
//! - `duplicate_visible_turns` / `duplicate_tool_call_turns`: turns where a
//!   later attempt re-emitted text already shown before a continuation, or
//!   re-issued a tool call name already emitted in an earlier attempt. The
//!   matching rates are per observed turn.
//!
//! Missing data reads as `None`, never `0.0`, so an ops view can tell "no
//! interruptions yet" apart from "all interruptions failed".

use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

static CONTINUITY: OnceLock<Mutex<ContinuityCounters>> = OnceLock::new();

/// One terminal turn summary recorded by the provider.
pub(super) struct ContinuityTurn {
    pub attempts: u32,
    pub success: bool,
    pub visible_interruption: bool,
    pub duplicate_visible: bool,
    pub duplicate_tool_call: bool,
    pub overhead_ms: u64,
}

/// Raw cumulative continuity counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContinuityCounters {
    #[serde(default)]
    pub turns: u64,
    #[serde(default)]
    pub fallback_turns: u64,
    #[serde(default)]
    pub fallback_successes: u64,
    #[serde(default)]
    pub visible_interruptions: u64,
    #[serde(default)]
    pub continuity_preserved: u64,
    #[serde(default)]
    pub overhead_samples: u64,
    #[serde(default)]
    pub overhead_ms: u64,
    #[serde(default)]
    pub duplicate_visible_turns: u64,
    #[serde(default)]
    pub duplicate_tool_call_turns: u64,
}

impl ContinuityCounters {
    fn record(&mut self, turn: ContinuityTurn) {
        self.turns = self.turns.saturating_add(1);
        if turn.attempts > 1 {
            self.fallback_turns = self.fallback_turns.saturating_add(1);
            if turn.success {
                self.fallback_successes = self.fallback_successes.saturating_add(1);
                self.overhead_samples = self.overhead_samples.saturating_add(1);
                self.overhead_ms = self.overhead_ms.saturating_add(turn.overhead_ms);
            }
        }
        if turn.visible_interruption {
            self.visible_interruptions = self.visible_interruptions.saturating_add(1);
            if turn.success {
                self.continuity_preserved = self.continuity_preserved.saturating_add(1);
            }
        }
        if turn.duplicate_visible {
            self.duplicate_visible_turns = self.duplicate_visible_turns.saturating_add(1);
        }
        if turn.duplicate_tool_call {
            self.duplicate_tool_call_turns = self.duplicate_tool_call_turns.saturating_add(1);
        }
    }

    /// Derive the reported rates and latency average from the raw counters.
    pub fn snapshot(&self) -> ContinuitySnapshot {
        ContinuitySnapshot {
            counters: *self,
            continuity_preservation_rate: rate(
                self.continuity_preserved,
                self.visible_interruptions,
            ),
            continuity_latency_overhead_ms: (self.overhead_samples > 0)
                .then(|| round3(self.overhead_ms as f64 / self.overhead_samples as f64)),
            duplicate_visible_output_rate: rate(self.duplicate_visible_turns, self.turns),
            duplicate_tool_call_rate: rate(self.duplicate_tool_call_turns, self.turns),
            fallback_success_rate: rate(self.fallback_successes, self.fallback_turns),
        }
    }
}

/// Raw counters plus the Phase 2 continuity rates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ContinuitySnapshot {
    pub counters: ContinuityCounters,
    pub continuity_preservation_rate: Option<f64>,
    pub continuity_latency_overhead_ms: Option<f64>,
    pub duplicate_visible_output_rate: Option<f64>,
    pub duplicate_tool_call_rate: Option<f64>,
    pub fallback_success_rate: Option<f64>,
}

impl Default for ContinuitySnapshot {
    fn default() -> Self {
        ContinuityCounters::default().snapshot()
    }
}

fn rate(numerator: u64, denominator: u64) -> Option<f64> {
    (denominator > 0).then(|| round3(numerator as f64 / denominator as f64))
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

fn counters() -> std::sync::MutexGuard<'static, ContinuityCounters> {
    CONTINUITY
        .get_or_init(|| Mutex::new(ContinuityCounters::default()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Record one completed (or terminally failed) logical turn.
pub(super) fn record_turn(turn: ContinuityTurn) {
    counters().record(turn);
}

/// Process-lifetime free-mode continuity metrics.
pub fn continuity_snapshot() -> ContinuitySnapshot {
    counters().snapshot()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(attempts: u32, success: bool) -> ContinuityTurn {
        ContinuityTurn {
            attempts,
            success,
            visible_interruption: false,
            duplicate_visible: false,
            duplicate_tool_call: false,
            overhead_ms: 0,
        }
    }

    #[test]
    fn empty_counters_report_none_not_zero() {
        let snapshot = ContinuityCounters::default().snapshot();
        assert_eq!(snapshot.counters, ContinuityCounters::default());
        assert!(snapshot.continuity_preservation_rate.is_none());
        assert!(snapshot.continuity_latency_overhead_ms.is_none());
        assert!(snapshot.duplicate_visible_output_rate.is_none());
        assert!(snapshot.duplicate_tool_call_rate.is_none());
        assert!(snapshot.fallback_success_rate.is_none());
    }

    #[test]
    fn fallback_success_rate_counts_only_multi_attempt_turns() {
        let mut counters = ContinuityCounters::default();
        counters.record(turn(1, true));
        counters.record(turn(2, true));
        counters.record(turn(2, false));
        let snapshot = counters.snapshot();
        assert_eq!(snapshot.counters.turns, 3);
        assert_eq!(snapshot.counters.fallback_turns, 2);
        assert_eq!(snapshot.counters.fallback_successes, 1);
        assert_eq!(snapshot.fallback_success_rate, Some(0.5));
    }

    #[test]
    fn continuity_preservation_and_overhead_track_visible_interruptions() {
        let mut counters = ContinuityCounters::default();
        counters.record(ContinuityTurn {
            attempts: 2,
            success: true,
            visible_interruption: true,
            duplicate_visible: false,
            duplicate_tool_call: false,
            overhead_ms: 250,
        });
        counters.record(ContinuityTurn {
            attempts: 2,
            success: false,
            visible_interruption: true,
            duplicate_visible: false,
            duplicate_tool_call: false,
            overhead_ms: 0,
        });
        let snapshot = counters.snapshot();
        assert_eq!(snapshot.counters.visible_interruptions, 2);
        assert_eq!(snapshot.counters.continuity_preserved, 1);
        assert_eq!(snapshot.continuity_preservation_rate, Some(0.5));
        assert_eq!(snapshot.continuity_latency_overhead_ms, Some(250.0));
    }

    #[test]
    fn duplicate_rates_are_per_observed_turn() {
        let mut counters = ContinuityCounters::default();
        for i in 0..4 {
            counters.record(ContinuityTurn {
                attempts: 2,
                success: true,
                visible_interruption: false,
                duplicate_visible: i == 0,
                duplicate_tool_call: i <= 1,
                overhead_ms: 10,
            });
        }
        let snapshot = counters.snapshot();
        assert_eq!(snapshot.duplicate_visible_output_rate, Some(0.25));
        assert_eq!(snapshot.duplicate_tool_call_rate, Some(0.5));
    }
}
