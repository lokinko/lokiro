import type {
  AgentProvider,
  AuditEvent,
  ConversationRunState,
  ProviderModelOption,
  ProviderModelPreset,
  TaskLiveActivity,
} from "../types";

export interface NormalizedModelOption {
  id: string;
  label: string;
  description?: string;
  tier?: string;
  mapsTo?: string;
  kind?: string;
}

export interface AntigravityTierMappingItem {
  tier: "pro" | "flash" | "flash_lite";
  label: string;
  mapsTo: string;
  effortHintZh: string;
  effortHintEn: string;
}

export const ANTIGRAVITY_TIER_GUIDE: AntigravityTierMappingItem[] = [
  {
    tier: "pro",
    label: "pro",
    mapsTo: "gemini-4-hydrogen-tiered-xhigh",
    effortHintZh: "服务端 Pro 档（非 Neon；推荐使用具体 ID gemini-pro-orchestrator-neon）",
    effortHintEn: "Server Pro tier (Hydrogen XHigh; use concrete gemini-pro-orchestrator-neon for Neon)",
  },
  {
    tier: "flash",
    label: "flash",
    mapsTo: "gemini-4-hydrogen-tiered-high",
    effortHintZh: "Low / Medium 轻量档",
    effortHintEn: "Low / Medium fast tier",
  },
  {
    tier: "flash_lite",
    label: "flash_lite",
    mapsTo: "gemini-3.5-flash-lite (Gemini 3.5 Flash Lite)",
    effortHintZh: "Minimal 极速档",
    effortHintEn: "Minimal lightweight tier",
  },
];

