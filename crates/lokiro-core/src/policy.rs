//! Bounded peer discovery and discussion guardrail evaluator.

use crate::model::{
    CompiledPlan, DiscoveryMode, DiscussionChannel, LokiroError, LokiroResult, SenderType,
    TaskNode, VisibilityEntry,
};

/// Finds the compiled [`VisibilityEntry`] for a given `task_id`, if present in the plan.
pub fn visibility_entry<'a>(plan: &'a CompiledPlan, task_id: &str) -> Option<&'a VisibilityEntry> {
    plan.visibility_matrix
        .iter()
        .find(|entry| entry.task_id == task_id)
}

/// Returns `true` if `viewer_task_id` is allowed to discover `peer_task_id` under `plan`.
pub fn can_discover(plan: &CompiledPlan, viewer_task_id: &str, peer_task_id: &str) -> bool {
    if viewer_task_id == peer_task_id {
        return false;
    }
    let Some(entry) = visibility_entry(plan, viewer_task_id) else {
        return false;
    };
    if entry.discovery_mode == DiscoveryMode::Isolated {
        return false;
    }
    entry
        .visible_peer_task_ids
        .iter()
        .any(|id| id == peer_task_id)
}

/// Returns the list of peer task IDs that `task_id` is permitted to discover under `plan`.
pub fn allowed_peers(plan: &CompiledPlan, task_id: &str) -> Vec<String> {
    let Some(entry) = visibility_entry(plan, task_id) else {
        return Vec::new();
    };
    if entry.discovery_mode == DiscoveryMode::Isolated {
        return Vec::new();
    }
    entry.visible_peer_task_ids.clone()
}

/// Returns the list of channel names visible to `task_id` under `plan`.
pub fn allowed_channels(plan: &CompiledPlan, task_id: &str) -> Vec<String> {
    visibility_entry(plan, task_id)
        .map(|entry| entry.visible_channels.clone())
        .unwrap_or_default()
}

/// Returns `true` if `task_id` is allowed to read or participate in `channel_name`.
pub fn can_access_channel(plan: &CompiledPlan, task_id: &str, channel_name: &str) -> bool {
    visibility_entry(plan, task_id).is_some_and(|entry| {
        entry
            .visible_channels
            .iter()
            .any(|name| name == channel_name)
    })
}

/// Computes remaining message budget given `max_budget` and `messages_sent`.
pub const fn remaining_budget(max_budget: u32, messages_sent: u32) -> u32 {
    max_budget.saturating_sub(messages_sent)
}

/// Evaluates whether a sender may post a message to `channel`, returning the remaining budget
/// after this post.
///
/// - [`SenderType::HumanDirector`] and [`SenderType::System`] bypass agent message budgets.
/// - [`SenderType::Agent`] must be a participant (when `participant_task_ids` is non-empty and
///   `task` is supplied) and must not have exceeded either the channel's `message_budget` or
///   the task's `discovery_policy.max_messages_per_run`.
pub fn can_post_message(
    channel: &DiscussionChannel,
    task: Option<&TaskNode>,
    sender_type: SenderType,
    channel_agent_messages: u32,
    task_run_messages: u32,
) -> LokiroResult<u32> {
    if matches!(sender_type, SenderType::HumanDirector | SenderType::System) {
        return Ok(remaining_budget(channel.message_budget, channel_agent_messages));
    }

    if let Some(t) = task {
        if !channel.participant_task_ids.is_empty()
            && !channel.participant_task_ids.iter().any(|id| id == &t.id)
        {
            return Err(LokiroError::PolicyViolation(format!(
                "task '{}' is not a participant of channel '{}'",
                t.id, channel.name
            )));
        }

        let task_cap = t.discovery_policy.max_messages_per_run;
        if task_run_messages >= task_cap {
            return Err(LokiroError::PolicyViolation(format!(
                "task '{}' exhausted its run message budget ({task_cap})",
                t.id
            )));
        }

        if channel_agent_messages >= channel.message_budget {
            return Err(LokiroError::PolicyViolation(format!(
                "channel '{}' exhausted its message budget ({})",
                channel.name, channel.message_budget
            )));
        }

        let rem_task = remaining_budget(task_cap, task_run_messages + 1);
        let rem_channel = remaining_budget(channel.message_budget, channel_agent_messages + 1);
        return Ok(rem_task.min(rem_channel));
    }

    if channel_agent_messages >= channel.message_budget {
        return Err(LokiroError::PolicyViolation(format!(
            "channel '{}' exhausted its message budget ({})",
            channel.name, channel.message_budget
        )));
    }

    Ok(remaining_budget(
        channel.message_budget,
        channel_agent_messages + 1,
    ))
}

/// Checks whether `sender_task` is permitted to send a direct peer message to `recipient_task_id`.
pub fn can_direct_message(
    sender_task: &TaskNode,
    recipient_task_id: &str,
    plan: Option<&CompiledPlan>,
) -> LokiroResult<()> {
    if !sender_task.discovery_policy.allow_direct_peer_messaging {
        return Err(LokiroError::PolicyViolation(format!(
            "direct peer messaging is disabled for task '{}'",
            sender_task.id
        )));
    }
    if let Some(compiled) = plan
        && !can_discover(compiled, &sender_task.id, recipient_task_id)
    {
        return Err(LokiroError::PolicyViolation(format!(
            "task '{}' cannot discover peer task '{}'",
            sender_task.id, recipient_task_id
        )));
    }
    Ok(())
}
