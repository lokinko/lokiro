import type {
  ApprovalRequest,
  AuditEvent,
  DialogueAdjustmentRecord,
  DialogueAuditEventType,
  DialogueTriageAction,
  DialogueTriageEventSummary,
  ExecutionMode,
  IncrementalDialogueNote,
  RunMode,
  TaskMetadata,
} from "../types";

export const TURBO_REVIEWER_PREFIX = "turbo_reviewer:";

export const DEFAULT_EXECUTION_MODE: ExecutionMode = "sequential_single_window";

export const DIALOGUE_AUDIT_EVENT_TYPES: ReadonlySet<DialogueAuditEventType> = new Set([
  "dialogue.triage_evaluated",
  "dialogue.clarification_replied",
  "dialogue.context_appended",
  "dialogue.task_adjusted",
  "dialogue.escalated",
]);

export function normalizeRunMode(raw?: unknown): RunMode {
  return raw === "turbo" ? "turbo" : "default";
}

export function normalizeExecutionMode(raw?: unknown): ExecutionMode {
  if (typeof raw === "string" && raw.trim().toLowerCase() === "parallel") {
    return "parallel";
  }
  return DEFAULT_EXECUTION_MODE;
}

export function isSequentialSingleWindow(mode?: unknown): boolean {
  return normalizeExecutionMode(mode) === "sequential_single_window";
}

export function isTurboReviewer(decidedBy?: string | null): boolean {
  return typeof decidedBy === "string" && decidedBy.startsWith(TURBO_REVIEWER_PREFIX);
}

export function parseTurboReviewerLabel(decidedBy?: string | null): string | null {
  if (!isTurboReviewer(decidedBy)) return null;
  const label = decidedBy!.slice(TURBO_REVIEWER_PREFIX.length).trim();
  return label || "ai";
}

export function isDialogueAuditEvent(eventType?: string | null): eventType is DialogueAuditEventType {
  return typeof eventType === "string" && DIALOGUE_AUDIT_EVENT_TYPES.has(eventType as DialogueAuditEventType);
}

function readTrimmedStr(val: unknown): string | undefined {
  return typeof val === "string" && val.trim().length > 0 ? val.trim() : undefined;
}

export function readDialogueStringList(val: unknown): string[] {
  if (Array.isArray(val)) {
    const out: string[] = [];
    for (const item of val) {
      if (typeof item === "string" && item.trim().length > 0) {
        out.push(item.trim());
      } else if (item && typeof item === "object") {
        const obj = item as Record<string, unknown>;
        const text = readTrimmedStr(obj.question) ?? readTrimmedStr(obj.text) ?? readTrimmedStr(obj.content);
        if (text) out.push(text);
      }
    }
    return out;
  }
  const single = readTrimmedStr(val);
  return single ? [single] : [];
}

export function parseTaskIncrementalDialogueNotes(metadata?: TaskMetadata | null): IncrementalDialogueNote[] {
  if (!metadata || !Array.isArray(metadata.incremental_dialogue_notes)) return [];
  const out: IncrementalDialogueNote[] = [];
  for (const raw of metadata.incremental_dialogue_notes as unknown[]) {
    if (typeof raw === "string") {
      const content = raw.trim();
      if (content) out.push({ content });
      continue;
    }
    if (!raw || typeof raw !== "object") continue;
    const obj = raw as Record<string, unknown>;
    const content =
      readTrimmedStr(obj.content) ??
      readTrimmedStr(obj.note) ??
      readTrimmedStr(obj.incremental_context) ??
      readTrimmedStr(obj.text) ??
      readTrimmedStr(obj.summary);
    if (!content) continue;
    const questions = readDialogueStringList(obj.questions ?? obj.clarification_questions);
    out.push({
      id: readTrimmedStr(obj.id),
      source_task_id: readTrimmedStr(obj.source_task_id) ?? null,
      source_task_title: readTrimmedStr(obj.source_task_title) ?? null,
      target_task_id: readTrimmedStr(obj.target_task_id) ?? null,
      conversation_id: readTrimmedStr(obj.conversation_id) ?? readTrimmedStr(obj.single_window_conversation_id) ?? null,
      content,
      reason: readTrimmedStr(obj.reason) ?? readTrimmedStr(obj.rationale) ?? null,
      summary: readTrimmedStr(obj.summary) ?? null,
      ...(questions.length > 0 ? { questions } : {}),
      created_at: readTrimmedStr(obj.created_at),
      actor: readTrimmedStr(obj.actor) ?? null,
    });
  }
  return out;
}