export const DEFAULT_PROVIDER_PRESETS: ProviderModelPreset[] = [
  {
    provider: "antigravity",
    label: "Antigravity (Subscription / CLI)",
    default_transport: "antigravity_conversation",
    supported_transports: [
      "antigravity_conversation",
      "mcp_streamable_http",
      "mcp_stdio",
      "antigravity_cli",
    ],
    models: [
      "gemini-pro-orchestrator-neon",
      "gemini-4-neon-high",
      "gemini-4-neon-xhigh",
      "gemini-4-neon-medium",
      "gemini-pro-orchestrator",
      "gemini-pro-orchestrator-argon",
      "gemini-4-hydrogen-high",
      "gemini-4-hydrogen-xhigh",
      "gemini-4-carbon-high",
      "gemini-3.8-flash-high",
      "claude-opus-5-5-high",
      "claude-sonnet-5-5-high",
      "pro",
      "flash",
      "flash_lite",
    ],
    model_options: [
      {
        id: "gemini-pro-orchestrator-neon",
        label: "Orchestrator (Neon) — Gemini 4 Neon High",
        tier: "pro",
        kind: "model",
        maps_to: "gemini-pro-orchestrator-neon (fallback → gemini-4-neon-high → pro)",
        description: "Default Antigravity Orchestrator Gemini 4 Neon High model (direct ID; avoids server tier downgrade)",
      },
      {
        id: "gemini-4-neon-high",
        label: "Gemini 4 Neon (High)",
        tier: "pro",
        kind: "model",
        maps_to: "gemini-4-neon-high (fallback → pro)",
        description: "Concrete Gemini 4 Neon High model (direct ID; falls back to pro tier only if rejected)",
      },
      {
        id: "gemini-4-neon-xhigh",
        label: "Gemini 4 Neon (XHigh)",
        tier: "pro",
        kind: "model",
        maps_to: "gemini-4-neon-xhigh (fallback → gemini-4-neon-high → pro)",
        description: "Concrete Gemini 4 Neon XHigh deep-reasoning model",
      },
      {
        id: "gemini-4-neon-medium",
        label: "Gemini 4 Neon (Medium)",
        tier: "pro",
        kind: "model",
        maps_to: "gemini-4-neon-medium (fallback → gemini-4-neon-high → pro)",
        description: "Concrete Gemini 4 Neon Medium model",
      },
      {
        id: "gemini-pro-orchestrator",
        label: "Orchestrator (Carbon)",
        tier: "pro",
        kind: "model",
        maps_to: "gemini-pro-orchestrator (fallback → gemini-4-neon-high → pro)",
        description: "Antigravity Orchestrator Carbon model",
      },
      {
        id: "gemini-pro-orchestrator-argon",
        label: "Orchestrator (Argon)",
        tier: "pro",
        kind: "model",
        maps_to: "gemini-pro-orchestrator-argon (fallback → gemini-4-neon-high → pro)",
        description: "Antigravity Orchestrator Argon model",
      },
      {
        id: "gemini-4-hydrogen-high",
        label: "Gemini 4 Hydrogen (High)",
        tier: "pro",
        kind: "model",
        maps_to: "gemini-4-hydrogen-high (fallback → gemini-4-neon-high → pro)",
        description: "Concrete Gemini 4 Hydrogen High model",
      },
      {
        id: "gemini-4-hydrogen-xhigh",
        label: "Gemini 4 Hydrogen (XHigh)",
        tier: "pro",
        kind: "model",
        maps_to: "gemini-4-hydrogen-xhigh (fallback → gemini-4-neon-high → pro)",
        description: "Concrete Gemini 4 Hydrogen XHigh model",
      },
      {
        id: "gemini-4-carbon-high",
        label: "Gemini 4 Carbon (High)",
        tier: "pro",
        kind: "model",
        maps_to: "gemini-4-carbon-high (fallback → gemini-4-neon-high → pro)",
        description: "Concrete Gemini 4 Carbon High model",
      },
      {
        id: "gemini-3.8-flash-high",
        label: "Gemini 3.8 Flash (High)",
        tier: "flash",
        kind: "model",
        maps_to: "gemini-3.8-flash-high (fallback → flash)",
        description: "Fast concrete Gemini 3.8 Flash High model",
      },
      {
        id: "claude-opus-5-5-high",
        label: "Claude Opus 5.5 (High)",
        tier: "pro",
        kind: "model",
        maps_to: "claude-opus-5-5-high (fallback → gemini-4-neon-high → pro)",
        description: "Concrete Claude Opus 5.5 High model on Antigravity",
      },
      {
        id: "claude-sonnet-5-5-high",
        label: "Claude Sonnet 5.5 (High)",
        tier: "pro",
        kind: "model",
        maps_to: "claude-sonnet-5-5-high (fallback → gemini-4-neon-high → pro)",
        description: "Concrete Claude Sonnet 5.5 High model on Antigravity",
      },
      {
        id: "pro",
        label: "Antigravity Pro Tier (Hydrogen XHigh)",
        tier: "pro",
        kind: "tier",
        maps_to: "gemini-4-hydrogen-tiered-xhigh (server pro tier)",
        description: "Server-managed Pro tier alias; Antigravity routes 'pro' to gemini-4-hydrogen-tiered-xhigh (not Neon)",
      },
      {
        id: "flash",
        label: "Antigravity Flash Tier (Hydrogen High)",
        tier: "flash",
        kind: "tier",
        maps_to: "gemini-4-hydrogen-tiered-high (server flash tier)",
        description: "Server-managed Flash tier alias; Antigravity routes 'flash' to gemini-4-hydrogen-tiered-high",
      },
      {
        id: "flash_lite",
        label: "Antigravity Flash Lite Tier (Gemini 3.5 Flash Lite)",
        tier: "flash_lite",
        kind: "tier",
        maps_to: "gemini-3.5-flash-lite (Gemini 3.5 Flash Lite)",
        description: "Server-managed Flash Lite tier alias; Antigravity routes 'flash_lite' to Gemini 3.5 Flash Lite",
      },
    ],
    efforts: ["minimal", "low", "medium", "high", "xhigh", "max"],
    default_model: "gemini-pro-orchestrator-neon",
    default_effort: "high",
  },
  {
    provider: "codex",
    label: "Codex (Subscription CLI / App-Server / API)",
    default_transport: "mcp_streamable_http",
    supported_transports: [
      "mcp_streamable_http",
      "mcp_stdio",
      "codex_app_server",
      "codex_exec",
      "codex_api",
    ],
    models: ["codex/gpt-6.2-sol", "gpt-6.1-sol", "gpt-5-codex", "o3", "gpt-4.1"],
    model_options: [
      {
        id: "codex/gpt-6.2-sol",
        label: "codex/gpt-6.2-sol",
        kind: "model",
        description: "Recommended Codex model (default)",
      },
      {
        id: "gpt-6.1-sol",
        label: "gpt-6.1-sol",
        kind: "model",
        description: "Codex 6.1 Sol model",
      },
      {
        id: "gpt-5-codex",
        label: "gpt-5-codex",
        kind: "model",
        description: "GPT-5 Codex model",
      },
      {
        id: "o3",
        label: "o3",
        kind: "model",
        description: "OpenAI o3 reasoning model",
      },
      {
        id: "gpt-4.1",
        label: "gpt-4.1",
        kind: "model",
        description: "GPT-4.1 general model",
      },
    ],
    efforts: ["minimal", "low", "medium", "high", "xhigh", "max"],
    default_model: "codex/gpt-6.2-sol",
    default_effort: "high",
  },
  {
    provider: "gemini",
    label: "Gemini API",
    default_transport: "gemini_api",
    supported_transports: ["gemini_api", "mcp_streamable_http"],
    models: ["gemini-2.5-pro", "gemini-2.5-flash", "gemini-2.5-flash-lite"],
    model_options: [
      {
        id: "gemini-2.5-pro",
        label: "gemini-2.5-pro",
        tier: "pro",
        kind: "model",
        description: "Flagship Gemini 2.5 Pro model for complex reasoning & coding",
      },
      {
        id: "gemini-2.5-flash",
        label: "gemini-2.5-flash",
        tier: "flash",
        kind: "model",
        description: "Balanced fast Gemini 2.5 Flash model (default)",
      },
      {
        id: "gemini-2.5-flash-lite",
        label: "gemini-2.5-flash-lite",
        tier: "flash_lite",
        kind: "model",
        description: "Ultra-fast lightweight Gemini 2.5 Flash-Lite model",
      },
    ],
    efforts: ["minimal", "low", "medium", "high", "max"],
    default_model: "gemini-2.5-flash",
    default_effort: "medium",
  },
  {
    provider: "claude",
    label: "Claude / External MCP",
    default_transport: "mcp_streamable_http",
    supported_transports: ["mcp_streamable_http", "mcp_stdio"],
    models: ["claude-sonnet-4", "claude-opus-4"],
    model_options: [
      {
        id: "claude-sonnet-4",
        label: "claude-sonnet-4",
        kind: "model",
        description: "Balanced Claude Sonnet 4 (default)",
      },
      {
        id: "claude-opus-4",
        label: "claude-opus-4",
        kind: "model",
        description: "High-capability Claude Opus 4",
      },
    ],
    efforts: ["low", "medium", "high", "max"],
    default_model: "claude-sonnet-4",
    default_effort: "high",
  },
  {
    provider: "custom",
    label: "Custom MCP Client",
    default_transport: "mcp_streamable_http",
    supported_transports: ["mcp_streamable_http", "mcp_stdio", "in_process"],
    models: [],
    model_options: [],
    efforts: ["minimal", "low", "medium", "high", "xhigh", "max"],
    default_model: "",
    default_effort: null,
  },
];

export function readStr(val: unknown): string | undefined {
  return typeof val === "string" && val.trim().length > 0 ? val.trim() : undefined;
}

function normalizeSingleOption(
  raw: ProviderModelOption,
  fallbackMeta?: ProviderModelOption
): NormalizedModelOption | null {
  const id =
    readStr(raw.id) ??
    readStr(raw.value) ??
    readStr(raw.model) ??
    fallbackMeta?.id;
  if (!id) return null;

  const label = readStr(raw.label) ?? readStr(raw.name) ?? fallbackMeta?.label ?? id;
  const description =
    readStr(raw.description) ??
    readStr(raw.detail) ??
    readStr(raw.note) ??
    readStr(fallbackMeta?.description);
  const tier = readStr(raw.tier) ?? readStr(fallbackMeta?.tier);
  const mapsTo =
    readStr(raw.maps_to) ??
    readStr(raw.mapped_to) ??
    readStr(raw.resolved_model) ??
    readStr(raw.target_model) ??
    readStr(fallbackMeta?.maps_to);
  const kind = readStr(raw.kind) ?? readStr(fallbackMeta?.kind);

  return {
    id,
    label,
    description,
    tier,
    mapsTo,
    kind,
  };
}

