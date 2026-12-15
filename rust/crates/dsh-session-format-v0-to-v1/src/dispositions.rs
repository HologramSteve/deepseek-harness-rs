//! The released V0 payload member inventory. Port of `RELEASED_V0_EVENT_DISPOSITIONS` in
//! `packages/session/session-format-v0-to-v1/src/dispositions.ts`.

/// Exact top-level payload members of one released V0 event type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Disposition {
    /// Members that must be present.
    pub required: &'static [&'static str],
    /// Additional admitted members.
    pub optional: &'static [&'static str],
    /// Members kept as lossless JSON without nested inspection.
    pub opaque: &'static [&'static str],
}

/// The released V0 disposition of an event type.
/// @param event_type - the event type.
/// @returns the disposition, or `None` outside the frozen inventory.
pub fn released_v0_disposition(event_type: &str) -> Option<Disposition> {
    Some(match event_type {
        "agent-preset/selected" => Disposition { required: &["agentPreset"], optional: &[], opaque: &[] },
        "agent/inbox/spliced" => {
            Disposition { required: &["target", "start", "inserted"], optional: &["removedCount", "outcome"], opaque: &[] }
        }
        "approval/asked" => Disposition { required: &["id", "toolName"], optional: &["callId", "reason"], opaque: &[] },
        "approval/decided" => Disposition { required: &["id", "outcome"], optional: &[], opaque: &[] },
        "approval/policy" => Disposition { required: &["policy"], optional: &["source"], opaque: &[] },
        "assistant/chunk" => Disposition { required: &["turn", "step", "chunk"], optional: &[], opaque: &[] },
        "assistant/message" => Disposition { required: &["turn", "step", "message"], optional: &["usage", "interrupted"], opaque: &[] },
        "command/done" => Disposition { required: &["commandId", "kind"], optional: &["text", "sourceEventSeq"], opaque: &[] },
        "command/run" => Disposition { required: &["commandId", "name", "source"], optional: &["args"], opaque: &[] },
        "compaction/end" => Disposition { required: &["compactionId", "turn"], optional: &["sourceCommandId", "error"], opaque: &[] },
        "compaction/prune" => {
            Disposition { required: &["shadowedRange", "shadowedSeqs", "shadowedTokenCount"], optional: &[], opaque: &[] }
        }
        "compaction/start" => Disposition { required: &["compactionId", "turn"], optional: &["sourceCommandId"], opaque: &[] },
        "compaction/summary" => Disposition {
            required: &["compactionId", "summary", "shadowedRange", "shadowedSeqs", "shadowedTokenCount", "provider", "model"],
            optional: &["sourceCommandId", "maxTokens", "usage", "rawOutput", "llmStreamCall"],
            opaque: &[],
        },
        "feedback/record" => Disposition { required: &["text"], optional: &[], opaque: &[] },
        "goal/change" => Disposition {
            required: &["kind", "version", "operation"],
            optional: &["goal", "roundsStarted", "createdAt", "updatedAt", "cleared", "clearedAt"],
            opaque: &[],
        },
        "hook/invoked" => Disposition { required: &["turn", "point", "dialect", "handlerId"], optional: &["matcher"], opaque: &[] },
        "hook/result" => Disposition {
            required: &["turn", "point", "handlerId", "decision", "durationMs"],
            optional: &["exitCode", "stderrSummary"],
            opaque: &[],
        },
        "llm/retry" => Disposition {
            required: &["retryId", "turn", "step", "provider", "mode", "policyKey", "retry", "delayMs", "failure"],
            optional: &["maxRetries"],
            opaque: &[],
        },
        "llm/retry-started" => Disposition { required: &["retryId", "turn", "step", "retry"], optional: &[], opaque: &[] },
        "model/selection" => Disposition { required: &["provider", "model"], optional: &["reasoningEffort"], opaque: &[] },
        "permission/preset" => Disposition { required: &["preset"], optional: &[], opaque: &[] },
        "plan/mode" => Disposition { required: &["active"], optional: &[], opaque: &[] },
        "request/context" => Disposition { required: &["provider", "model"], optional: &["contextWindow"], opaque: &[] },
        "request/header" => Disposition { required: &["header", "reason"], optional: &["startsSeries"], opaque: &[] },
        "sandbox/mode" => Disposition { required: &["mode"], optional: &["source"], opaque: &[] },
        "schedule/change" => Disposition { required: &["version", "operation"], optional: &["schedule", "id", "acceptedAt"], opaque: &[] },
        "session-log-deepseek/delivery-accepted" => Disposition { required: &["sessionId", "throughSeq"], optional: &[], opaque: &[] },
        "session/end-seed" => Disposition { required: &[], optional: &[], opaque: &[] },
        "session/title" => Disposition { required: &["title", "messageSeqs", "source"], optional: &[], opaque: &[] },
        "session/title-llm-request" => Disposition {
            required: &["titleProvider", "messageSeqs", "route", "system", "messages", "maxTokens"],
            optional: &[],
            opaque: &[],
        },
        "step/end" => Disposition { required: &["turn", "step"], optional: &[], opaque: &[] },
        "step/start" => Disposition { required: &["turn", "step"], optional: &[], opaque: &[] },
        "subagent/descriptor" => Disposition {
            required: &["version", "provider"],
            optional: &["mode", "label", "agentProvider", "agentModel", "agentReasoningEffort", "persona", "toolFilter"],
            opaque: &[],
        },
        "subagent/model-selection-policy" => Disposition { required: &["allowedModels"], optional: &[], opaque: &[] },
        "team/member" => Disposition { required: &["version", "teamId", "member"], optional: &[], opaque: &[] },
        "team/message/delivered" => Disposition { required: &["version", "teamId", "messageId", "targetId"], optional: &[], opaque: &[] },
        "team/message/queued" => Disposition { required: &["version", "teamId", "message"], optional: &[], opaque: &[] },
        "team/task" => Disposition { required: &["version", "teamId", "task"], optional: &[], opaque: &[] },
        "todo/write" => Disposition { required: &["todos"], optional: &[], opaque: &[] },
        "tool-workflow/agent-end" => Disposition { required: &["runId", "seq", "outcome"], optional: &[], opaque: &[] },
        "tool-workflow/agent-start" => Disposition { required: &["runId", "seq", "label", "childId"], optional: &["phase"], opaque: &[] },
        "tool-workflow/run-end" => Disposition { required: &["runId", "stopReason"], optional: &[], opaque: &[] },
        "tool-workflow/run-start" => Disposition { required: &["runId", "name"], optional: &[], opaque: &[] },
        "tool/call" => Disposition { required: &["turn", "step", "callId", "name", "arguments"], optional: &[], opaque: &[] },
        "tool/code-dispatch" => Disposition {
            required: &["rootCallId", "parentCallId", "subCallId", "name", "arguments", "isError", "content"],
            optional: &[],
            opaque: &["arguments"],
        },
        "tool/code-dispatch-start" => Disposition {
            required: &["rootCallId", "parentCallId", "subCallId", "name", "arguments"],
            optional: &[],
            opaque: &["arguments"],
        },
        "tool/result" => Disposition { required: &["turn", "step", "message"], optional: &["error", "meta"], opaque: &["meta"] },
        "turn/end" => Disposition { required: &["turn", "reason"], optional: &[], opaque: &[] },
        "turn/start" => Disposition { required: &["turn"], optional: &[], opaque: &[] },
        "user/message" => Disposition { required: &["role", "id", "content", "source"], optional: &[], opaque: &[] },
        "web/deepseek-search-llm-request" => Disposition { required: &["endpoint", "apiVersion", "body"], optional: &[], opaque: &[] },
        _ => return None,
    })
}
