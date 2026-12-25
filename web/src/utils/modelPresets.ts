import type {
  AgentProvider,
  AntigravityModelsResponse,
  AuditEvent,
  ConversationRunState,
  DialogueAdjustmentRecord,
  ProviderModelOption,
  ProviderModelPreset,
  ReasoningEffort,
  TaskLiveActivity,
} from "../types";
import {
  mergeDialogueAdjustments,
  mergeIncrementalDialogueNotes,
  parseDialogueEventNotes,
  parseDialogueEventSummary,
} from "./runMode";

export interface NormalizedModelOption {
  id: string;
  label: string;
  description?: string;
  tier?: string;
  mapsTo?: string;
  kind?: string;
  defaultEffort?: ReasoningEffort;
  isDefault?: boolean;
  deprecated?: boolean;
  source?: string;
}
export interface AntigravityTierMappingItem { tier: "pro" | "flash" | "flash_lite"; label: string; mapsTo: string; effortHintZh: string; effortHintEn: string; }
export interface ExtractedModelTelemetry { provider?: string; transport?: string; conversationId?: string; requestedModel?: string; effectiveModel?: string; actualModel?: string; displayModel?: string; fallbackUsed?: boolean; fallbackFrom?: string; fallbackReason?: string; progressRunState?: ConversationRunState; }
export interface ModelTelemetryFields { provider?: string; transport?: string; requestedModel?: string; effectiveModel?: string; actualModel?: string; model?: string; fallbackUsed?: boolean; fallbackFrom?: string; fallbackReason?: string; conversationId?: string; }
export interface ActivityEventOptions { isParentTask?: boolean; targetTaskId?: string; fallbackTotalChildCount?: number; }
export interface ModelDisplayInfo { primaryModel?: string; requestedModel?: string; effectiveModel?: string; actualModel?: string; fallbackUsed: boolean; fallbackFrom?: string; fallbackReason?: string; }

export interface AntigravityDefaultAndTierGuide {
  defaultModel: string;
  defaultLabel: string;
  tiers: AntigravityTierMappingItem[];
}

export const FALLBACK_ANTIGRAVITY_DEFAULT_MODEL = "gemini-pro-orchestrator-neon";

export const ANTIGRAVITY_TIER_GUIDE: AntigravityTierMappingItem[] = [
  { tier: "pro", label: "pro", mapsTo: "gemini-4-hydrogen-tiered-xhigh", effortHintZh: "服务端 Pro 档（非 Neon；推荐使用具体 ID gemini-pro-orchestrator-neon）", effortHintEn: "Server Pro tier (Hydrogen XHigh; use concrete gemini-pro-orchestrator-neon for Neon)" },
  { tier: "flash", label: "flash", mapsTo: "gemini-4-hydrogen-tiered-high", effortHintZh: "Low / Medium 轻量档", effortHintEn: "Low / Medium fast tier" },
  { tier: "flash_lite", label: "flash_lite", mapsTo: "gemini-3.5-flash-lite (Gemini 3.5 Flash Lite)", effortHintZh: "Minimal 极速档", effortHintEn: "Minimal lightweight tier" },
];

type OptTuple = [string, string, string?, ("model" | "tier")?, string?, string?];
type PresetTuple = [AgentProvider, string, ProviderModelPreset["default_transport"], ProviderModelPreset["supported_transports"], OptTuple[], ProviderModelPreset["efforts"], string, ProviderModelPreset["default_effort"]];
const ALL_EFFORTS: ProviderModelPreset["efforts"] = ["minimal", "low", "medium", "high", "xhigh", "max"];
const agOpt = (id: string, label: string, desc: string, tier = "pro", fb = "gemini-4-neon-high → pro"): OptTuple => [id, label, desc, "model", tier, `${id} (fallback → ${fb})`];
const agTier = (id: "pro" | "flash" | "flash_lite", label: string, target: string): OptTuple => [id, label, `Server-managed ${id} tier alias; routes '${id}' to ${target}`, "tier", id, `${target} (server ${id} tier)`];
const mkOpt = ([id, label, description, kind = "model", tier, maps_to]: OptTuple): ProviderModelOption => ({ id, label, description: description ?? null, kind, tier: tier ?? null, maps_to: maps_to ?? null });
const mkPreset = ([provider, label, default_transport, supported_transports, opts, efforts, default_model, default_effort]: PresetTuple): ProviderModelPreset =>
  ({ provider, label, default_transport, supported_transports, models: opts.map((o) => o[0]), model_options: opts.map(mkOpt), efforts, default_model, default_effort });