export function parseTaskDialogueAdjustments(metadata?: TaskMetadata | null): DialogueAdjustmentRecord[] {
  if (!metadata || !Array.isArray(metadata.dialogue_adjustments)) return [];
  const out: DialogueAdjustmentRecord[] = [];
  for (const raw of metadata.dialogue_adjustments as unknown[]) {
    if (!raw || typeof raw !== "object") continue;
    const obj = raw as Record<string, unknown>;
    const prevDesc =
      readTrimmedStr(obj.previous_description) ??
      readTrimmedStr(obj.previous_content) ??
      readTrimmedStr(obj.original_description) ??
      readTrimmedStr(obj.before_description) ??
      null;
    const nextDesc =
      readTrimmedStr(obj.adjusted_description) ??
      readTrimmedStr(obj.adjusted_content) ??
      readTrimmedStr(obj.new_description) ??
      readTrimmedStr(obj.after_description) ??
      readTrimmedStr(obj.description) ??
      null;
    const prevTitle = readTrimmedStr(obj.previous_title) ?? readTrimmedStr(obj.original_title) ?? null;
    const nextTitle = readTrimmedStr(obj.adjusted_title) ?? readTrimmedStr(obj.new_title) ?? readTrimmedStr(obj.title) ?? null;
    const reason = readTrimmedStr(obj.reason) ?? readTrimmedStr(obj.rationale) ?? null;
    const summary = readTrimmedStr(obj.summary) ?? null;
    const adjustedFields = readDialogueStringList(obj.adjusted_fields);
    if (!prevDesc && !nextDesc && !prevTitle && !nextTitle && !reason && !summary) continue;
    out.push({
      id: readTrimmedStr(obj.id),
      source_task_id: readTrimmedStr(obj.source_task_id) ?? null,
      source_task_title: readTrimmedStr(obj.source_task_title) ?? null,
      target_task_id: readTrimmedStr(obj.target_task_id) ?? null,
      conversation_id: readTrimmedStr(obj.conversation_id) ?? readTrimmedStr(obj.single_window_conversation_id) ?? null,
      previous_title: prevTitle,
      adjusted_title: nextTitle,
      previous_description: prevDesc,
      adjusted_description: nextDesc,
      original_description: readTrimmedStr(obj.original_description) ?? prevDesc,
      new_description: readTrimmedStr(obj.new_description) ?? nextDesc,
      reason,
      rationale: readTrimmedStr(obj.rationale) ?? reason,
      summary,
      ...(adjustedFields.length > 0 ? { adjusted_fields: adjustedFields } : {}),
      created_at: readTrimmedStr(obj.created_at) ?? readTrimmedStr(obj.adjusted_at),
      actor: readTrimmedStr(obj.actor) ?? null,
    });
  }
  return out;
}

export function mergeIncrementalDialogueNotes(
  base: readonly IncrementalDialogueNote[] | undefined,
  incoming: readonly IncrementalDialogueNote[] | undefined
): IncrementalDialogueNote[] {
  const out: IncrementalDialogueNote[] = [];
  const seen = new Set<string>();
  const push = (note: IncrementalDialogueNote) => {
    const content = note.content?.trim();
    if (!content) return;
    const key = note.id ? `id:${note.id}` : `txt:${note.source_task_id ?? ""}|${content}|${note.created_at ?? ""}`;
    if (seen.has(key)) return;
    seen.add(key);
    out.push({ ...note, content });
  };
  for (const n of base ?? []) push(n);
  for (const n of incoming ?? []) push(n);
  return out;
}

export function mergeDialogueAdjustments(
  base: readonly DialogueAdjustmentRecord[] | undefined,
  incoming: readonly DialogueAdjustmentRecord[] | undefined
): DialogueAdjustmentRecord[] {
  const out: DialogueAdjustmentRecord[] = [];
  const seen = new Set<string>();
  const push = (rec: DialogueAdjustmentRecord) => {
    const key = rec.id
      ? `id:${rec.id}`
      : `adj:${rec.source_task_id ?? ""}|${rec.adjusted_description ?? rec.new_description ?? ""}|${rec.reason ?? ""}|${rec.created_at ?? ""}`;
    if (seen.has(key)) return;
    seen.add(key);
    out.push(rec);
  };
  for (const r of base ?? []) push(r);
  for (const r of incoming ?? []) push(r);
  return out;
}

export interface DialogueEscalationInfo {
  isDialogueEscalation: boolean;
  questions: string[];
  contextSummary: string | null;
  conversationId: string | null;
  reason: string | null;
  clarificationRound: number | null;
  suggestedReply: string | null;
  triageAction: DialogueTriageAction | null;
}

