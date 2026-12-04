import { useEffect, useMemo, useRef, useState } from "react";
import { Check, ChevronDown, Search, Sparkles, X } from "lucide-react";
import { useI18n } from "../../i18n";
import type { AgentProvider, ProviderModelPreset } from "../../types";
import { ANTIGRAVITY_TIER_GUIDE, findModelOption, findProviderPreset, normalizeModelOptions, type NormalizedModelOption } from "../../utils/modelPresets";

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
}

const AG_MODELS = new Set(["gemini-pro-orchestrator-neon", "gemini-4-neon-high", "pro", "flash", "flash_lite"]);

export function ModelSelector({
  value, onChange, presets, provider, placement = "bottom", allowEmpty = false, emptyLabel, placeholder, ariaLabel, className = "", dropdownClassName = "w-full min-w-[280px]",
}: ModelSelectorProps) {
  const { t } = useI18n();
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const containerRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);

  const activePreset = useMemo(() => findProviderPreset(presets, provider), [presets, provider]);
  const groupedOptions = useMemo(() => {
    const src = activePreset ? [activePreset] : presets.filter((p) => normalizeModelOptions(p).length > 0);
    return src.map((p) => ({ provider: p.provider, label: p.label, options: normalizeModelOptions(p) })).filter((g) => g.options.length > 0);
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

  const renderRow = (opt: NormalizedModelOption) => {
    const selected = value === opt.id;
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
                {g.options.map(renderRow)}
              </div>
            ))}
          </div>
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
}

export function ModelTierCorrespondenceHint({ provider, selectedModel, onSelectModel, compact = false }: ModelTierCorrespondenceHintProps) {
  const { t } = useI18n();
  if (provider !== "antigravity" && !(selectedModel && AG_MODELS.has(selectedModel))) return null;

  const chipCls = (active: boolean) =>
    `inline-flex items-center gap-1 rounded px-1.5 py-0.5 transition ${active ? "bg-indigo-500/20 text-indigo-800 ring-1 ring-indigo-500/40 dark:text-indigo-200" : "bg-white/80 text-zinc-600 hover:bg-indigo-500/10 dark:bg-zinc-900/80 dark:text-zinc-300"}`;

  return (
    <div className={`rounded-lg border border-indigo-500/20 bg-indigo-500/5 text-[10px] text-zinc-600 dark:text-zinc-300 ${compact ? "px-2 py-1" : "px-2.5 py-2"}`}>
      <div className="flex flex-wrap items-center gap-1.5">
        <span className="inline-flex items-center gap-1 font-medium text-indigo-700 dark:text-indigo-300"><Sparkles className="h-2.5 w-2.5" /> {t("Antigravity 推荐默认：", "Antigravity default:")}</span>
        {onSelectModel ? (
          <button type="button" onClick={() => onSelectModel("gemini-pro-orchestrator-neon")} title={t("点击选择 Orchestrator (Neon) — gemini-pro-orchestrator-neon（默认）", "Select Orchestrator (Neon) — gemini-pro-orchestrator-neon (default)")} className={chipCls(!selectedModel || selectedModel === "gemini-pro-orchestrator-neon")}>
            <span className="font-mono font-semibold">gemini-pro-orchestrator-neon</span> <span className="opacity-70">(Orchestrator Neon)</span>
          </button>
        ) : (
          <span className="inline-flex items-center gap-1 rounded bg-indigo-500/15 px-1.5 py-0.5 font-mono font-semibold text-indigo-800 dark:text-indigo-200">gemini-pro-orchestrator-neon</span>
        )}
        <span className="text-zinc-400">·</span>
        <span className="text-zinc-500 dark:text-zinc-400">{t("服务端档位：", "Server tiers:")}</span>
        {ANTIGRAVITY_TIER_GUIDE.map((item) => {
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