export const DEFAULT_PROVIDER_PRESETS: ProviderModelPreset[] = ([
  ["antigravity", "Antigravity (Subscription / CLI)", "antigravity_conversation", ["antigravity_conversation", "mcp_streamable_http", "mcp_stdio", "antigravity_cli"], [
    agOpt(FALLBACK_ANTIGRAVITY_DEFAULT_MODEL, "Orchestrator (Neon) — Gemini 4 Neon High", "Default Antigravity Orchestrator Gemini 4 Neon High model"),
    agOpt("gemini-4-neon-high", "Gemini 4 Neon (High)", "Concrete Gemini 4 Neon High model", "pro", "pro"),
    agOpt("gemini-4-neon-xhigh", "Gemini 4 Neon (XHigh)", "Concrete Gemini 4 Neon XHigh deep-reasoning model"),
    agOpt("gemini-4-neon-medium", "Gemini 4 Neon (Medium)", "Concrete Gemini 4 Neon Medium model"),
    agOpt("gemini-pro-orchestrator", "Orchestrator (Carbon)", "Antigravity Orchestrator Carbon model"),
    agOpt("gemini-pro-orchestrator-argon", "Orchestrator (Argon)", "Antigravity Orchestrator Argon model"),
    agOpt("gemini-4-hydrogen-high", "Gemini 4 Hydrogen (High)", "Concrete Gemini 4 Hydrogen High model"),
    agOpt("gemini-4-hydrogen-xhigh", "Gemini 4 Hydrogen (XHigh)", "Concrete Gemini 4 Hydrogen XHigh model"),
    agOpt("gemini-4-carbon-high", "Gemini 4 Carbon (High)", "Concrete Gemini 4 Carbon High model"),
    agOpt("gemini-3.8-flash-high", "Gemini 3.8 Flash (High)", "Fast concrete Gemini 3.8 Flash High model", "flash", "flash"),
    agOpt("claude-opus-5-5-high", "Claude Opus 5.5 (High)", "Concrete Claude Opus 5.5 High model on Antigravity"),
    agOpt("claude-sonnet-5-5-high", "Claude Sonnet 5.5 (High)", "Concrete Claude Sonnet 5.5 High model on Antigravity"),
    agTier("pro", "Antigravity Pro Tier (Hydrogen XHigh)", "gemini-4-hydrogen-tiered-xhigh"),
    agTier("flash", "Antigravity Flash Tier (Hydrogen High)", "gemini-4-hydrogen-tiered-high"),
    agTier("flash_lite", "Antigravity Flash Lite Tier (Gemini 3.5 Flash Lite)", "gemini-3.5-flash-lite"),
  ], ALL_EFFORTS, FALLBACK_ANTIGRAVITY_DEFAULT_MODEL, "high"],
  ["codex", "Codex (Subscription CLI / App-Server / API)", "mcp_streamable_http", ["mcp_streamable_http", "mcp_stdio", "codex_app_server", "codex_exec", "codex_api"], [
    ["codex/gpt-6.2-sol", "codex/gpt-6.2-sol", "Recommended Codex model (default)"], ["gpt-6.1-sol", "gpt-6.1-sol", "Codex 6.1 Sol model"],
    ["gpt-5-codex", "gpt-5-codex", "GPT-5 Codex model"], ["o3", "o3", "OpenAI o3 reasoning model"], ["gpt-4.1", "gpt-4.1", "GPT-4.1 general model"],
  ], ALL_EFFORTS, "codex/gpt-6.2-sol", "high"],
  ["gemini", "Gemini API", "gemini_api", ["gemini_api", "mcp_streamable_http"], [
    ["gemini-2.5-pro", "gemini-2.5-pro", "Flagship Gemini 2.5 Pro", "model", "pro"],
    ["gemini-2.5-flash", "gemini-2.5-flash", "Balanced Gemini 2.5 Flash (default)", "model", "flash"],
    ["gemini-2.5-flash-lite", "gemini-2.5-flash-lite", "Lightweight Gemini 2.5 Flash-Lite", "model", "flash_lite"],
  ], ["minimal", "low", "medium", "high", "max"], "gemini-2.5-flash", "medium"],
  ["claude", "Claude / External MCP", "mcp_streamable_http", ["mcp_streamable_http", "mcp_stdio"], [
    ["claude-sonnet-4", "claude-sonnet-4", "Balanced Claude Sonnet 4 (default)"], ["claude-opus-4", "claude-opus-4", "High-capability Claude Opus 4"],
  ], ["low", "medium", "high", "max"], "claude-sonnet-4", "high"],
  ["custom", "Custom MCP Client", "mcp_streamable_http", ["mcp_streamable_http", "mcp_stdio", "in_process"], [], ALL_EFFORTS, "", null],
] as PresetTuple[]).map(mkPreset);

export const readStr = (val: unknown): string | undefined => (typeof val === "string" && val.trim().length > 0 ? val.trim() : undefined);
const firstStr = (obj: Record<string, unknown>, ...keys: string[]) => { for (const k of keys) { const v = readStr(obj[k]); if (v) return v; } return undefined; };
const TIER_ALIASES = new Set(["pro", "flash", "flash_lite"]), VALID_PHASES = new Set<TaskLiveActivity["phase"]>(["decomposing", "executing", "merging", "optimizing"]);
const parsePhase = (v: unknown) => { const s = readStr(v); return s && VALID_PHASES.has(s as TaskLiveActivity["phase"]) ? (s as TaskLiveActivity["phase"]) : undefined; };
const parseStepRole = (v: unknown): TaskLiveActivity["stepRole"] | undefined => { const s = readStr(v); return s === "leaf" || s === "parent_rollup" ? s : undefined; };
const readNum = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? v : undefined);
const readStrArray = (v: unknown) => { if (!Array.isArray(v)) return undefined; const out = v.map((i) => (typeof i === "string" ? i.trim() : "")).filter(Boolean); return out.length ? out : undefined; };
const VALID_REASONING_EFFORTS = new Set<ReasoningEffort>(["minimal", "low", "medium", "high", "xhigh", "max"]);

function readReasoningEffort(val: unknown): ReasoningEffort | undefined {
  const s = readStr(val)?.toLowerCase();
  return s && VALID_REASONING_EFFORTS.has(s as ReasoningEffort) ? (s as ReasoningEffort) : undefined;
}

export function isLiveModelCatalogSource(source?: string | null): boolean {
  const norm = readStr(source)?.toLowerCase();
  if (!norm) return false;
  if (
    norm.includes("fallback") ||
    norm.includes("static") ||
    norm.includes("default") ||
    norm.includes("builtin") ||
    norm.includes("offline") ||
    norm.includes("demo") ||
    norm.includes("unavailable") ||
    norm === "none"
  ) {
    return false;
  }
  return true;
}

function normalizeSingleOption(
  raw: ProviderModelOption,
  fallbackMeta?: ProviderModelOption,
  presetModelsSource?: string | null
): NormalizedModelOption | null {
  const id = readStr(raw.id) ?? readStr(raw.value) ?? readStr(raw.model) ?? fallbackMeta?.id;
  if (!id) return null;

  const isLive = isLiveModelCatalogSource(raw.source) || isLiveModelCatalogSource(presetModelsSource);
  const label = readStr(raw.label) ?? readStr(raw.name) ?? (!isLive ? fallbackMeta?.label : undefined) ?? id;
  const description =
    readStr(raw.description) ??
    readStr(raw.detail) ??
    readStr(raw.note) ??
    (!isLive ? readStr(fallbackMeta?.description) : undefined);
  const tier = readStr(raw.tier) ?? readStr(raw.mapped_tier) ?? readStr(fallbackMeta?.tier);
  const kind = readStr(raw.kind) ?? readStr(fallbackMeta?.kind);
  const mapsTo =
    readStr(raw.maps_to) ??
    readStr(raw.mapped_to) ??
    readStr(raw.resolved_model) ??
    readStr(raw.target_model) ??
    (!isLive || kind === "tier" ? readStr(fallbackMeta?.maps_to) : undefined);
  const defaultEffort = readReasoningEffort(raw.default_effort) ?? readReasoningEffort(fallbackMeta?.default_effort);
  const isDefault =
    typeof raw.is_default === "boolean"
      ? raw.is_default
      : typeof fallbackMeta?.is_default === "boolean"
      ? fallbackMeta.is_default
      : undefined;
  const deprecated =
    typeof raw.deprecated === "boolean"
      ? raw.deprecated
      : typeof fallbackMeta?.deprecated === "boolean"
      ? fallbackMeta.deprecated
      : undefined;
  const source = readStr(raw.source) ?? readStr(fallbackMeta?.source);

  return {
    id,
    label,
    description,
    tier,
    mapsTo,
    kind,
    ...(defaultEffort !== undefined ? { defaultEffort } : {}),
    ...(isDefault !== undefined ? { isDefault } : {}),
    ...(deprecated !== undefined ? { deprecated } : {}),
    ...(source !== undefined ? { source } : {}),
  };
}