export function extractDialogueEscalationInfo(
  app: Pick<ApprovalRequest, "kind" | "payload" | "description" | "title">
): DialogueEscalationInfo {
  const payload = (app.payload ?? {}) as Record<string, unknown>;
  const source = readTrimmedStr(payload.source)?.toLowerCase() ?? "";
  const eventType = readTrimmedStr(payload.event_type)?.toLowerCase() ?? "";
  const category = readTrimmedStr(payload.category)?.toLowerCase() ?? readTrimmedStr(payload.escalation_kind)?.toLowerCase() ?? "";

  const questions = readDialogueStringList(
    payload.questions ??
      payload.clarification_questions ??
      payload.model_questions ??
      payload.follow_up_questions ??
      payload.question
  );

  const isExplicitDialogue =
    payload.dialogue_escalation === true ||
    payload.dialogue_escalated === true ||
    eventType === "dialogue.escalated" ||
    source === "dialogue_triage" ||
    source === "dialogue.escalated" ||
    source === "dialogue_escalation" ||
    source === "single_window_dialogue" ||
    category === "dialogue_clarification" ||
    category === "dialogue_escalation" ||
    (app.kind === "custom" && questions.length > 0);

  const contextSummary =
    readTrimmedStr(payload.context_summary) ??
    readTrimmedStr(payload.dialogue_summary) ??
    readTrimmedStr(payload.conversation_summary) ??
    readTrimmedStr(payload.summary) ??
    (isExplicitDialogue ? readTrimmedStr(payload.handoff_summary) ?? readTrimmedStr(app.description) : undefined) ??
    null;

  const conversationId =
    readTrimmedStr(payload.single_window_conversation_id) ??
    readTrimmedStr(payload.conversation_id) ??
    null;

  const reason =
    readTrimmedStr(payload.reason) ??
    readTrimmedStr(payload.escalation_reason) ??
    readTrimmedStr(payload.rationale) ??
    null;

  const clarificationRound =
    typeof payload.clarification_round === "number"
      ? payload.clarification_round
      : typeof payload.clarification_rounds === "number"
      ? payload.clarification_rounds
      : typeof payload.round === "number"
      ? payload.round
      : null;

  const suggestedReply =
    readTrimmedStr(payload.suggested_reply) ??
    readTrimmedStr(payload.draft_reply) ??
    null;

  const triageAction =
    (readTrimmedStr(payload.triage_action) ?? readTrimmedStr(payload.action) ?? null) as DialogueTriageAction | null;

  return {
    isDialogueEscalation: isExplicitDialogue,
    questions,
    contextSummary,
    conversationId,
    reason,
    clarificationRound,
    suggestedReply,
    triageAction,
  };
}

export function parseDialogueEventSummary(ev: AuditEvent): DialogueTriageEventSummary | null {
  if (!isDialogueAuditEvent(ev.event_type)) return null;
  const payload = (ev.payload ?? {}) as Record<string, unknown>;
  const sourceTaskId = readTrimmedStr(payload.source_task_id) ?? ev.task_id ?? readTrimmedStr(payload.task_id) ?? null;
  const targetTaskId =
    readTrimmedStr(payload.target_task_id) ??
    readTrimmedStr(payload.target_next_task_id) ??
    readTrimmedStr(payload.next_task_id) ??
    ev.task_id ??
    readTrimmedStr(payload.task_id) ??
    null;
  const conversationId =
    readTrimmedStr(payload.single_window_conversation_id) ??
    readTrimmedStr(payload.conversation_id) ??
    null;
  const questions = readDialogueStringList(
    payload.questions ??
      payload.clarification_questions ??
      payload.model_questions ??
      payload.follow_up_questions ??
      payload.question
  );
  const action = (readTrimmedStr(payload.action) ?? readTrimmedStr(payload.decision) ?? null) as DialogueTriageAction | null;
  const reason = readTrimmedStr(payload.reason) ?? readTrimmedStr(payload.rationale) ?? null;
  const summary = readTrimmedStr(payload.summary) ?? readTrimmedStr(payload.context_summary) ?? readTrimmedStr(payload.message) ?? null;
  const reply = readTrimmedStr(payload.reply) ?? readTrimmedStr(payload.answer) ?? readTrimmedStr(payload.clarification_reply) ?? null;
  const arrayNotesText = Array.isArray(payload.notes)
    ? payload.notes
        .map((item) => {
          if (typeof item === "string") return item.trim();
          if (item && typeof item === "object") {
            const obj = item as Record<string, unknown>;
            return (
              readTrimmedStr(obj.note) ??
              readTrimmedStr(obj.content) ??
              readTrimmedStr(obj.text) ??
              readTrimmedStr(obj.summary) ??
              ""
            );
          }
          return "";
        })
        .filter((s) => s.length > 0)
        .join("; ")
    : "";
  const note =
    readTrimmedStr(payload.note) ??
    readTrimmedStr(payload.content) ??
    readTrimmedStr(payload.incremental_context) ??
    readTrimmedStr(payload.context) ??
    (arrayNotesText.length > 0 ? arrayNotesText : null);
  const previousDescription =
    readTrimmedStr(payload.original_description) ??
    readTrimmedStr(payload.previous_description) ??
    readTrimmedStr(payload.before_description) ??
    null;
  const adjustedDescription =
    readTrimmedStr(payload.adjusted_description) ??
    readTrimmedStr(payload.new_description) ??
    readTrimmedStr(payload.after_description) ??
    readTrimmedStr(payload.description) ??
    null;
  const approvalId = readTrimmedStr(payload.approval_id) ?? null;
  const clarificationRound =
    typeof payload.clarification_round === "number"
      ? payload.clarification_round
      : typeof payload.clarification_rounds === "number"
      ? payload.clarification_rounds
      : typeof payload.round === "number"
      ? payload.round
      : null;

  return {
    event_type: ev.event_type,
    seq: ev.seq,
    run_id: ev.run_id ?? null,
    task_id: ev.task_id ?? readTrimmedStr(payload.task_id) ?? null,
    source_task_id: sourceTaskId,
    target_task_id: targetTaskId,
    conversation_id: conversationId,
    action,
    summary,
    reason,
    reply,
    note,
    ...(questions.length > 0 ? { questions } : {}),
    previous_description: previousDescription,
    adjusted_description: adjustedDescription,
    approval_id: approvalId,
    clarification_round: clarificationRound,
    actor: ev.actor,
    created_at: ev.created_at,
  };
}

