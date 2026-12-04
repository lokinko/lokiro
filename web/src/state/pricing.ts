import type { DashboardSettings } from "../types";

export const DASHBOARD_SETTINGS_STORAGE_KEY = "lokiro-dashboard-settings";
export const DEFAULT_DASHBOARD_SETTINGS: DashboardSettings = {
  currency: "CNY",
  usdToCny: 7.25,
  customBudget: null,
  autoRefresh: true,
};

export function loadDashboardSettings(): DashboardSettings {
  try {
    const raw = window.localStorage.getItem(DASHBOARD_SETTINGS_STORAGE_KEY);
    if (!raw) return DEFAULT_DASHBOARD_SETTINGS;
    const p = JSON.parse(raw) as Partial<DashboardSettings>;
    return {
      currency: p.currency === "USD" ? "USD" : "CNY",
      usdToCny: typeof p.usdToCny === "number" && p.usdToCny > 0 ? p.usdToCny : 7.25,
      customBudget: typeof p.customBudget === "number" && p.customBudget > 0 ? Math.round(p.customBudget) : null,
      autoRefresh: typeof p.autoRefresh === "boolean" ? p.autoRefresh : true,
    };
  } catch {
    return DEFAULT_DASHBOARD_SETTINGS;
  }
}

export function saveDashboardSettings(settings: DashboardSettings): void {
  try {
    window.localStorage.setItem(DASHBOARD_SETTINGS_STORAGE_KEY, JSON.stringify(settings));
  } catch {
    // Ignore storage quota / privacy mode errors
  }
}

export interface ModelPricingTier {
  id: string;
  inputPer1M: number;
  cacheReadPer1M: number;
  cacheWritePer1M: number;
  outputPer1M: number;
}

const PRICING_RULES: ReadonlyArray<readonly [(m: string) => boolean, ModelPricingTier]> = [
  [(m) => (m.includes("claude") && m.includes("opus")) || m.includes("opus-4") || m.includes("opus-5"), { id: "claude-opus", inputPer1M: 15.0, cacheReadPer1M: 1.5, cacheWritePer1M: 18.75, outputPer1M: 75.0 }],
  [(m) => (m.includes("claude") && m.includes("sonnet")) || m.includes("sonnet-"), { id: "claude-sonnet", inputPer1M: 3.0, cacheReadPer1M: 0.3, cacheWritePer1M: 3.75, outputPer1M: 15.0 }],
  [(m) => m.includes("haiku"), { id: "claude-haiku", inputPer1M: 0.8, cacheReadPer1M: 0.08, cacheWritePer1M: 1.0, outputPer1M: 4.0 }],
  [(m) => m.includes("neon") || (m.includes("gemini") && m.includes("pro")), { id: "gemini-4-neon", inputPer1M: 1.25, cacheReadPer1M: 0.125, cacheWritePer1M: 1.5625, outputPer1M: 10.0 }],
  [(m) => m.includes("carbon"), { id: "gemini-4-carbon", inputPer1M: 0.6, cacheReadPer1M: 0.06, cacheWritePer1M: 0.75, outputPer1M: 5.0 }],
  [(m) => m.includes("argon"), { id: "gemini-4-argon", inputPer1M: 0.25, cacheReadPer1M: 0.025, cacheWritePer1M: 0.3125, outputPer1M: 2.0 }],
  [(m) => m.includes("hydrogen"), { id: "gemini-4-hydrogen", inputPer1M: 2.0, cacheReadPer1M: 0.2, cacheWritePer1M: 2.5, outputPer1M: 12.0 }],
  [(m) => (m.includes("gemini") && m.includes("flash")) || m.includes("gemini-3") || m.includes("gemini-2.5") || m === "flash" || m === "flash_lite", { id: "gemini-flash", inputPer1M: 0.3, cacheReadPer1M: 0.03, cacheWritePer1M: 0.375, outputPer1M: 2.5 }],
  [(m) => m === "pro", { id: "gemini-4-neon", inputPer1M: 1.25, cacheReadPer1M: 0.125, cacheWritePer1M: 1.5625, outputPer1M: 10.0 }],
  [(m) => m.includes("gpt-oss"), { id: "gpt-oss", inputPer1M: 0.2, cacheReadPer1M: 0.05, cacheWritePer1M: 0.2, outputPer1M: 0.8 }],
  [(m) => m.includes("gpt-4.1"), { id: "gpt-4.1", inputPer1M: 2.0, cacheReadPer1M: 0.5, cacheWritePer1M: 2.0, outputPer1M: 8.0 }],
  [(m) => m.includes("codex") || m.includes("gpt-6") || m.includes("gpt-5"), { id: "gpt-6-codex", inputPer1M: 2.5, cacheReadPer1M: 0.25, cacheWritePer1M: 2.5, outputPer1M: 15.0 }],
  [(m) => m.includes("gpt-4"), { id: "gpt-4o", inputPer1M: 2.5, cacheReadPer1M: 1.25, cacheWritePer1M: 2.5, outputPer1M: 10.0 }],
  [(m) => m.startsWith("o1") || m.startsWith("o3") || m.startsWith("o4"), { id: "openai-reasoning", inputPer1M: 1.1, cacheReadPer1M: 0.275, cacheWritePer1M: 1.1, outputPer1M: 4.4 }],
];

export function lookupModelPricing(model: string): ModelPricingTier | null {
  const m = model.trim().toLowerCase();
  if (!m) return null;
  for (const [match, tier] of PRICING_RULES) {
    if (match(m)) return tier;
  }
  return null;
}

export function estimateUsageCost(
  model: string,
  inputTokens: number,
  cacheReadTokens: number,
  cacheWriteTokens: number,
  outputTokens: number
): { costUsd: number | null; savingsUsd: number | null } {
  const tier = lookupModelPricing(model);
  if (!tier) return { costUsd: null, savingsUsd: null };
  const cost =
    (inputTokens * tier.inputPer1M + cacheReadTokens * tier.cacheReadPer1M + cacheWriteTokens * tier.cacheWritePer1M + outputTokens * tier.outputPer1M) / 1_000_000;
  const savings =
    cacheReadTokens > 0 && tier.inputPer1M > tier.cacheReadPer1M
      ? (cacheReadTokens * (tier.inputPer1M - tier.cacheReadPer1M)) / 1_000_000
      : 0;
  return { costUsd: Math.round(cost * 1_000_000) / 1_000_000, savingsUsd: Math.round(savings * 1_000_000) / 1_000_000 };
}

export function defaultContextWindow(model: string): number {
  const m = model.trim().toLowerCase();
  if (/gemini|neon|carbon|argon|hydrogen|gpt-4\.1/.test(m) || m === "pro" || m === "flash" || m === "flash_lite") return 1_000_000;
  if (/codex|gpt-5|gpt-6/.test(m)) return 400_000;
  if (/claude|opus|sonnet|haiku|^o[134]/.test(m)) return 200_000;
  return 128_000;
}