export function normalizeModelOptions(preset?: ProviderModelPreset | null): NormalizedModelOption[] {
  if (!preset) return [];
  const isLivePreset = isLiveModelCatalogSource(preset.models_source);
  const fallbackPreset = DEFAULT_PROVIDER_PRESETS.find((p) => p.provider === preset.provider);
  const fallbackById = new Map<string, ProviderModelOption>();
  for (const opt of fallbackPreset?.model_options ?? []) { fallbackById.set(opt.id, opt); }

  const out: NormalizedModelOption[] = [];
  const seen = new Set<string>();

  for (const raw of preset.model_options ?? []) {
    const tentativeId = readStr(raw.id) ?? readStr(raw.value) ?? readStr(raw.model);
    const norm = normalizeSingleOption(raw, tentativeId ? fallbackById.get(tentativeId) : undefined, preset.models_source);
    if (norm && !seen.has(norm.id)) { seen.add(norm.id); out.push(norm); }
  }

  for (const modelId of preset.models ?? []) {
    const id = readStr(modelId);
    if (!id || seen.has(id)) continue;
    seen.add(id);
    const fb = fallbackById.get(id);
    const kind = readStr(fb?.kind);
    const defaultEffort = readReasoningEffort(fb?.default_effort);
    const isDefault = typeof fb?.is_default === "boolean" ? fb.is_default : undefined;
    const deprecated = typeof fb?.deprecated === "boolean" ? fb.deprecated : undefined;
    const source = readStr(fb?.source);
    out.push({
      id,
      label: (!isLivePreset ? readStr(fb?.label) : undefined) ?? id,
      description: !isLivePreset ? readStr(fb?.description) : undefined,
      tier: readStr(fb?.tier),
      mapsTo: !isLivePreset || kind === "tier" ? readStr(fb?.maps_to) : undefined,
      kind,
      ...(defaultEffort !== undefined ? { defaultEffort } : {}),
      ...(isDefault !== undefined ? { isDefault } : {}),
      ...(deprecated !== undefined ? { deprecated } : {}),
      ...(source !== undefined ? { source } : {}),
    });
  }
  return out;
}

function normalizePresetRecord(preset: ProviderModelPreset): ProviderModelPreset {
  const normalized = normalizeModelOptions(preset);
  const orderedModelIds: string[] = [];
  const seenIds = new Set<string>();
  for (const rawId of preset.models ?? []) {
    const id = readStr(rawId);
    if (id && !seenIds.has(id)) {
      seenIds.add(id);
      orderedModelIds.push(id);
    }
  }
  for (const opt of normalized) {
    if (!seenIds.has(opt.id)) {
      seenIds.add(opt.id);
      orderedModelIds.push(opt.id);
    }
  }

  const modelOptions: ProviderModelOption[] = normalized.map((o) => ({
    id: o.id,
    label: o.label,
    description: o.description ?? null,
    tier: o.tier ?? null,
    maps_to: o.mapsTo ?? null,
    kind: o.kind ?? null,
    ...(o.defaultEffort !== undefined ? { default_effort: o.defaultEffort } : {}),
    ...(o.isDefault !== undefined ? { is_default: o.isDefault } : {}),
    ...(o.deprecated !== undefined ? { deprecated: o.deprecated } : {}),
    ...(o.source !== undefined ? { source: o.source } : {}),
  }));

  const defaultModel =
    readStr(preset.default_model) ??
    normalized.find((o) => o.isDefault)?.id ??
    (preset.provider === "custom" ? "" : normalized[0]?.id ?? "");

  return {
    ...preset,
    models: orderedModelIds,
    model_options: modelOptions,
    default_model: defaultModel,
    ...(preset.effort_tier_map !== undefined
      ? { effort_tier_map: preset.effort_tier_map ? { ...preset.effort_tier_map } : preset.effort_tier_map }
      : {}),
    ...(preset.models_source !== undefined ? { models_source: preset.models_source } : {}),
    ...(preset.models_refreshed_at !== undefined ? { models_refreshed_at: preset.models_refreshed_at } : {}),
    ...(preset.models_fingerprint !== undefined ? { models_fingerprint: preset.models_fingerprint } : {}),
  };
}

export function mergeProviderPresets(serverPresets?: ProviderModelPreset[] | null): ProviderModelPreset[] {
  if (!serverPresets?.length) return DEFAULT_PROVIDER_PRESETS;
  const merged: ProviderModelPreset[] = serverPresets.map(normalizePresetRecord);
  const existing = new Set(merged.map((p) => p.provider));
  return [...merged, ...DEFAULT_PROVIDER_PRESETS.filter((fb) => !existing.has(fb.provider))];
}