export function normalizeModelOptions(preset?: ProviderModelPreset | null): NormalizedModelOption[] {
  if (!preset) return [];
  const fallbackPreset = DEFAULT_PROVIDER_PRESETS.find((p) => p.provider === preset.provider);
  const fallbackById = new Map<string, ProviderModelOption>();
  for (const opt of fallbackPreset?.model_options ?? []) {
    fallbackById.set(opt.id, opt);
  }

  const out: NormalizedModelOption[] = [];
  const seen = new Set<string>();

  for (const raw of preset.model_options ?? []) {
    const tentativeId = readStr(raw.id) ?? readStr(raw.value) ?? readStr(raw.model);
    const norm = normalizeSingleOption(
      raw,
      tentativeId ? fallbackById.get(tentativeId) : undefined
    );
    if (norm && !seen.has(norm.id)) {
      seen.add(norm.id);
      out.push(norm);
    }
  }

  for (const modelId of preset.models ?? []) {
    const id = readStr(modelId);
    if (!id || seen.has(id)) continue;
    seen.add(id);
    const fb = fallbackById.get(id);
    out.push({
      id,
      label: readStr(fb?.label) ?? id,
      description: readStr(fb?.description),
      tier: readStr(fb?.tier),
      mapsTo: readStr(fb?.maps_to),
      kind: readStr(fb?.kind),
    });
  }

  return out;
}

export function mergeProviderPresets(
  serverPresets?: ProviderModelPreset[] | null
): ProviderModelPreset[] {
  if (!serverPresets || serverPresets.length === 0) {
    return DEFAULT_PROVIDER_PRESETS;
  }

  const merged: ProviderModelPreset[] = serverPresets.map((preset): ProviderModelPreset => {
    const normalized = normalizeModelOptions(preset);
    const models = Array.from(
      new Set([...(preset.models ?? []), ...normalized.map((o) => o.id)])
    );
    const modelOptions: ProviderModelOption[] = normalized.map((o) => ({
      id: o.id,
      label: o.label,
      description: o.description ?? null,
      tier: o.tier ?? null,
      maps_to: o.mapsTo ?? null,
      kind: o.kind ?? null,
    }));
    return {
      ...preset,
      models,
      model_options: modelOptions,
    };
  });

  const existingProviders = new Set(merged.map((p) => p.provider));
  for (const fb of DEFAULT_PROVIDER_PRESETS) {
    if (!existingProviders.has(fb.provider)) {
      merged.push(fb);
    }
  }

  return merged;
}

export function findProviderPreset(
  presets: ProviderModelPreset[],
  provider?: AgentProvider | "" | null
): ProviderModelPreset | undefined {
  if (!provider) return undefined;
  return presets.find((p) => p.provider === provider);
}

export function findModelOption(
  presets: ProviderModelPreset[],
  provider: AgentProvider | "" | null | undefined,
  modelId: string | null | undefined
): NormalizedModelOption | undefined {
  const id = readStr(modelId);
  if (!id) return undefined;
  const scoped = provider ? presets.filter((p) => p.provider === provider) : presets;
  for (const preset of scoped) {
    const match = normalizeModelOptions(preset).find((o) => o.id === id);
    if (match) return match;
  }
  return undefined;
}

export interface ExtractedModelTelemetry {
  provider?: string;
  transport?: string;
  conversationId?: string;
  requestedModel?: string;
  effectiveModel?: string;
  actualModel?: string;
  displayModel?: string;
  fallbackUsed?: boolean;
  fallbackFrom?: string;
  fallbackReason?: string;
  progressRunState?: ConversationRunState;
}

export function parseAntigravityProgressMessage(msg: string): {
  conversationId?: string;
  requestedModel?: string;
  effectiveModel?: string;
  actualModel?: string;
  fallbackFrom?: string;
  fallbackUsed?: boolean;
  runState?: ConversationRunState;
} {
  const fallbackWithTierMatch = msg.match(
    /Started Antigravity conversation\s+([0-9a-zA-Z_-]+)\s+with model\s+(\S+)\s+\(fallback from\s+([^\s;)]+)\s+via tier\s+([^\s;)]+);\s*resolved\s+([^)]+)\)/i
  );
  if (fallbackWithTierMatch) {
    return {
      conversationId: fallbackWithTierMatch[1],
      effectiveModel: fallbackWithTierMatch[4],
      actualModel: fallbackWithTierMatch[5].trim(),
      fallbackFrom: fallbackWithTierMatch[3],
      requestedModel: fallbackWithTierMatch[3],
      fallbackUsed: true,
    };
  }

  const fallbackMatch = msg.match(
    /Started Antigravity conversation\s+([0-9a-zA-Z_-]+)\s+with model\s+(\S+)\s+\(fallback from\s+([^)]+)\)/i
  );
  if (fallbackMatch) {
    return {
      conversationId: fallbackMatch[1],
      effectiveModel: fallbackMatch[2],
      fallbackFrom: fallbackMatch[3].trim(),
      requestedModel: fallbackMatch[3].trim(),
      fallbackUsed: true,
    };
  }

  const requestedResolvedMatch = msg.match(
    /Started Antigravity conversation\s+([0-9a-zA-Z_-]+)\s+with model\s+(\S+)\s+\(requested\s+([^\s;)]+);\s*resolved\s+([^)]+)\)/i
  );
  if (requestedResolvedMatch) {
    return {
      conversationId: requestedResolvedMatch[1],
      effectiveModel: requestedResolvedMatch[2],
      requestedModel: requestedResolvedMatch[3],
      actualModel: requestedResolvedMatch[4].trim(),
    };
  }

  const startedMatch = msg.match(
    /Started Antigravity conversation\s+([0-9a-zA-Z_-]+)\s+with model\s+(\S+)/i
  );
  if (startedMatch) {
    return {
      conversationId: startedMatch[1],
      effectiveModel: startedMatch[2],
    };
  }

  const resolvedPollMatch = msg.match(
    /Antigravity conversation\s+([0-9a-zA-Z_-]+)\s+resolved model\s+(\S+)\s+\(requested\s+([^)]+)\)/i
  );
  if (resolvedPollMatch) {
    return {
      conversationId: resolvedPollMatch[1],
      actualModel: resolvedPollMatch[2],
      effectiveModel: resolvedPollMatch[2],
      requestedModel: resolvedPollMatch[3].trim(),
    };
  }

  const runningMatch = msg.match(
    /Antigravity conversation\s+([0-9a-zA-Z_-]+)\s+\(([^)]+)\)\s+is running/i
  );
  if (runningMatch) {
    return {
      conversationId: runningMatch[1],
      effectiveModel: runningMatch[2].trim(),
      runState: "RUN_STATE_RUNNING",
    };
  }

  const genericConvMatch = msg.match(
    /(?:Started Antigravity conversation|Antigravity conversation)\s+([0-9a-fA-F-]{8,})/
  );
  return {
    conversationId: genericConvMatch?.[1],
    runState: msg.includes("is running") ? "RUN_STATE_RUNNING" : undefined,
  };
}

