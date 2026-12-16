//! Short `<system-reminder>` messages for mode changes.
//!
//! Mode presets, persona decision knobs, and Plan Mode guidance used to be
//! appended to the system prompt on every turn, which changed the cached
//! prefix and repeated long blocks. Instead, one compact reminder is inserted
//! into the conversation when the active mode posture changes.

use clawde_core::types::{Message, MessageContent, Role};

/// Prefix shared by every injected mode reminder.
pub(crate) const MODE_REMINDER_PREFIX: &str = "<system-reminder>Mode: ";

/// Injected when Plan Mode ends so the model knows writes are allowed again.
pub(crate) const PLAN_OFF_REMINDER: &str =
    "<system-reminder>Mode: plan mode ended; read, write, and command tools are available again.</system-reminder>";

/// Whether `text` is a mode reminder injected by this module.
pub(crate) fn is_mode_reminder_text(text: &str) -> bool {
    text.trim_start().starts_with(MODE_REMINDER_PREFIX)
}

/// Build the reminder for the active mode posture, or `None` when no mode
/// preset, persona knob, or Plan Mode posture is active.
pub(crate) fn desired_mode_reminder(
    mode: Option<&str>,
    knob_summary: Option<&str>,
    plan_mode: bool,
    plan_interview: bool,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if plan_mode {
        let mut text = "Plan mode is active: read-only; do not write or run changing commands until the user confirms.".to_string();
        if plan_interview {
            text.push_str(
                " Present a short plan with open questions, ask ambiguities via \
                 AskUserQuestion, then wait for confirmation.",
            );
        }
        parts.push(text);
    }
    match (mode, knob_summary) {
        (Some(mode), Some(summary)) => parts.push(format!("Mode `{mode}`: {summary}.")),
        (None, Some(summary)) => parts.push(format!("Decision posture: {summary}.")),
        _ => {}
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!(
            "{MODE_REMINDER_PREFIX}{}</system-reminder>",
            parts.join(" ")
        ))
    }
}

/// The latest mode reminder in the transcript, if any.
pub(crate) fn latest_mode_reminder(messages: &[Message]) -> Option<String> {
    messages.iter().rev().find_map(|message| {
        if message.role != Role::User {
            return None;
        }
        let MessageContent::Text(text) = &message.content else {
            return None;
        };
        is_mode_reminder_text(text).then(|| text.trim().to_string())
    })
}

/// Insert the reminder when the posture changed. Returns `true` when a message
/// was added. When the mode posture clears after Plan Mode was active, a short
/// plan-off reminder is inserted once.
pub(crate) fn inject_mode_reminder(messages: &mut Vec<Message>, desired: Option<String>) -> bool {
    let latest = latest_mode_reminder(messages);
    match desired {
        Some(desired) => {
            if latest.as_deref() == Some(desired.as_str()) {
                return false;
            }
            messages.push(Message::user(desired));
            true
        }
        None => {
            let was_plan = latest
                .as_deref()
                .is_some_and(|text| text.contains("Plan mode is active"));
            if !was_plan {
                return false;
            }
            messages.push(Message::user(PLAN_OFF_REMINDER));
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reminder_is_compact_and_single_message() {
        let reminder = desired_mode_reminder(
            Some("careful"),
            Some("check in before writes and at milestones"),
            false,
            false,
        )
        .expect("careful reminder");
        assert!(reminder.starts_with(MODE_REMINDER_PREFIX));
        assert!(reminder.contains("careful"));
        assert!(reminder.contains("check in"));
        assert!(!reminder.contains('\n'));
        assert!(reminder.ends_with("</system-reminder>"));
    }

    #[test]
    fn inactive_posture_produces_no_reminder() {
        assert_eq!(desired_mode_reminder(None, None, false, false), None);
        assert_eq!(
            desired_mode_reminder(Some("fast"), None, false, false),
            None
        );
    }

    #[test]
    fn injection_is_deduplicated_across_turns() {
        let mut messages = vec![Message::user("refactor the parser")];
        let desired = desired_mode_reminder(None, None, true, true);
        assert!(inject_mode_reminder(&mut messages, desired.clone()));
        assert!(!inject_mode_reminder(&mut messages, desired));
        assert_eq!(messages.len(), 2);
        assert!(latest_mode_reminder(&messages)
            .unwrap()
            .contains("AskUserQuestion"));
    }

    #[test]
    fn plan_mode_exit_injects_one_short_reminder() {
        let mut messages = vec![Message::user("refactor the parser")];
        assert!(inject_mode_reminder(
            &mut messages,
            desired_mode_reminder(None, None, true, false)
        ));
        assert!(inject_mode_reminder(&mut messages, None));
        assert!(!inject_mode_reminder(&mut messages, None));
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[2].get_all_text(), PLAN_OFF_REMINDER);
    }
}