export function applyAntigravityModelsToPresets(
  presets: ProviderModelPreset[] | null | undefined,
  res: AntigravityModelsResponse
): ProviderModelPreset[] {
  const baseList: ProviderModelPreset[] =
    presets && presets.length > 0 ? [...presets] : [...DEFAULT_PROVIDER_PRESETS];
  const existingProviders = new Set(baseList.map((p) => p.provider));
  for (const fb of DEFAULT_PROVIDER_PRESETS) {
    if (!existingProviders.has(fb.provider)) {
      baseList.push(fb);
    }
  }
  const existingIdx = baseList.findIndex((p) => p.provider === "antigravity");
  const fallbackAg = DEFAULT_PROVIDER_PRESETS.find((p) => p.provider === "antigravity")!;
  const existing = existingIdx >= 0 ? baseList[existingIdx] : fallbackAg;
  const incomingPreset = res.preset && res.preset.provider === "antigravity" ? res.preset : res.preset ?? null;

  const hasResOptions = Array.isArray(res.model_options) && res.model_options.length > 0;
  const hasPresetOptions = Array.isArray(incomingPreset?.model_options) && incomingPreset.model_options.length > 0;
  const hasResModels = Array.isArray(res.models) && res.models.length > 0;
  const hasPresetModels = Array.isArray(incomingPreset?.models) && incomingPreset.models.length > 0;
  const hasIncomingCatalog = hasResOptions || hasPresetOptions || hasResModels || hasPresetModels;

  const rawModelOptions: ProviderModelOption[] = hasResOptions
    ? res.model_options
    : hasPresetOptions
    ? incomingPreset!.model_options!
    : hasIncomingCatalog
    ? []
    : existing.model_options ?? [];

  const rawModels: string[] = hasResModels
    ? res.models
    : hasPresetModels
    ? incomingPreset!.models!
    : hasIncomingCatalog
    ? []
    : existing.models;

  const efforts: ReasoningEffort[] =
    Array.isArray(res.efforts) && res.efforts.length > 0
      ? res.efforts
      : Array.isArray(incomingPreset?.efforts) && incomingPreset.efforts.length > 0
      ? incomingPreset.efforts
      : existing.efforts;

  const modelsSource =
    readStr(res.source) ??
    readStr(incomingPreset?.models_source) ??
    existing.models_source ??
    null;

  const modelsRefreshedAt =
    readStr(res.refreshed_at) ??
    readStr(incomingPreset?.models_refreshed_at) ??
    existing.models_refreshed_at ??
    null;

  const modelsFingerprint =
    res.fingerprint !== undefined
      ? res.fingerprint
      : incomingPreset?.models_fingerprint !== undefined
      ? incomingPreset.models_fingerprint
      : existing.models_fingerprint ?? null;

  const effortTierMap =
    res.effort_tier_map !== undefined
      ? res.effort_tier_map
      : incomingPreset?.effort_tier_map !== undefined
      ? incomingPreset.effort_tier_map
      : existing.effort_tier_map ?? null;

  const defaultEffort =
    res.default_effort !== undefined
      ? res.default_effort
      : incomingPreset?.default_effort !== undefined
      ? incomingPreset.default_effort
      : existing.default_effort ?? null;

  const candidate: ProviderModelPreset = {
    provider: "antigravity",
    label: readStr(incomingPreset?.label) ?? existing.label,
    default_transport: incomingPreset?.default_transport ?? existing.default_transport,
    supported_transports:
      Array.isArray(incomingPreset?.supported_transports) && incomingPreset.supported_transports.length > 0
        ? [...incomingPreset.supported_transports]
        : [...existing.supported_transports],
    models: rawModels,
    model_options: rawModelOptions,
    efforts: [...efforts],
    effort_tier_map: effortTierMap ? { ...effortTierMap } : effortTierMap,
    default_model:
      readStr(res.default_model) ??
      readStr(incomingPreset?.default_model) ??
      (hasIncomingCatalog ? "" : existing.default_model),
    default_effort: defaultEffort,
    models_source: modelsSource,
    models_refreshed_at: modelsRefreshedAt,
    models_fingerprint: modelsFingerprint,
  };

  const normalizedAg = normalizePresetRecord(candidate);
  if (existingIdx >= 0) {
    return baseList.map((item, idx) => (idx === existingIdx ? normalizedAg : item));
  }
  return [normalizedAg, ...baseList];
}

export function getAntigravityDefaultModel(
  presetsOrPreset?: ProviderModelPreset[] | ProviderModelPreset | null
): string {
  const preset = Array.isArray(presetsOrPreset)
    ? findProviderPreset(presetsOrPreset, "antigravity")
    : presetsOrPreset && presetsOrPreset.provider === "antigravity"
    ? presetsOrPreset
    : undefined;
  if (!preset) return FALLBACK_ANTIGRAVITY_DEFAULT_MODEL;
  const explicit = readStr(preset.default_model);
  if (explicit) return explicit;
  const normalized = normalizeModelOptions(preset);
  return (
    normalized.find((o) => o.isDefault)?.id ??
    normalized[0]?.id ??
    FALLBACK_ANTIGRAVITY_DEFAULT_MODEL
  );
}

export function buildAntigravityTierGuide(
  preset?: ProviderModelPreset | null
): AntigravityDefaultAndTierGuide {
  const agPreset = preset && preset.provider === "antigravity" ? preset : undefined;
  const defaultModel = getAntigravityDefaultModel(agPreset);
  const normalizedOptions = agPreset ? normalizeModelOptions(agPreset) : [];
  const optionById = new Map(normalizedOptions.map((o) => [o.id, o]));
  const fallbackOption = DEFAULT_PROVIDER_PRESETS.find((p) => p.provider === "antigravity")?.model_options?.find(
    (o) => o.id === defaultModel
  );
  const defaultLabel =
    optionById.get(defaultModel)?.label ??
    (!isLiveModelCatalogSource(agPreset?.models_source) ? readStr(fallbackOption?.label) : undefined) ??
    defaultModel;

  const tiers: AntigravityTierMappingItem[] = ANTIGRAVITY_TIER_GUIDE.map((item) => {
    const liveTierOpt = optionById.get(item.tier);
    const mapsTo = liveTierOpt?.mapsTo ?? item.mapsTo;
    if (item.tier === "pro" && defaultModel !== FALLBACK_ANTIGRAVITY_DEFAULT_MODEL) {
      return {
        ...item,
        mapsTo,
        effortHintZh: `服务端 Pro 档（推荐使用具体默认 ID ${defaultModel}）`,
        effortHintEn: `Server Pro tier (prefer concrete default ${defaultModel})`,
      };
    }
    return { ...item, mapsTo };
  });

  return { defaultModel, defaultLabel, tiers };
}

export const findProviderPreset = (presets: ProviderModelPreset[], provider?: AgentProvider | "" | null) => (provider ? presets.find((p) => p.provider === provider) : undefined);

export function findModelOption(presets: ProviderModelPreset[], provider: AgentProvider | "" | null | undefined, modelId: string | null | undefined): NormalizedModelOption | undefined {
  const id = readStr(modelId);
  if (!id) return undefined;
  for (const p of provider ? presets.filter((x) => x.provider === provider) : presets) { const m = normalizeModelOptions(p).find((o) => o.id === id); if (m) return m; }
  return undefined;
}