export function extractModelTelemetryFromEvent(ev: AuditEvent): ExtractedModelTelemetry {
  const payload = (ev.payload ?? {}) as Record<string, unknown>;
  const isDispatch =
    ev.event_type === "task.decompose_dispatched" ||
    ev.event_type === "orchestrator.step_dispatched";

  let provider = readStr(payload.provider);
  let transport = readStr(payload.transport);
  let conversationId = readStr(payload.conversation_id);
  let requestedModel =
    readStr(payload.configured_model) ??
    readStr(payload.requested_model) ??
    readStr(payload.dispatched_model);
  let effectiveModel = readStr(payload.effective_model);
  let actualModel =
    readStr(payload.actual_model) ?? readStr(payload.resolved_model);
  const payloadModel = readStr(payload.model);
  let fallbackFrom = readStr(payload.fallback_from);
  let fallbackUsed = payload.fallback_used === true || Boolean(fallbackFrom);
  let fallbackReason =
    readStr(payload.fallback_reason) ??
    (fallbackUsed && readStr(payload.fallback_tier)
      ? `Fallback tier: ${readStr(payload.fallback_tier)}`
      : undefined);
  let progressRunState: ConversationRunState | undefined;

  if (isDispatch) {
    if (!requestedModel && payloadModel) {
      requestedModel = payloadModel;
    }
  } else if (ev.event_type === "orchestrator.awaiting_mcp_agent") {
    fallbackReason = fallbackReason ?? readStr(payload.reason);
    if (fallbackReason) fallbackUsed = true;
  } else if (ev.event_type === "task.progress") {
    const msg = readStr(payload.message);
    if (msg) {
      const parsed = parseAntigravityProgressMessage(msg);
      if (parsed.conversationId && !conversationId) {
        conversationId = parsed.conversationId;
      }
      if (parsed.requestedModel && !requestedModel) {
        requestedModel = parsed.requestedModel;
      }
      if (parsed.actualModel && !actualModel) {
        actualModel = parsed.actualModel;
      }
      if (parsed.effectiveModel && !effectiveModel) {
        effectiveModel = parsed.effectiveModel;
      }
      if (parsed.fallbackFrom && !fallbackFrom) {
        fallbackFrom = parsed.fallbackFrom;
      }
      if (parsed.fallbackUsed) {
        fallbackUsed = true;
      }
      if (parsed.runState) {
        progressRunState = parsed.runState;
      }
    }
    if (!effectiveModel && !actualModel && payloadModel) {
      effectiveModel = payloadModel;
    }
  } else if (!effectiveModel && !actualModel && payloadModel) {
    effectiveModel = payloadModel;
  }

  if (fallbackFrom) {
    fallbackUsed = true;
  }
  if (fallbackUsed && !fallbackFrom && requestedModel) {
    fallbackFrom = requestedModel;
  }

  const displayModel =
    actualModel ?? effectiveModel ?? requestedModel ?? payloadModel;

  return {
    provider,
    transport,
    conversationId,
    requestedModel,
    effectiveModel,
    actualModel,
    displayModel,
    fallbackUsed: fallbackUsed || undefined,
    fallbackFrom,
    fallbackReason,
    progressRunState,
  };
}

const TIER_ALIASES = new Set(["pro", "flash", "flash_lite"]);

export interface ModelTelemetryFields {
  provider?: string;
  transport?: string;
  requestedModel?: string;
  effectiveModel?: string;
  actualModel?: string;
  model?: string;
  fallbackUsed?: boolean;
  fallbackFrom?: string;
  fallbackReason?: string;
  conversationId?: string;
}

export function mergeTelemetryFields(
  prev: ModelTelemetryFields | undefined,
  tel: ExtractedModelTelemetry
): ModelTelemetryFields {
  const requestedModel = tel.requestedModel ?? prev?.requestedModel;
  let effectiveModel = tel.effectiveModel ?? prev?.effectiveModel;
  let actualModel = tel.actualModel ?? prev?.actualModel;

  if (
    !tel.actualModel &&
    tel.effectiveModel &&
    prev?.effectiveModel &&
    TIER_ALIASES.has(prev.effectiveModel) &&
    !TIER_ALIASES.has(tel.effectiveModel)
  ) {
    effectiveModel = prev.effectiveModel;
    actualModel = tel.effectiveModel;
  }

  const fallbackFrom = tel.fallbackFrom ?? prev?.fallbackFrom;
  const fallbackUsed = Boolean(tel.fallbackUsed || prev?.fallbackUsed || fallbackFrom);
  const fallbackReason = tel.fallbackReason ?? prev?.fallbackReason;
  const model = actualModel ?? effectiveModel ?? prev?.model ?? requestedModel;

  return {
    provider: tel.provider ?? prev?.provider,
    transport: tel.transport ?? prev?.transport,
    requestedModel,
    effectiveModel,
    actualModel,
    model,
    fallbackUsed: fallbackUsed || undefined,
    fallbackFrom,
    fallbackReason,
    conversationId: tel.conversationId ?? prev?.conversationId,
  };
}

function parseActivityPhase(v: unknown): TaskLiveActivity["phase"] | undefined {
  const s = readStr(v);
  if (s === "decomposing" || s === "executing" || s === "merging" || s === "optimizing") {
    return s;
  }
  return undefined;
}

