import { useEffect, useMemo, useRef, useState } from "react";
import { Check, ChevronDown, RefreshCw, Search, Sparkles, X } from "lucide-react";
import { useI18n } from "../../i18n";
import type { AgentProvider, ProviderModelPreset } from "../../types";
import { formatRelativeTime } from "../../utils/diff";
import {
  buildAntigravityTierGuide,
  findModelOption,
  findProviderPreset,
  isLiveModelCatalogSource,
  normalizeModelOptions,
  type NormalizedModelOption,
} from "../../utils/modelPresets";

interface ModelSelectorProps {
  value: string;
  onChange: (nextModel: string) => void;
  presets: ProviderModelPreset[];
  provider?: AgentProvider | "" | null;
  placement?: "top" | "bottom";
  allowEmpty?: boolean;
  emptyLabel?: string;
  placeholder?: string;
  ariaLabel?: string;
  className?: string;
  dropdownClassName?: string;
  onRefreshModels?: (opts?: { silent?: boolean; force?: boolean }) => void | Promise<unknown>;
  refreshingModels?: boolean;
  autoRefreshOnOpen?: boolean;
}

const AG_MODELS = new Set(["gemini-pro-orchestrator-neon", "gemini-4-neon-high", "pro", "flash", "flash_lite"]);