type AgParsed = { conversationId?: string; requestedModel?: string; effectiveModel?: string; actualModel?: string; fallbackFrom?: string; fallbackUsed?: boolean; runState?: ConversationRunState };
const AG_PATTERNS: Array<[RegExp, (m: RegExpMatchArray) => AgParsed]> = [
  [/Started Antigravity conversation\s+([0-9a-zA-Z_-]+)\s+with model\s+(\S+)\s+\(fallback from\s+([^\s;)]+)\s+via tier\s+([^\s;)]+);\s*resolved\s+([^)]+)\)/i, (m) => ({ conversationId: m[1], effectiveModel: m[4], actualModel: m[5].trim(), fallbackFrom: m[3], requestedModel: m[3], fallbackUsed: true })],
  [/Started Antigravity conversation\s+([0-9a-zA-Z_-]+)\s+with model\s+(\S+)\s+\(fallback from\s+([^)]+)\)/i, (m) => ({ conversationId: m[1], effectiveModel: m[2], fallbackFrom: m[3].trim(), requestedModel: m[3].trim(), fallbackUsed: true })],
  [/Started Antigravity conversation\s+([0-9a-zA-Z_-]+)\s+with model\s+(\S+)\s+\(requested\s+([^\s;)]+);\s*resolved\s+([^)]+)\)/i, (m) => ({ conversationId: m[1], effectiveModel: m[2], requestedModel: m[3], actualModel: m[4].trim() })],
  [/Started Antigravity conversation\s+([0-9a-zA-Z_-]+)\s+with model\s+(\S+)/i, (m) => ({ conversationId: m[1], effectiveModel: m[2] })],
  [/Antigravity conversation\s+([0-9a-zA-Z_-]+)\s+resolved model\s+(\S+)\s+\(requested\s+([^)]+)\)/i, (m) => ({ conversationId: m[1], actualModel: m[2], effectiveModel: m[2], requestedModel: m[3].trim() })],
  [/Antigravity conversation\s+([0-9a-zA-Z_-]+)\s+\(([^)]+)\)\s+is running/i, (m) => ({ conversationId: m[1], effectiveModel: m[2].trim(), runState: "RUN_STATE_RUNNING" })],
];

export function parseAntigravityProgressMessage(msg: string): AgParsed {
  for (const [re, map] of AG_PATTERNS) { const m = msg.match(re); if (m) return map(m); }
  const g = msg.match(/(?:Started Antigravity conversation|Antigravity conversation)\s+([0-9a-fA-F-]{8,})/);
  return { conversationId: g?.[1], runState: msg.includes("is running") ? "RUN_STATE_RUNNING" : undefined };
}

export function extractModelTelemetryFromEvent(ev: AuditEvent): ExtractedModelTelemetry {
  const p = (ev.payload ?? {}) as Record<string, unknown>, payloadModel = readStr(p.model);
  let conversationId = readStr(p.conversation_id) ?? readStr(p.single_window_conversation_id);
  let requestedModel = firstStr(p, "configured_model", "requested_model", "dispatched_model");
  let effectiveModel = readStr(p.effective_model), actualModel = firstStr(p, "actual_model", "resolved_model");
  let fallbackFrom = readStr(p.fallback_from), fallbackUsed = p.fallback_used === true || Boolean(fallbackFrom);
  let fallbackReason = readStr(p.fallback_reason) ?? (fallbackUsed && readStr(p.fallback_tier) ? `Fallback tier: ${readStr(p.fallback_tier)}` : undefined);
  let progressRunState: ConversationRunState | undefined;

  if (ev.event_type === "task.decompose_dispatched" || ev.event_type === "orchestrator.step_dispatched") requestedModel ??= payloadModel;
  else if (ev.event_type === "orchestrator.awaiting_mcp_agent") { fallbackReason ??= readStr(p.reason); if (fallbackReason) fallbackUsed = true; }
  else if (ev.event_type === "task.progress") {
    const parsed = readStr(p.message) ? parseAntigravityProgressMessage(readStr(p.message)!) : null;
    if (parsed) {
      conversationId ??= parsed.conversationId; requestedModel ??= parsed.requestedModel; actualModel ??= parsed.actualModel;
      effectiveModel ??= parsed.effectiveModel; fallbackFrom ??= parsed.fallbackFrom;
      if (parsed.fallbackUsed) fallbackUsed = true; if (parsed.runState) progressRunState = parsed.runState;
    }
    if (!effectiveModel && !actualModel && payloadModel) effectiveModel = payloadModel;
  } else if (!effectiveModel && !actualModel && payloadModel) effectiveModel = payloadModel;

  if (fallbackFrom) fallbackUsed = true;
  if (fallbackUsed && !fallbackFrom && requestedModel) fallbackFrom = requestedModel;
  return { provider: readStr(p.provider), transport: readStr(p.transport), conversationId, requestedModel, effectiveModel, actualModel, displayModel: actualModel ?? effectiveModel ?? requestedModel ?? payloadModel, fallbackUsed: fallbackUsed || undefined, fallbackFrom, fallbackReason, progressRunState };
}

export function mergeTelemetryFields(prev: ModelTelemetryFields | undefined, tel: ExtractedModelTelemetry): ModelTelemetryFields {
  const requestedModel = tel.requestedModel ?? prev?.requestedModel;
  let effectiveModel = tel.effectiveModel ?? prev?.effectiveModel, actualModel = tel.actualModel ?? prev?.actualModel;
  if (!tel.actualModel && tel.effectiveModel && prev?.effectiveModel && TIER_ALIASES.has(prev.effectiveModel) && !TIER_ALIASES.has(tel.effectiveModel)) { effectiveModel = prev.effectiveModel; actualModel = tel.effectiveModel; }
  const fallbackFrom = tel.fallbackFrom ?? prev?.fallbackFrom;
  return { provider: tel.provider ?? prev?.provider, transport: tel.transport ?? prev?.transport, requestedModel, effectiveModel, actualModel, model: actualModel ?? effectiveModel ?? prev?.model ?? requestedModel, fallbackUsed: Boolean(tel.fallbackUsed || prev?.fallbackUsed || fallbackFrom) || undefined, fallbackFrom, fallbackReason: tel.fallbackReason ?? prev?.fallbackReason, conversationId: tel.conversationId ?? prev?.conversationId };
}