function parseStepRole(v: unknown): TaskLiveActivity["stepRole"] | undefined {
  const s = readStr(v);
  if (s === "leaf" || s === "parent_rollup") return s;
  return undefined;
}

function readNum(v: unknown): number | undefined {
  return typeof v === "number" && Number.isFinite(v) ? v : undefined;
}

function readStrArray(v: unknown): string[] | undefined {
  if (!Array.isArray(v)) return undefined;
  const out = v
    .map((item) => (typeof item === "string" ? item.trim() : ""))
    .filter((s) => s.length > 0);
  return out.length > 0 ? out : undefined;
}

export interface ActivityEventOptions {
  isParentTask?: boolean;
  targetTaskId?: string;
  fallbackTotalChildCount?: number;
}

export function applyAuditEventToActivity(
  prev: TaskLiveActivity | undefined,
  ev: AuditEvent,
  options?: ActivityEventOptions
): TaskLiveActivity | undefined {
  const taskId = options?.targetTaskId ?? ev.task_id;
  if (!taskId) return prev;
  const payload = (ev.payload ?? {}) as Record<string, unknown>;
  const tel = extractModelTelemetryFromEvent(ev);
  const runId = readStr(ev.run_id) ?? prev?.runId;
  const isParentTask = Boolean(options?.isParentTask);
  const sharedContext = {
    sharedConversation:
      typeof payload.shared_conversation === "boolean"
        ? payload.shared_conversation
        : undefined,
    sharedParentTaskId: readStr(payload.shared_parent_task_id),
    sharedSiblingCount:
      typeof payload.shared_sibling_count === "number"
        ? payload.shared_sibling_count
        : undefined,
    inheritedFromParent:
      typeof payload.inherited_from_parent === "boolean"
        ? payload.inherited_from_parent
        : undefined,
  };
  const carryShared = (base?: TaskLiveActivity) => ({
    sharedConversation: sharedContext.sharedConversation ?? base?.sharedConversation,
    sharedParentTaskId: sharedContext.sharedParentTaskId ?? base?.sharedParentTaskId,
    sharedSiblingCount: sharedContext.sharedSiblingCount ?? base?.sharedSiblingCount,
    inheritedFromParent: sharedContext.inheritedFromParent ?? base?.inheritedFromParent,
  });
  const carryMergeMeta = (base?: TaskLiveActivity) => ({
    stepRole: base?.stepRole,
    mergeStatus: base?.mergeStatus,
    mergedChildCount: base?.mergedChildCount,
    totalChildCount: base?.totalChildCount,
    activeMergeTaskIds: base?.activeMergeTaskIds,
    conflictedFiles: base?.conflictedFiles,
  });

  switch (ev.event_type) {
    case "task.decompose_dispatched": {
      const requestedModel = tel.requestedModel;
      return {
        taskId,
        runId,
        phase: "decomposing",
        active: true,
        stepRole: undefined,
        mergeStatus: undefined,
        mergedChildCount: undefined,
        totalChildCount: undefined,
        activeMergeTaskIds: undefined,
        conflictedFiles: undefined,
        provider: tel.provider ?? prev?.provider,
        transport: tel.transport ?? prev?.transport,
        model: tel.displayModel ?? requestedModel,
        requestedModel,
        effectiveModel: tel.effectiveModel,
        actualModel: tel.actualModel,
        fallbackUsed: tel.fallbackUsed ?? false,
        fallbackFrom: tel.fallbackFrom,
        fallbackReason: tel.fallbackReason,
        conversationId: undefined,
        conversationState: "starting",
        summary: undefined,
        message: undefined,
        createdSubtasks: undefined,
        sharedConversation: undefined,
        sharedParentTaskId: undefined,
        sharedSiblingCount: undefined,
        inheritedFromParent: undefined,
        error: undefined,
        updatedAt: ev.created_at,
      };
    }
    case "orchestrator.step_dispatched": {
      const explicitPhase = parseActivityPhase(payload.phase);
      const explicitRole = parseStepRole(payload.step_role);
      const stepRole: TaskLiveActivity["stepRole"] =
        explicitRole ??
        (explicitPhase === "optimizing" || isParentTask ? "parent_rollup" : "leaf");
      const phase: TaskLiveActivity["phase"] =
        explicitPhase ?? (stepRole === "parent_rollup" ? "optimizing" : "executing");
      const isSameExec =
        prev?.phase === phase && (!ev.run_id || prev.runId === ev.run_id);
      const requestedModel = tel.requestedModel;
      return {
        taskId,
        runId,
        phase,
        active: true,
        stepRole,
        mergeStatus: prev?.mergeStatus === "merged" ? "merged" : undefined,
        mergedChildCount: prev?.mergedChildCount,
        totalChildCount:
          prev?.totalChildCount ??
          (Array.isArray(payload.child_task_ids) && payload.child_task_ids.length > 0
            ? payload.child_task_ids.length
            : options?.fallbackTotalChildCount),
        activeMergeTaskIds: undefined,
        conflictedFiles: undefined,
        provider: tel.provider ?? prev?.provider,
        transport: tel.transport ?? prev?.transport,
        model: tel.displayModel ?? requestedModel,
        requestedModel,
        effectiveModel: tel.effectiveModel,
        actualModel: tel.actualModel,
        fallbackUsed: tel.fallbackUsed ?? false,
        fallbackFrom: tel.fallbackFrom,
        fallbackReason: tel.fallbackReason,
        conversationId: isSameExec ? prev?.conversationId : undefined,
        conversationState: "starting",
        summary: isSameExec ? prev?.summary : undefined,
        message: undefined,
        createdSubtasks: prev?.createdSubtasks,
        ...carryShared(isSameExec ? prev : undefined),
        error: undefined,
        updatedAt: ev.created_at,
      };
    }
    case "orchestrator.awaiting_mcp_agent": {
      const merged = mergeTelemetryFields(prev, tel);
      return {
        taskId,
        runId,
        phase: prev?.phase ?? (isParentTask ? "optimizing" : "executing"),
        active: false,
        ...carryMergeMeta(prev),
        ...merged,
        conversationState: prev?.conversationState,
        summary: prev?.summary,
        message: tel.fallbackReason ?? prev?.message,
        createdSubtasks: prev?.createdSubtasks,
        ...carryShared(prev),
        error: prev?.error,
        updatedAt: ev.created_at,
      };
    }
    case "task.conversation_state": {
      const explicitPhase = parseActivityPhase(payload.phase);
      const phase: TaskLiveActivity["phase"] =
        explicitPhase ?? prev?.phase ?? (isParentTask ? "optimizing" : "executing");
      const stepRole =
        parseStepRole(payload.step_role) ??
        prev?.stepRole ??
        (phase === "optimizing" ? "parent_rollup" : undefined);
      const runState = (readStr(payload.run_state) ??
        prev?.conversationState ??
        "starting") as ConversationRunState;
      const active = runState === "starting" || runState === "RUN_STATE_RUNNING";
      const merged = mergeTelemetryFields(prev, tel);

      return {
        taskId,
        runId,
        phase,
        active,
        ...carryMergeMeta(prev),
        stepRole,
        ...merged,
        conversationState: runState,
        summary: readStr(payload.summary) ?? prev?.summary,
        message: prev?.message,
        createdSubtasks: prev?.createdSubtasks,
        ...carryShared(prev),
        error:
          runState === "RUN_STATE_CANCELLING" || runState === "failed"
            ? prev?.error
            : undefined,
        updatedAt: ev.created_at,
      };
    }
    case "task.progress": {
      const msg = readStr(payload.message);
      const fallbackState = tel.progressRunState ?? prev?.conversationState;
      const fallbackActive =
        tel.progressRunState === "RUN_STATE_RUNNING" ? true : prev?.active ?? false;
      const merged = mergeTelemetryFields(prev, tel);

      return {
        taskId,
        runId,
        phase: prev?.phase ?? (isParentTask ? "optimizing" : "executing"),
        active: fallbackActive,
        ...carryMergeMeta(prev),
        ...merged,
        conversationState: fallbackState,
        summary: prev?.summary,
        message: msg ?? prev?.message,
        createdSubtasks: prev?.createdSubtasks,
        ...carryShared(prev),
        error: prev?.error,
        updatedAt: ev.created_at,
      };
    }
    case "task.decompose_completed": {
      const count =
        typeof payload.created_count === "number"
          ? payload.created_count
          : prev?.createdSubtasks;
      const merged = mergeTelemetryFields(prev, tel);

      return {
        taskId,
        runId,
        phase: "decomposing",
        active: false,
        ...carryMergeMeta(prev),
        ...merged,
        conversationState: "RUN_STATE_IDLE",
        summary: readStr(payload.summary) ?? prev?.summary,
        message: prev?.message,
        createdSubtasks: count,
        ...carryShared(prev),
        error: undefined,
        updatedAt: ev.created_at,
      };
    }
    case "task.decompose_failed": {
      const merged = mergeTelemetryFields(prev, tel);

      return {
        taskId,
        runId,
        phase: "decomposing",
        active: false,
        ...carryMergeMeta(prev),
        ...merged,
        conversationState: "failed",
        summary: prev?.summary,
        message: prev?.message,
        createdSubtasks: prev?.createdSubtasks,
        ...carryShared(prev),
        error: readStr(payload.error) ?? prev?.error,
        updatedAt: ev.created_at,
      };
    }
    case "task.claimed":
    case "run.step_started": {
      const explicitPhase = parseActivityPhase(payload.phase);
      const explicitRole = parseStepRole(payload.step_role);
      const isRollup =
        explicitPhase === "optimizing" ||
        explicitRole === "parent_rollup" ||
        prev?.phase === "optimizing" ||
        isParentTask;
      const phase: TaskLiveActivity["phase"] =
        explicitPhase ?? (isRollup ? "optimizing" : "executing");
      const stepRole: TaskLiveActivity["stepRole"] =
        explicitRole ?? (isRollup ? "parent_rollup" : prev?.stepRole ?? "leaf");
      const merged = mergeTelemetryFields(prev, tel);
      return {
        taskId,
        runId,
        phase,
        active: true,
        ...carryMergeMeta(prev),
        stepRole,
        activeMergeTaskIds: undefined,
        conflictedFiles: undefined,
        ...merged,
        conversationState:
          prev?.conversationState === "RUN_STATE_RUNNING"
            ? "RUN_STATE_RUNNING"
            : "starting",
        summary: prev?.summary,
        message: prev?.message,
        createdSubtasks: prev?.createdSubtasks,
        ...carryShared(prev),
        error: undefined,
        updatedAt: ev.created_at,
      };
    }
    case "worktree.merge_started": {
      const childId = readStr(payload.incoming_task_id) ?? readStr(ev.task_id);
      const prevIds = prev?.activeMergeTaskIds ?? [];
      const activeMergeTaskIds =
        childId && !prevIds.includes(childId) ? [...prevIds, childId] : [...prevIds];
      const mergedChildCount = readNum(payload.merged_child_count) ?? prev?.mergedChildCount;
      const totalChildCount =
        readNum(payload.total_child_count) ??
        prev?.totalChildCount ??
        options?.fallbackTotalChildCount;
      const branch = readStr(payload.branch);
      const targetBranch = readStr(payload.target_branch);
      const msg =
        branch && targetBranch
          ? `Merging ${branch} -> ${targetBranch}`
          : "Merging worktree branch";
      return {
        ...prev,
        taskId,
        runId,
        phase: "merging",
        active: true,
        stepRole: isParentTask ? "parent_rollup" : prev?.stepRole,
        mergeStatus: "merging",
        mergedChildCount,
        totalChildCount,
        activeMergeTaskIds: activeMergeTaskIds.length > 0 ? activeMergeTaskIds : undefined,
        conflictedFiles: undefined,
        conversationState: "RUN_STATE_RUNNING",
        message: msg,
        error: undefined,
        updatedAt: ev.created_at,
      };
    }
    case "worktree.merge_conflict": {
      const childId = readStr(payload.incoming_task_id) ?? readStr(ev.task_id);
      const prevIds = prev?.activeMergeTaskIds ?? [];
      const activeMergeTaskIds =
        childId && !prevIds.includes(childId) ? [...prevIds, childId] : [...prevIds];
      const conflictedFiles = readStrArray(payload.conflicted_files) ?? prev?.conflictedFiles;
      const mergedChildCount = readNum(payload.merged_child_count) ?? prev?.mergedChildCount;
      const totalChildCount =
        readNum(payload.total_child_count) ??
        prev?.totalChildCount ??
        options?.fallbackTotalChildCount;
      const msg = conflictedFiles?.length
        ? `Resolving merge conflict: ${conflictedFiles.join(", ")}`
        : "Resolving worktree merge conflict";
      return {
        ...prev,
        taskId,
        runId,
        phase: "merging",
        active: true,
        stepRole: isParentTask ? "parent_rollup" : prev?.stepRole,
        mergeStatus: "conflict_resolving",
        mergedChildCount,
        totalChildCount,
        activeMergeTaskIds: activeMergeTaskIds.length > 0 ? activeMergeTaskIds : undefined,
        conflictedFiles,
        conversationState: "RUN_STATE_RUNNING",
        message: msg,
        error: undefined,
        updatedAt: ev.created_at,
      };
    }
    case "worktree.conflict_party_responded": {
      const childId = readStr(payload.incoming_task_id) ?? readStr(ev.task_id);
      const prevIds = prev?.activeMergeTaskIds ?? [];
      const activeMergeTaskIds =
        childId && !prevIds.includes(childId) ? [...prevIds, childId] : [...prevIds];
      const summary = readStr(payload.summary);
      return {
        ...prev,
        taskId,
        runId,
        phase: "merging",
        active: true,
        stepRole: isParentTask ? "parent_rollup" : prev?.stepRole,
        mergeStatus: "conflict_resolving",
        mergedChildCount: prev?.mergedChildCount,
        totalChildCount: prev?.totalChildCount ?? options?.fallbackTotalChildCount,
        activeMergeTaskIds: activeMergeTaskIds.length > 0 ? activeMergeTaskIds : undefined,
        conflictedFiles: prev?.conflictedFiles,
        conversationState: "RUN_STATE_RUNNING",
        summary: summary ?? prev?.summary,
        message: summary ?? prev?.message ?? "Conflict party responded",
        error: undefined,
        updatedAt: ev.created_at,
      };
    }
    case "worktree.merge_conflict_resolved": {
      const childId = readStr(payload.incoming_task_id) ?? readStr(ev.task_id);
      const remainingIds = (prev?.activeMergeTaskIds ?? []).filter((id) => id !== childId);
      const stillMerging = remainingIds.length > 0;
      const mergedChildCount = readNum(payload.merged_child_count) ?? prev?.mergedChildCount;
      const totalChildCount =
        readNum(payload.total_child_count) ??
        prev?.totalChildCount ??
        options?.fallbackTotalChildCount;
      const summary = readStr(payload.summary) ?? "Merge conflict resolved";
      return {
        ...prev,
        taskId,
        runId,
        phase: "merging",
        active: stillMerging,
        stepRole: isParentTask ? "parent_rollup" : prev?.stepRole,
        mergeStatus: stillMerging ? "merging" : "merged",
        mergedChildCount,
        totalChildCount,
        activeMergeTaskIds: stillMerging ? remainingIds : undefined,
        conflictedFiles: undefined,
        conversationState: stillMerging ? "RUN_STATE_RUNNING" : "RUN_STATE_IDLE",
        summary,
        message: summary,
        error: undefined,
        updatedAt: ev.created_at,
      };
    }
    case "worktree.merged": {
      const childId = readStr(payload.incoming_task_id) ?? readStr(ev.task_id);
      const remainingIds = (prev?.activeMergeTaskIds ?? []).filter((id) => id !== childId);
      const stillMerging = remainingIds.length > 0;
      const payloadMerged = readNum(payload.merged_child_count);
      const mergedChildCount =
        payloadMerged !== undefined
          ? payloadMerged
          : isParentTask
          ? (prev?.mergedChildCount ?? 0) + 1
          : prev?.mergedChildCount;
      const totalChildCount =
        readNum(payload.total_child_count) ??
        prev?.totalChildCount ??
        options?.fallbackTotalChildCount;
      const branch = readStr(payload.branch);
      const targetBranch = readStr(payload.target_branch);
      const msg =
        branch && targetBranch
          ? `Merged ${branch} -> ${targetBranch}`
          : "Worktree branch merged";
      return {
        ...prev,
        taskId,
        runId,
        phase: "merging",
        active: stillMerging,
        stepRole: isParentTask ? "parent_rollup" : prev?.stepRole,
        mergeStatus: stillMerging ? "merging" : "merged",
        mergedChildCount,
        totalChildCount,
        activeMergeTaskIds: stillMerging ? remainingIds : undefined,
        conflictedFiles: stillMerging ? prev?.conflictedFiles : undefined,
        conversationState: stillMerging ? "RUN_STATE_RUNNING" : "RUN_STATE_IDLE",
        message: msg,
        error: undefined,
        updatedAt: ev.created_at,
      };
    }
    case "worktree.merge_conflict_escalated": {
      const childId = readStr(payload.incoming_task_id) ?? readStr(ev.task_id);
      const remainingIds = (prev?.activeMergeTaskIds ?? []).filter((id) => id !== childId);
      const conflictedFiles = readStrArray(payload.conflicted_files) ?? prev?.conflictedFiles;
      const mergedChildCount = readNum(payload.merged_child_count) ?? prev?.mergedChildCount;
      const totalChildCount =
        readNum(payload.total_child_count) ??
        prev?.totalChildCount ??
        options?.fallbackTotalChildCount;
      const errMsg =
        readStr(payload.error) ?? "Merge conflict escalated for human intervention";
      return {
        ...prev,
        taskId,
        runId,
        phase: "merging",
        active: false,
        stepRole: isParentTask ? "parent_rollup" : prev?.stepRole,
        mergeStatus: "escalated",
        mergedChildCount,
        totalChildCount,
        activeMergeTaskIds: remainingIds.length > 0 ? remainingIds : undefined,
        conflictedFiles,
        conversationState: "failed",
        message: errMsg,
        error: errMsg,
        updatedAt: ev.created_at,
      };
    }
    case "worktree.merge_failed": {
      const childId = readStr(payload.incoming_task_id) ?? readStr(ev.task_id);
      const remainingIds = (prev?.activeMergeTaskIds ?? []).filter((id) => id !== childId);
      const mergedChildCount = readNum(payload.merged_child_count) ?? prev?.mergedChildCount;
      const totalChildCount =
        readNum(payload.total_child_count) ??
        prev?.totalChildCount ??
        options?.fallbackTotalChildCount;
      const errMsg = readStr(payload.error) ?? "Worktree merge failed";
      return {
        ...prev,
        taskId,
        runId,
        phase: "merging",
        active: false,
        stepRole: isParentTask ? "parent_rollup" : prev?.stepRole,
        mergeStatus: "failed",
        mergedChildCount,
        totalChildCount,
        activeMergeTaskIds: remainingIds.length > 0 ? remainingIds : undefined,
        conflictedFiles: prev?.conflictedFiles,
        conversationState: "failed",
        message: errMsg,
        error: errMsg,
        updatedAt: ev.created_at,
      };
    }
    case "task.updated": {
      const nextStatus = readStr(payload.status);
      if (!prev || !nextStatus) return prev;
      if (nextStatus === "failed") {
        return {
          ...prev,
          active: false,
          conversationState: "failed",
          updatedAt: ev.created_at,
        };
      }
      if (nextStatus === "ready" || nextStatus === "backlog") {
        if (
          prev.phase === "executing" ||
          prev.phase === "optimizing" ||
          prev.conversationState === "failed" ||
          prev.error
        ) {
          return {
            ...prev,
            active: false,
            conversationState: "RUN_STATE_IDLE",
            error: undefined,
            updatedAt: ev.created_at,
          };
        }
        return prev;
      }
      if (
        nextStatus === "done" ||
        nextStatus === "in_review" ||
        nextStatus === "blocked" ||
        nextStatus === "cancelled"
      ) {
        const shouldClearDecompose =
          prev.phase === "decomposing" &&
          prev.active &&
          (nextStatus === "done" || nextStatus === "cancelled");
        const shouldClearExecuting =
          (prev.phase === "executing" || prev.phase === "optimizing") && prev.active;
        const shouldClearMerging =
          prev.phase === "merging" &&
          prev.active &&
          (nextStatus === "done" || nextStatus === "cancelled");
        const shouldClearFailed = prev.conversationState === "failed" || Boolean(prev.error);
        if (
          shouldClearDecompose ||
          shouldClearExecuting ||
          shouldClearMerging ||
          shouldClearFailed
        ) {
          return {
            ...prev,
            active: false,
            conversationState:
              nextStatus === "cancelled" ? "RUN_STATE_CANCELLING" : "RUN_STATE_IDLE",
            error: undefined,
            updatedAt: ev.created_at,
          };
        }
      }
      return prev;
    }
    case "approval.resolved": {
      if (!prev) return prev;
      const decision = readStr(payload.status);
      const isSupplement = payload.action === "continue_with_supplement";
      if (
        ((prev.phase === "executing" || prev.phase === "optimizing") && prev.active) ||
        ((decision === "approved" || isSupplement) &&
          (prev.conversationState === "failed" || Boolean(prev.error)))
      ) {
        return {
          ...prev,
          active: false,
          conversationState: "RUN_STATE_IDLE",
          error: undefined,
          updatedAt: ev.created_at,
        };
      }
      return prev;
    }
    case "task.handoff":
    case "task.completed":
    case "run.step_completed":
    case "run.step_recovered":
    case "task.released": {
      const merged = mergeTelemetryFields(prev, tel);
      if (ev.event_type === "run.step_recovered") {
        if (!prev) return prev;
        return {
          ...prev,
          phase: prev.phase === "optimizing" ? "optimizing" : "executing",
          active: false,
          ...merged,
          conversationState: "RUN_STATE_IDLE",
          message: readStr(payload.reason) ?? prev.message,
          error: undefined,
          updatedAt: ev.created_at,
        };
      }
      if (!prev && !merged.model && !merged.fallbackUsed) return prev;
      return {
        taskId,
        runId,
        phase: prev?.phase ?? (isParentTask ? "optimizing" : "executing"),
        active: false,
        ...carryMergeMeta(prev),
        ...merged,
        conversationState: "RUN_STATE_IDLE",
        summary: readStr(payload.summary) ?? readStr(payload.handoff_summary) ?? prev?.summary,
        message: readStr(payload.reason) ?? prev?.message,
        createdSubtasks: prev?.createdSubtasks,
        ...carryShared(prev),
        error: undefined,
        updatedAt: ev.created_at,
      };
    }
    case "task.failed": {
      const merged = mergeTelemetryFields(prev, tel);
      if (!prev && !merged.model && !merged.fallbackUsed) return prev;
      return {
        taskId,
        runId,
        phase: prev?.phase ?? (isParentTask ? "optimizing" : "executing"),
        active: false,
        ...carryMergeMeta(prev),
        ...merged,
        conversationState: "failed",
        summary: prev?.summary,
        message: prev?.message,
        createdSubtasks: prev?.createdSubtasks,
        ...carryShared(prev),
        error: readStr(payload.reason) ?? readStr(payload.error) ?? prev?.error,
        updatedAt: ev.created_at,
      };
    }
    default:
      return prev;
  }
}

export interface ModelDisplayInfo {
  primaryModel?: string;
  requestedModel?: string;
  effectiveModel?: string;
  actualModel?: string;
  fallbackUsed: boolean;
  fallbackFrom?: string;
  fallbackReason?: string;
}

export function resolveModelDisplay(input: {
  actualModel?: string | null;
  effectiveModel?: string | null;
  requestedModel?: string | null;
  model?: string | null;
  fallbackUsed?: boolean;
  fallbackFrom?: string | null;
  fallbackReason?: string | null;
}): ModelDisplayInfo {
  const actualModel = readStr(input.actualModel);
  const effectiveModel = readStr(input.effectiveModel);
  const requestedModel = readStr(input.requestedModel);
  const model = readStr(input.model);
  const fallbackFrom = readStr(input.fallbackFrom);
  const fallbackReason = readStr(input.fallbackReason);
  const fallbackUsed = Boolean(input.fallbackUsed || fallbackFrom);
  const primaryModel = actualModel ?? effectiveModel ?? model ?? requestedModel;

  return {
    primaryModel,
    requestedModel,
    effectiveModel,
    actualModel,
    fallbackUsed,
    fallbackFrom,
    fallbackReason,
  };
}