export function ModelSelector({
  value,
  onChange,
  presets,
  provider,
  placement = "bottom",
  allowEmpty = false,
  emptyLabel,
  placeholder,
  ariaLabel,
  className = "",
  dropdownClassName = "w-full min-w-[280px]",
  onRefreshModels,
  refreshingModels = false,
  autoRefreshOnOpen = false,
}: ModelSelectorProps) {
  const { t, locale } = useI18n();
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const containerRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const onRefreshModelsRef = useRef(onRefreshModels);
  onRefreshModelsRef.current = onRefreshModels;

  const activePreset = useMemo(() => findProviderPreset(presets, provider), [presets, provider]);
  const antigravityPreset = useMemo(() => findProviderPreset(presets, "antigravity"), [presets]);
  const showAntigravityFreshness =
    (!provider || provider === "antigravity") && Boolean(antigravityPreset);
  const antigravityIsLive = isLiveModelCatalogSource(antigravityPreset?.models_source);
  const antigravityRefreshedAt = antigravityPreset?.models_refreshed_at ?? null;

  const groupedOptions = useMemo(() => {
    const src = activePreset ? [activePreset] : presets.filter((p) => normalizeModelOptions(p).length > 0);
    return src
      .map((p) => ({
        provider: p.provider,
        label: p.label,
        defaultModel: p.default_model,
        options: normalizeModelOptions(p),
      }))
      .filter((g) => g.options.length > 0);
  }, [activePreset, presets]);
  const allOptions = useMemo(() => groupedOptions.flatMap((g) => g.options), [groupedOptions]);
  const selectedOption = useMemo(() => findModelOption(presets, provider, value), [presets, provider, value]);

  useEffect(() => {
    if (!open) return;
    setQuery("");
    const timer = window.setTimeout(() => searchRef.current?.focus(), 0);
    const onDown = (e: MouseEvent) => { if (containerRef.current && !containerRef.current.contains(e.target as Node)) setOpen(false); };
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); setOpen(false); } };
    document.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey, true);
    return () => { window.clearTimeout(timer); document.removeEventListener("mousedown", onDown); window.removeEventListener("keydown", onKey, true); };
  }, [open]);

  useEffect(() => {
    if (!open || !autoRefreshOnOpen || !showAntigravityFreshness) return;
    void onRefreshModelsRef.current?.({ silent: true });
  }, [open, autoRefreshOnOpen, showAntigravityFreshness]);

  const q = query.trim().toLowerCase();
  const filteredGroups = useMemo(() => {
    if (!q) return groupedOptions;
    return groupedOptions
      .map((g) => ({ ...g, options: g.options.filter((o) => [o.id, o.label, o.description, o.mapsTo, o.tier].some((s) => (s ?? "").toLowerCase().includes(q))) }))
      .filter((g) => g.options.length > 0);
  }, [groupedOptions, q]);

  const exactMatch = useMemo(() => allOptions.some((o) => o.id.toLowerCase() === q), [allOptions, q]);

  if (activePreset && allOptions.length === 0) {
    return (
      <input
        aria-label={ariaLabel}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder={placeholder ?? t("输入任意自定义模型 ID...", "Type any custom model ID...")}
        className={`lk-input font-mono text-[11px] ${className}`}
      />
    );
  }

  const pick = (next: string) => { onChange(next); setOpen(false); };

  const renderRow = (opt: NormalizedModelOption, groupDefaultModel?: string) => {
    const selected = value === opt.id;
    const isDefaultOption = Boolean(opt.isDefault) || (Boolean(groupDefaultModel) && opt.id === groupDefaultModel);
    return (
      <button
        key={opt.id}
        type="button"
        role="option"
        aria-selected={selected}
        onClick={() => pick(opt.id)}
        className={`flex w-full items-start justify-between gap-2 rounded-lg px-2.5 py-2 text-left transition ${selected ? "bg-indigo-500/12 text-indigo-900 dark:bg-indigo-500/20 dark:text-indigo-100" : "text-zinc-800 hover:bg-zinc-100 dark:text-zinc-200 dark:hover:bg-zinc-800/80"}`}
      >
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-1.5">
            <span className="font-mono text-[11px] font-semibold">{opt.id}</span>
            {isDefaultOption && (
              <span className="rounded bg-emerald-500/15 px-1.5 py-0.5 text-[9px] font-medium text-emerald-700 dark:text-emerald-300">
                {t("默认", "Default")}
              </span>
            )}
            {opt.deprecated && (
              <span className="rounded bg-amber-500/15 px-1.5 py-0.5 text-[9px] font-medium text-amber-700 dark:text-amber-300">
                {t("已弃用", "Deprecated")}
              </span>
            )}
            {opt.kind === "tier" ? (
              <span className="rounded bg-indigo-500/15 px-1.5 py-0.5 text-[9px] font-medium text-indigo-700 dark:text-indigo-300">{t("档位", "Tier")}</span>
            ) : opt.tier ? (
              <span className="rounded bg-zinc-100 px-1.5 py-0.5 font-mono text-[9px] text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">{opt.tier}</span>
            ) : null}
            {opt.mapsTo && opt.mapsTo !== opt.id && <span className="truncate font-mono text-[10px] text-emerald-700 dark:text-emerald-400">→ {opt.mapsTo}</span>}
          </div>
          {opt.description && <div className="mt-0.5 text-[10px] leading-snug text-zinc-500 dark:text-zinc-400">{opt.description}</div>}
        </div>
        {selected && <Check className="mt-0.5 h-3.5 w-3.5 shrink-0 text-indigo-500" />}
      </button>
    );
  };

  return (
    <div ref={containerRef} data-model-selector-open={open ? "true" : "false"} className={`relative ${className}`}>
      <button
        type="button"
        role="combobox"
        aria-label={ariaLabel}
        aria-expanded={open}
        aria-haspopup="listbox"
        onClick={() => setOpen((v) => !v)}
        className="lk-input flex items-center justify-between gap-2 text-left hover:border-zinc-300 dark:hover:border-zinc-600"
      >
        <span className="flex min-w-0 flex-1 items-center gap-1.5">
          {value ? (
            <>
              <span className="truncate font-mono text-[11px] font-medium">{value}</span>
              {selectedOption?.mapsTo && selectedOption.mapsTo !== value && <span className="hidden truncate font-mono text-[10px] text-zinc-400 sm:inline">→ {selectedOption.mapsTo}</span>}
            </>
          ) : (
            <span className="truncate text-[11px] text-zinc-400">{placeholder ?? t("选择预设或输入模型...", "Select preset or custom model...")}</span>
          )}
        </span>
        <span className="flex shrink-0 items-center gap-1">
          {allowEmpty && value && (
            <span role="button" tabIndex={-1} aria-label={t("清空模型选择", "Clear model")} onClick={(e) => { e.stopPropagation(); onChange(""); }} className="rounded p-0.5 text-zinc-400 hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200">
              <X className="h-3 w-3" />
            </span>
          )}
          <ChevronDown className={`h-3.5 w-3.5 text-zinc-400 transition-transform ${open ? "rotate-180" : ""}`} />
        </span>
      </button>

      {open && (
        <div role="listbox" className={`lk-panel absolute left-0 z-50 p-1.5 shadow-xl ${placement === "top" ? "bottom-full mb-1.5" : "top-full mt-1.5"} ${dropdownClassName}`}>
          <div className="relative mb-1.5">
            <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3 w-3 -translate-y-1/2 text-zinc-400" />
            <input
              ref={searchRef}
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={(e) => { if (e.key === "Enter" && query.trim()) { e.preventDefault(); pick(query.trim()); } }}
              placeholder={t("搜索模型或输入自定义 ID 后回车...", "Filter models or type custom ID + Enter...")}
              className="lk-input pl-7 font-mono text-[11px]"
            />
          </div>
          <div className="max-h-64 space-y-1 overflow-y-auto pr-0.5">
            {allowEmpty && !q && (
              <button
                type="button"
                role="option"
                aria-selected={value === ""}
                onClick={() => pick("")}
                className={`flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 text-left text-[11px] transition ${value === "" ? "bg-indigo-500/12 font-medium text-indigo-800 dark:bg-indigo-500/20 dark:text-indigo-200" : "text-zinc-500 hover:bg-zinc-100 dark:text-zinc-400 dark:hover:bg-zinc-800"}`}
              >
                <span>{emptyLabel ?? t("默认 / 自动选择", "Default / Auto")}</span>
                {value === "" && <Check className="h-3.5 w-3.5 text-indigo-500" />}
              </button>
            )}
            {query.trim() && !exactMatch && (
              <button type="button" onClick={() => pick(query.trim())} className="flex w-full items-center justify-between rounded-lg border border-dashed border-indigo-400/50 bg-indigo-500/8 px-2.5 py-1.5 text-left text-[11px] text-indigo-700 transition hover:bg-indigo-500/15 dark:text-indigo-300">
                <span>{t("使用自定义模型 ID：", "Use custom model ID:")} <strong className="font-mono">{query.trim()}</strong></span>
              </button>
            )}
            {filteredGroups.length === 0 && !query.trim() && <div className="py-4 text-center text-[11px] text-zinc-400">{t("暂无预设模型", "No preset models")}</div>}
            {filteredGroups.map((g) => (
              <div key={g.provider} className="space-y-0.5">
                {!activePreset && <div className="px-2 pt-1.5 pb-0.5 text-[10px] font-semibold uppercase tracking-wide text-zinc-400">{g.label}</div>}
                {g.options.map((opt) => renderRow(opt, g.defaultModel))}
              </div>
            ))}
          </div>

          {showAntigravityFreshness && (
            <div className="mt-1.5 flex items-center justify-between gap-2 border-t border-zinc-200/70 px-2 pt-1.5 pb-0.5 text-[10px] text-zinc-500 dark:border-zinc-800 dark:text-zinc-400">
              <div className="flex min-w-0 items-center gap-1.5">
                <span
                  title={
                    antigravityPreset?.models_source
                      ? `${t("来源：", "Source: ")}${antigravityPreset.models_source}${antigravityPreset.models_fingerprint ? ` (${antigravityPreset.models_fingerprint.slice(0, 8)})` : ""}`
                      : antigravityIsLive
                      ? t("实时 Antigravity 应用目录", "Live Antigravity app catalog")
                      : t("本地静态回退预设", "Static fallback presets")
                  }
                  className={`inline-flex shrink-0 items-center gap-1 rounded px-1.5 py-0.5 font-medium ${
                    antigravityIsLive
                      ? "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300"
                      : "bg-amber-500/12 text-amber-700 dark:text-amber-300"
                  }`}
                >
                  <span
                    className={`h-1.5 w-1.5 rounded-full ${
                      antigravityIsLive ? "bg-emerald-500" : "bg-amber-500"
                    }`}
                  />
                  {antigravityIsLive ? t("实时", "Live") : t("回退预设", "Fallback")}
                </span>
                <span
                  title={antigravityRefreshedAt ?? undefined}
                  className="truncate text-[10px] text-zinc-400 dark:text-zinc-500"
                >
                  {refreshingModels
                    ? t("刷新中...", "Refreshing...")
                    : antigravityRefreshedAt
                    ? t(
                        `更新于 ${formatRelativeTime(antigravityRefreshedAt, locale)}`,
                        `Updated ${formatRelativeTime(antigravityRefreshedAt, locale)}`
                      )
                    : t("尚未同步", "Not synced")}
                </span>
              </div>
              {onRefreshModels && (
                <button
                  type="button"
                  disabled={Boolean(refreshingModels)}
                  onClick={(e) => {
                    e.stopPropagation();
                    void onRefreshModels({ force: true });
                  }}
                  title={t("从当前 Antigravity 应用刷新模型列表", "Refresh live models from Antigravity app")}
                  className="inline-flex shrink-0 items-center gap-1 rounded-md border border-zinc-200 bg-white px-1.5 py-0.5 text-[10px] font-medium text-zinc-600 transition hover:bg-zinc-50 hover:text-zinc-900 disabled:opacity-50 dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-300 dark:hover:bg-zinc-800"
                >
                  <RefreshCw className={`h-2.5 w-2.5 ${refreshingModels ? "animate-spin" : ""}`} />
                  {t("刷新", "Refresh")}
                </button>
              )}
            </div>
          )}
        </div>
      )}
    </div>
  );
}