export function applyAuditEventToActivity(prev: TaskLiveActivity | undefined, ev: AuditEvent, options?: ActivityEventOptions): TaskLiveActivity | undefined {
  const taskId = options?.targetTaskId ?? ev.task_id;
  if (!taskId) return prev;
  const p = (ev.payload ?? {}) as Record<string, unknown>, tel = extractModelTelemetryFromEvent(ev);
  const runId = readStr(ev.run_id) ?? prev?.runId, isParent = Boolean(options?.isParentTask), defPhase = (): TaskLiveActivity["phase"] => prev?.phase ?? (isParent ? "optimizing" : "executing");
  const carryShared = (b?: TaskLiveActivity) => {
    const singleWinConvId = readStr(p.single_window_conversation_id) ?? b?.singleWindowConversationId;
    const singleWinMode = p.execution_mode === "sequential_single_window" ? true : p.execution_mode === "parallel" ? false : Boolean(singleWinConvId) || b?.singleWindowMode;
    return {
      sharedConversation: typeof p.shared_conversation === "boolean" ? p.shared_conversation : singleWinMode ? true : b?.sharedConversation,
      sharedParentTaskId: readStr(p.shared_parent_task_id) ?? b?.sharedParentTaskId,
      sharedSiblingCount: typeof p.shared_sibling_count === "number" ? p.shared_sibling_count : b?.sharedSiblingCount,
      inheritedFromParent: typeof p.inherited_from_parent === "boolean" ? p.inherited_from_parent : b?.inheritedFromParent,
      singleWindowMode: singleWinMode || undefined,
      singleWindowConversationId: singleWinConvId,
      dialogueClarificationRounds: b?.dialogueClarificationRounds,
      dialogueIncrementalNotes: b?.dialogueIncrementalNotes,
      dialogueAdjustments: b?.dialogueAdjustments,
      pendingClarificationQuestions: b?.pendingClarificationQuestions,
      pendingClarificationSummary: b?.pendingClarificationSummary,
      pendingClarificationApprovalId: b?.pendingClarificationApprovalId,
      lastDialogueEvent: b?.lastDialogueEvent,
    };
  };
  const baseWith = (phase: TaskLiveActivity["phase"], active: boolean, extra: Partial<TaskLiveActivity> = {}, b = prev): TaskLiveActivity => ({
    taskId, runId, phase, active, stepRole: b?.stepRole, mergeStatus: b?.mergeStatus, mergedChildCount: b?.mergedChildCount, totalChildCount: b?.totalChildCount, activeMergeTaskIds: b?.activeMergeTaskIds, conflictedFiles: b?.conflictedFiles,
    ...mergeTelemetryFields(b, tel), conversationState: b?.conversationState, summary: b?.summary, message: b?.message, createdSubtasks: b?.createdSubtasks, ...carryShared(b), error: b?.error, ...extra, updatedAt: ev.created_at,
  });
  const mergeEvent = (patch: Partial<TaskLiveActivity>, addChild: boolean): TaskLiveActivity => {
    const cid = readStr(p.incoming_task_id) ?? readStr(ev.task_id), prevIds = prev?.activeMergeTaskIds ?? [];
    const activeIds = addChild ? (cid && !prevIds.includes(cid) ? [...prevIds, cid] : [...prevIds]) : prevIds.filter((id) => id !== cid);
    return { ...prev, taskId, runId, phase: "merging", active: false, stepRole: isParent ? "parent_rollup" : prev?.stepRole, mergedChildCount: readNum(p.merged_child_count) ?? prev?.mergedChildCount, totalChildCount: readNum(p.total_child_count) ?? prev?.totalChildCount ?? options?.fallbackTotalChildCount, activeMergeTaskIds: activeIds.length ? activeIds : undefined, error: undefined, ...patch, updatedAt: ev.created_at };
  };
  const finishMerge = (out: TaskLiveActivity, keepFiles = false): TaskLiveActivity => {
    const still = Boolean(out.activeMergeTaskIds?.length);
    return { ...out, active: still, mergeStatus: still ? "merging" : "merged", ...(keepFiles ? { conflictedFiles: still ? prev?.conflictedFiles : undefined } : {}), conversationState: still ? "RUN_STATE_RUNNING" : "RUN_STATE_IDLE" };
  };
  const dispatchBase = () => ({ provider: tel.provider ?? prev?.provider, transport: tel.transport ?? prev?.transport, model: tel.displayModel ?? tel.requestedModel, requestedModel: tel.requestedModel, effectiveModel: tel.effectiveModel, actualModel: tel.actualModel, fallbackUsed: tel.fallbackUsed ?? false, fallbackFrom: tel.fallbackFrom, fallbackReason: tel.fallbackReason, updatedAt: ev.created_at });
  const bPair = () => { const b = readStr(p.branch), tb = readStr(p.target_branch); return b && tb ? `${b} -> ${tb}` : null; };

  switch (ev.event_type) {
    case "task.decompose_dispatched": return { taskId, runId, phase: "decomposing", active: true, ...dispatchBase(), conversationState: "starting" };
    case "orchestrator.step_dispatched": {
      const ep = parsePhase(p.phase), er = parseStepRole(p.step_role), stepRole: TaskLiveActivity["stepRole"] = er ?? (ep === "optimizing" || isParent ? "parent_rollup" : "leaf");
      const phase: TaskLiveActivity["phase"] = ep ?? (stepRole === "parent_rollup" ? "optimizing" : "executing"), same = prev?.phase === phase && (!ev.run_id || prev.runId === ev.run_id);
      const singleWinConvId = readStr(p.single_window_conversation_id) ?? (p.execution_mode === "sequential_single_window" ? tel.conversationId ?? prev?.singleWindowConversationId : undefined);
      const sharedMeta = carryShared(same ? prev : {
        ...(prev ?? { taskId, phase, active: true }),
        sharedConversation: undefined, sharedParentTaskId: undefined, sharedSiblingCount: undefined, inheritedFromParent: undefined,
      });
      return {
        taskId, runId, phase, active: true, stepRole, mergeStatus: prev?.mergeStatus === "merged" ? "merged" : undefined, mergedChildCount: prev?.mergedChildCount,
        totalChildCount: prev?.totalChildCount ?? (Array.isArray(p.child_task_ids) && p.child_task_ids.length ? p.child_task_ids.length : options?.fallbackTotalChildCount),
        ...dispatchBase(),
        conversationId: tel.conversationId ?? singleWinConvId ?? (same ? prev?.conversationId : undefined),
        conversationState: "starting", summary: same ? prev?.summary : undefined, createdSubtasks: prev?.createdSubtasks,
        ...sharedMeta,
      };
    }
    case "orchestrator.awaiting_mcp_agent": return baseWith(defPhase(), false, { message: tel.fallbackReason ?? prev?.message });
    case "task.conversation_state": {
      const phase = parsePhase(p.phase) ?? defPhase(), rs = (readStr(p.run_state) ?? prev?.conversationState ?? "starting") as ConversationRunState;
      return baseWith(phase, rs === "starting" || rs === "RUN_STATE_RUNNING", { stepRole: parseStepRole(p.step_role) ?? prev?.stepRole ?? (phase === "optimizing" ? "parent_rollup" : undefined), conversationState: rs, summary: readStr(p.summary) ?? prev?.summary, error: rs === "RUN_STATE_CANCELLING" || rs === "failed" ? prev?.error : undefined });
    }
    case "task.progress": return baseWith(defPhase(), tel.progressRunState === "RUN_STATE_RUNNING" ? true : prev?.active ?? false, { conversationState: tel.progressRunState ?? prev?.conversationState, message: readStr(p.message) ?? prev?.message });
    case "task.decompose_completed": return baseWith("decomposing", false, { conversationState: "RUN_STATE_IDLE", summary: readStr(p.summary) ?? prev?.summary, createdSubtasks: typeof p.created_count === "number" ? p.created_count : prev?.createdSubtasks, error: undefined });
    case "task.decompose_failed": return baseWith("decomposing", false, { conversationState: "failed", error: readStr(p.error) ?? prev?.error });
    case "task.claimed": case "run.step_started": {
      const ep = parsePhase(p.phase), er = parseStepRole(p.step_role), isRollup = ep === "optimizing" || er === "parent_rollup" || prev?.phase === "optimizing" || isParent;
      return baseWith(ep ?? (isRollup ? "optimizing" : "executing"), true, { stepRole: er ?? (isRollup ? "parent_rollup" : prev?.stepRole ?? "leaf"), activeMergeTaskIds: undefined, conflictedFiles: undefined, conversationState: prev?.conversationState === "RUN_STATE_RUNNING" ? "RUN_STATE_RUNNING" : "starting", error: undefined });
    }
    case "worktree.merge_started": return mergeEvent({ active: true, mergeStatus: "merging", conflictedFiles: undefined, conversationState: "RUN_STATE_RUNNING", message: bPair() ? `Merging ${bPair()}` : "Merging worktree branch" }, true);
    case "worktree.merge_conflict": { const files = readStrArray(p.conflicted_files) ?? prev?.conflictedFiles; return mergeEvent({ active: true, mergeStatus: "conflict_resolving", conflictedFiles: files, conversationState: "RUN_STATE_RUNNING", message: files?.length ? `Resolving merge conflict: ${files.join(", ")}` : "Resolving worktree merge conflict" }, true); }
    case "worktree.conflict_party_responded": { const s = readStr(p.summary); return mergeEvent({ active: true, mergeStatus: "conflict_resolving", conflictedFiles: prev?.conflictedFiles, conversationState: "RUN_STATE_RUNNING", summary: s ?? prev?.summary, message: s ?? prev?.message ?? "Conflict party responded" }, true); }
    case "worktree.merge_conflict_resolved": { const s = readStr(p.summary) ?? "Merge conflict resolved"; return finishMerge(mergeEvent({ conflictedFiles: undefined, summary: s, message: s }, false)); }
    case "worktree.merged": { const pm = readNum(p.merged_child_count); return finishMerge(mergeEvent({ mergedChildCount: pm !== undefined ? pm : isParent ? (prev?.mergedChildCount ?? 0) + 1 : prev?.mergedChildCount, message: bPair() ? `Merged ${bPair()}` : "Worktree branch merged" }, false), true); }
    case "worktree.merge_conflict_escalated": case "worktree.merge_failed": {
      const isEsc = ev.event_type === "worktree.merge_conflict_escalated", errMsg = readStr(p.error) ?? (isEsc ? "Merge conflict escalated for human intervention" : "Worktree merge failed");
      return mergeEvent({ mergeStatus: isEsc ? "escalated" : "failed", conflictedFiles: isEsc ? (readStrArray(p.conflicted_files) ?? prev?.conflictedFiles) : prev?.conflictedFiles, conversationState: "failed", message: errMsg, error: errMsg }, false);
    }
    case "task.updated": {
      const ns = readStr(p.status);
      if (!prev || !ns) return prev;
      if (ns === "failed") return { ...prev, active: false, conversationState: "failed", updatedAt: ev.created_at };
      const isExec = prev.phase === "executing" || prev.phase === "optimizing", hasErr = prev.conversationState === "failed" || Boolean(prev.error);
      if (ns === "ready" || ns === "backlog") return isExec || hasErr ? { ...prev, active: false, conversationState: "RUN_STATE_IDLE", error: undefined, updatedAt: ev.created_at } : prev;
      return (ns === "done" || ns === "in_review" || ns === "blocked" || ns === "cancelled") && ((prev.active && (isExec || ((prev.phase === "decomposing" || prev.phase === "merging") && (ns === "done" || ns === "cancelled")))) || hasErr)
        ? { ...prev, active: false, conversationState: ns === "cancelled" ? "RUN_STATE_CANCELLING" : "RUN_STATE_IDLE", error: undefined, updatedAt: ev.created_at } : prev;
    }
    case "approval.resolved": {
      if (!prev) return prev;
      const clearPending =
        prev.pendingClarificationApprovalId && readStr(p.approval_id) && prev.pendingClarificationApprovalId !== readStr(p.approval_id)
          ? {}
          : { pendingClarificationQuestions: undefined, pendingClarificationSummary: undefined, pendingClarificationApprovalId: undefined };
      if (((prev.phase === "executing" || prev.phase === "optimizing") && prev.active) || ((readStr(p.status) === "approved" || p.action === "continue_with_supplement") && (prev.conversationState === "failed" || Boolean(prev.error)))) {
        return { ...prev, ...clearPending, active: false, conversationState: "RUN_STATE_IDLE", error: undefined, updatedAt: ev.created_at };
      }
      if (prev.pendingClarificationQuestions?.length || prev.pendingClarificationSummary) {
        return { ...prev, ...clearPending, updatedAt: ev.created_at };
      }
      return prev;
    }
    case "dialogue.triage_evaluated": {
      const dlg = parseDialogueEventSummary(ev);
      if (!dlg) return prev;
      const convId = dlg.conversation_id ?? prev?.singleWindowConversationId ?? prev?.conversationId;
      const msg = dlg.reason ?? dlg.summary ?? (dlg.action ? `Dialogue triage: ${dlg.action}` : "Dialogue triage evaluated");
      return baseWith(defPhase(), prev?.active ?? false, {
        conversationId: convId, singleWindowMode: true, singleWindowConversationId: convId, sharedConversation: true, message: msg, lastDialogueEvent: dlg,
      });
    }
    case "dialogue.clarification_replied": {
      const dlg = parseDialogueEventSummary(ev);
      if (!dlg) return prev;
      const convId = dlg.conversation_id ?? prev?.singleWindowConversationId ?? prev?.conversationId;
      const nextRounds = typeof dlg.clarification_round === "number" ? Math.max(dlg.clarification_round, prev?.dialogueClarificationRounds ?? 0) : (prev?.dialogueClarificationRounds ?? 0) + 1;
      const msg = dlg.reply ?? dlg.summary ?? dlg.reason ?? "Clarification replied in shared window";
      return baseWith(defPhase(), prev?.active ?? false, {
        conversationId: convId, singleWindowMode: true, singleWindowConversationId: convId, sharedConversation: true,
        dialogueClarificationRounds: nextRounds, pendingClarificationQuestions: undefined, pendingClarificationSummary: undefined, pendingClarificationApprovalId: undefined,
        message: msg, lastDialogueEvent: dlg,
      });
    }
    case "dialogue.context_appended": {
      const dlg = parseDialogueEventSummary(ev);
      if (!dlg) return prev;
      const convId = dlg.conversation_id ?? prev?.singleWindowConversationId ?? prev?.conversationId;
      const incomingNote = parseDialogueEventNotes(ev, dlg, dlg.target_task_id, convId ?? null);
      const summaryText = incomingNote.map((n) => n.content).join("; ");
      const mergedNotes = mergeIncrementalDialogueNotes(prev?.dialogueIncrementalNotes, incomingNote);
      return baseWith(defPhase(), prev?.active ?? false, {
        conversationId: convId, singleWindowMode: true, singleWindowConversationId: convId, sharedConversation: true,
        dialogueIncrementalNotes: mergedNotes.length > 0 ? mergedNotes : prev?.dialogueIncrementalNotes, message: summaryText || dlg.reason || prev?.message, lastDialogueEvent: dlg,
      });
    }
    case "dialogue.task_adjusted": {
      const dlg = parseDialogueEventSummary(ev);
      if (!dlg) return prev;
      const convId = dlg.conversation_id ?? prev?.singleWindowConversationId ?? prev?.conversationId;
      const rec: DialogueAdjustmentRecord = {
        id: ev.id, source_task_id: dlg.source_task_id, source_task_title: readStr(p.source_task_title) ?? null, target_task_id: dlg.target_task_id, conversation_id: convId ?? null,
        previous_title: readStr(p.previous_title) ?? readStr(p.original_title) ?? null, adjusted_title: readStr(p.adjusted_title) ?? readStr(p.new_title) ?? null,
        previous_description: dlg.previous_description, adjusted_description: dlg.adjusted_description, original_description: dlg.previous_description, new_description: dlg.adjusted_description,
        reason: dlg.reason, rationale: dlg.reason, summary: dlg.summary, adjusted_fields: readStrArray(p.adjusted_fields), created_at: ev.created_at, actor: ev.actor,
      };
      const mergedAdj = mergeDialogueAdjustments(prev?.dialogueAdjustments, [rec]);
      return baseWith(defPhase(), prev?.active ?? false, {
        conversationId: convId, singleWindowMode: true, singleWindowConversationId: convId, sharedConversation: true,
        dialogueAdjustments: mergedAdj, message: dlg.reason ?? dlg.summary ?? "Task content adjusted from upstream dialogue", lastDialogueEvent: dlg,
      });
    }
    case "dialogue.escalated": {
      const dlg = parseDialogueEventSummary(ev);
      if (!dlg) return prev;
      const convId = dlg.conversation_id ?? prev?.singleWindowConversationId ?? prev?.conversationId;
      const summary = dlg.summary ?? dlg.reason ?? "Escalated for human clarification";
      return baseWith(defPhase(), false, {
        conversationId: convId, singleWindowMode: true, singleWindowConversationId: convId, sharedConversation: true, conversationState: "RUN_STATE_IDLE",
        pendingClarificationQuestions: dlg.questions && dlg.questions.length > 0 ? dlg.questions : prev?.pendingClarificationQuestions,
        pendingClarificationSummary: summary, pendingClarificationApprovalId: dlg.approval_id ?? prev?.pendingClarificationApprovalId, message: summary, lastDialogueEvent: dlg,
      });
    }
    case "run.step_recovered": case "run.step_stalled":
      return prev ? { ...prev, phase: prev.phase === "optimizing" ? "optimizing" : "executing", active: false, ...mergeTelemetryFields(prev, tel), conversationState: "RUN_STATE_IDLE", message: readStr(p.reason) ?? prev.message, error: undefined, updatedAt: ev.created_at } : prev;
    case "task.handoff": case "task.completed": case "run.step_completed": case "task.released": case "task.failed": {
      const merged = mergeTelemetryFields(prev, tel);
      if (!prev && !merged.model && !merged.fallbackUsed) return prev;
      return baseWith(defPhase(), false, ev.event_type === "task.failed"
        ? { conversationState: "failed", error: firstStr(p, "reason", "error") ?? prev?.error }
        : { conversationState: "RUN_STATE_IDLE", summary: firstStr(p, "summary", "handoff_summary") ?? prev?.summary, message: readStr(p.reason) ?? prev?.message, error: undefined });
    }
    default: return prev;
  }
}

export function resolveModelDisplay(input: { actualModel?: string | null; effectiveModel?: string | null; requestedModel?: string | null; model?: string | null; fallbackUsed?: boolean; fallbackFrom?: string | null; fallbackReason?: string | null; }): ModelDisplayInfo {
  const actualModel = readStr(input.actualModel), effectiveModel = readStr(input.effectiveModel), requestedModel = readStr(input.requestedModel);
  const model = readStr(input.model), fallbackFrom = readStr(input.fallbackFrom), fallbackReason = readStr(input.fallbackReason);
  return { primaryModel: actualModel ?? effectiveModel ?? model ?? requestedModel, requestedModel, effectiveModel, actualModel, fallbackUsed: Boolean(input.fallbackUsed || fallbackFrom), fallbackFrom, fallbackReason };
}