export function parseDialogueEventNotes(
  ev: AuditEvent,
  dlg: DialogueTriageEventSummary,
  fallbackTargetTaskId?: string | null,
  fallbackConversationId?: string | null
): IncrementalDialogueNote[] {
  const payload = (ev.payload ?? {}) as Record<string, unknown>;
  const targetTaskId = fallbackTargetTaskId ?? dlg.target_task_id ?? null;
  const convId = dlg.conversation_id ?? fallbackConversationId ?? null;
  const sourceTitle = readTrimmedStr(payload.source_task_title) ?? null;

  if (Array.isArray(payload.notes) && payload.notes.length > 0) {
    const parsed: IncrementalDialogueNote[] = [];
    for (const raw of payload.notes as unknown[]) {
      if (typeof raw === "string") {
        const content = raw.trim();
        if (content) {
          parsed.push({
            id: `${ev.id}:${parsed.length}`,
            source_task_id: dlg.source_task_id,
            source_task_title: sourceTitle,
            target_task_id: targetTaskId,
            conversation_id: convId,
            content,
            reason: dlg.reason,
            summary: dlg.summary,
            questions: dlg.questions,
            created_at: ev.created_at,
            actor: ev.actor,
          });
        }
        continue;
      }
      if (!raw || typeof raw !== "object") continue;
      const obj = raw as Record<string, unknown>;
      const content =
        readTrimmedStr(obj.content) ??
        readTrimmedStr(obj.note) ??
        readTrimmedStr(obj.incremental_context) ??
        readTrimmedStr(obj.text) ??
        readTrimmedStr(obj.summary);
      if (!content) continue;
      parsed.push({
        id: readTrimmedStr(obj.id) ?? `${ev.id}:${parsed.length}`,
        source_task_id: readTrimmedStr(obj.source_task_id) ?? dlg.source_task_id,
        source_task_title: readTrimmedStr(obj.source_task_title) ?? sourceTitle,
        target_task_id: readTrimmedStr(obj.target_task_id) ?? targetTaskId,
        conversation_id: readTrimmedStr(obj.conversation_id) ?? convId,
        content,
        reason: readTrimmedStr(obj.reason) ?? readTrimmedStr(obj.rationale) ?? dlg.reason,
        summary: readTrimmedStr(obj.summary) ?? dlg.summary,
        questions: dlg.questions,
        created_at: readTrimmedStr(obj.created_at) ?? ev.created_at,
        actor: readTrimmedStr(obj.actor) ?? ev.actor,
      });
    }
    if (parsed.length > 0) return parsed;
  }

  const content = dlg.note ?? dlg.summary ?? dlg.reason ?? "";
  if (!content) return [];
  return [
    {
      id: ev.id,
      source_task_id: dlg.source_task_id,
      source_task_title: sourceTitle,
      target_task_id: targetTaskId,
      conversation_id: convId,
      content,
      reason: dlg.reason,
      summary: dlg.summary,
      questions: dlg.questions,
      created_at: ev.created_at,
      actor: ev.actor,
    },
  ];
}