interface ModelTierCorrespondenceHintProps {
  provider?: AgentProvider | "" | null;
  selectedModel?: string;
  onSelectModel?: (modelId: string) => void;
  compact?: boolean;
  preset?: ProviderModelPreset | null;
}

export function ModelTierCorrespondenceHint({
  provider,
  selectedModel,
  onSelectModel,
  compact = false,
  preset,
}: ModelTierCorrespondenceHintProps) {
  const { t } = useI18n();
  const guide = useMemo(() => buildAntigravityTierGuide(preset), [preset]);
  const knownAgModels = useMemo(() => {
    const set = new Set<string>(AG_MODELS);
    set.add(guide.defaultModel);
    if (preset?.provider === "antigravity") {
      for (const m of preset.models ?? []) set.add(m);
      for (const o of preset.model_options ?? []) set.add(o.id);
    }
    return set;
  }, [guide.defaultModel, preset]);

  if (provider && provider !== "antigravity") return null;
  if (provider !== "antigravity" && !(selectedModel && knownAgModels.has(selectedModel))) return null;

  const chipCls = (active: boolean) =>
    `inline-flex items-center gap-1 rounded px-1.5 py-0.5 transition ${active ? "bg-indigo-500/20 text-indigo-800 ring-1 ring-indigo-500/40 dark:text-indigo-200" : "bg-white/80 text-zinc-600 hover:bg-indigo-500/10 dark:bg-zinc-900/80 dark:text-zinc-300"}`;

  const showSecondaryDefaultLabel =
    guide.defaultLabel && guide.defaultLabel !== guide.defaultModel;

  return (
    <div className={`rounded-lg border border-indigo-500/20 bg-indigo-500/5 text-[10px] text-zinc-600 dark:text-zinc-300 ${compact ? "px-2 py-1" : "px-2.5 py-2"}`}>
      <div className="flex flex-wrap items-center gap-1.5">
        <span className="inline-flex items-center gap-1 font-medium text-indigo-700 dark:text-indigo-300"><Sparkles className="h-2.5 w-2.5" /> {t("Antigravity 推荐默认：", "Antigravity default:")}</span>
        {onSelectModel ? (
          <button
            type="button"
            onClick={() => onSelectModel(guide.defaultModel)}
            title={t(
              `点击选择 ${guide.defaultLabel} — ${guide.defaultModel}（默认）`,
              `Select ${guide.defaultLabel} — ${guide.defaultModel} (default)`
            )}
            className={chipCls(!selectedModel || selectedModel === guide.defaultModel)}
          >
            <span className="font-mono font-semibold">{guide.defaultModel}</span>
            {showSecondaryDefaultLabel && <span className="opacity-70">({guide.defaultLabel})</span>}
          </button>
        ) : (
          <span className="inline-flex items-center gap-1 rounded bg-indigo-500/15 px-1.5 py-0.5 font-mono font-semibold text-indigo-800 dark:text-indigo-200">
            {guide.defaultModel}
          </span>
        )}
        <span className="text-zinc-400">·</span>
        <span className="text-zinc-500 dark:text-zinc-400">{t("服务端档位：", "Server tiers:")}</span>
        {guide.tiers.map((item) => {
          const active = selectedModel === item.tier;
          const body = (<><span className="font-mono font-semibold">{item.label}</span> <span className="opacity-70">→</span> <span className="font-mono">{item.mapsTo}</span>{!compact && <span className="opacity-65">({t(item.effortHintZh, item.effortHintEn)})</span>}</>);
          return onSelectModel ? (
            <button key={item.tier} type="button" onClick={() => onSelectModel(item.tier)} title={t(`点击选择 ${item.label}（${item.effortHintZh}）`, `Select ${item.label} (${item.effortHintEn})`)} className={chipCls(active)}>{body}</button>
          ) : (
            <span key={item.tier} className={chipCls(active)}>{body}</span>
          );
        })}
      </div>
    </div>
  );
}
