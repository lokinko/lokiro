import { useEffect, useMemo, useRef, useState } from "react";
import { Check, ChevronDown, Search, Sparkles, X } from "lucide-react";
import { useI18n } from "../../i18n";
import type { AgentProvider, ProviderModelPreset } from "../../types";
import {
  ANTIGRAVITY_TIER_GUIDE,
  findModelOption,
  findProviderPreset,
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
}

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
}: ModelSelectorProps) {
  const { t } = useI18n();
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const containerRef = useRef<HTMLDivElement>(null);
  const searchInputRef = useRef<HTMLInputElement>(null);

  const activePreset = useMemo(
    () => findProviderPreset(presets, provider),
    [presets, provider]
  );

  const groupedOptions = useMemo(() => {
    const targetPresets = activePreset
      ? [activePreset]
      : presets.filter((p) => normalizeModelOptions(p).length > 0);
    return targetPresets
      .map((preset) => ({
        provider: preset.provider,
        label: preset.label,
        options: normalizeModelOptions(preset),
      }))
      .filter((group) => group.options.length > 0);
  }, [activePreset, presets]);

  const allOptions = useMemo(
    () => groupedOptions.flatMap((g) => g.options),
    [groupedOptions]
  );

  const selectedOption = useMemo(
    () => findModelOption(presets, provider, value),
    [presets, provider, value]
  );

  useEffect(() => {
    if (!open) return;
    setQuery("");
    const timer = window.setTimeout(() => {
      searchInputRef.current?.focus();
    }, 0);

    const onMouseDown = (e: MouseEvent) => {
      if (containerRef.current && !containerRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        setOpen(false);
      }
    };

    document.addEventListener("mousedown", onMouseDown);
    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      window.clearTimeout(timer);
      document.removeEventListener("mousedown", onMouseDown);
      window.removeEventListener("keydown", onKeyDown, true);
    };
  }, [open]);

  const normalizedQuery = query.trim().toLowerCase();
  const filteredGroups = useMemo(() => {
    if (!normalizedQuery) return groupedOptions;
    return groupedOptions
      .map((group) => ({
        ...group,
        options: group.options.filter(
          (opt) =>
            opt.id.toLowerCase().includes(normalizedQuery) ||
            opt.label.toLowerCase().includes(normalizedQuery) ||
            (opt.description ?? "").toLowerCase().includes(normalizedQuery) ||
            (opt.mapsTo ?? "").toLowerCase().includes(normalizedQuery) ||
            (opt.tier ?? "").toLowerCase().includes(normalizedQuery)
        ),
      }))
      .filter((group) => group.options.length > 0);
  }, [groupedOptions, normalizedQuery]);

  const exactMatchExists = useMemo(
    () => allOptions.some((o) => o.id.toLowerCase() === normalizedQuery),
    [allOptions, normalizedQuery]
  );

  // If the selected provider has no preset options (e.g. Custom MCP / Mock), render direct input
  if (activePreset && allOptions.length === 0) {
    return (
      <input
        aria-label={ariaLabel}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder={placeholder ?? t("输入任意自定义模型 ID...", "Type any custom model ID...")}
        className={`w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 font-mono text-[11px] text-zinc-900 outline-none transition focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100 ${className}`}
      />
    );
  }

  const selectValue = (next: string) => {
    onChange(next);
    setOpen(false);
  };

  const renderOptionRow = (opt: NormalizedModelOption) => {
    const isSelected = value === opt.id;
    const isTier = opt.kind === "tier";
    return (
      <button
        key={opt.id}
        type="button"
        role="option"
        aria-selected={isSelected}
        onClick={() => selectValue(opt.id)}
        className={`flex w-full items-start justify-between gap-2 rounded-lg px-2.5 py-2 text-left transition ${
          isSelected
            ? "bg-indigo-500/12 text-indigo-900 dark:bg-indigo-500/20 dark:text-indigo-100"
            : "text-zinc-800 hover:bg-zinc-100 dark:text-zinc-200 dark:hover:bg-zinc-800/80"
        }`}
      >
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-1.5">
            <span className="font-mono text-[11px] font-semibold">{opt.id}</span>
            {isTier && (
              <span className="rounded bg-indigo-500/15 px-1.5 py-0.5 text-[9px] font-medium text-indigo-700 dark:text-indigo-300">
                {t("档位", "Tier")}
              </span>
            )}
            {!isTier && opt.tier && (
              <span className="rounded bg-zinc-100 px-1.5 py-0.5 font-mono text-[9px] text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">
                {opt.tier}
              </span>
            )}
            {opt.mapsTo && opt.mapsTo !== opt.id && (
              <span className="truncate font-mono text-[10px] text-emerald-700 dark:text-emerald-400">
                → {opt.mapsTo}
              </span>
            )}
          </div>
          {opt.description && (
            <div className="mt-0.5 text-[10px] leading-snug text-zinc-500 dark:text-zinc-400">
              {opt.description}
            </div>
          )}
        </div>
        {isSelected && <Check className="mt-0.5 h-3.5 w-3.5 shrink-0 text-indigo-500" />}
      </button>
    );
  };

  return (
    <div
      ref={containerRef}
      data-model-selector-open={open ? "true" : "false"}
      className={`relative ${className}`}
    >
      <div className="flex items-center">
        <button
          type="button"
          role="combobox"
          aria-label={ariaLabel}
          aria-expanded={open}
          aria-haspopup="listbox"
          onClick={() => setOpen((v) => !v)}
          className="flex w-full items-center justify-between gap-2 rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-left text-xs text-zinc-900 outline-none transition hover:border-zinc-300 focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100 dark:hover:border-zinc-700"
        >
          <span className="flex min-w-0 flex-1 items-center gap-1.5">
            {value ? (
              <>
                <span className="truncate font-mono text-[11px] font-medium">{value}</span>
                {selectedOption?.mapsTo && selectedOption.mapsTo !== value && (
                  <span className="hidden truncate font-mono text-[10px] text-zinc-400 sm:inline">
                    → {selectedOption.mapsTo}
                  </span>
                )}
              </>
            ) : (
              <span className="truncate text-[11px] text-zinc-400">
                {placeholder ?? t("选择预设或输入模型...", "Select preset or custom model...")}
              </span>
            )}
          </span>

          <span className="flex shrink-0 items-center gap-1">
            {allowEmpty && value && (
              <span
                role="button"
                tabIndex={-1}
                aria-label={t("清空模型选择", "Clear model")}
                onClick={(e) => {
                  e.stopPropagation();
                  onChange("");
                }}
                className="rounded p-0.5 text-zinc-400 hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <X className="h-3 w-3" />
              </span>
            )}
            <ChevronDown
              className={`h-3.5 w-3.5 text-zinc-400 transition-transform ${
                open ? "rotate-180" : ""
              }`}
            />
          </span>
        </button>
      </div>

      {open && (
        <div
          role="listbox"
          className={`absolute left-0 z-50 rounded-xl border border-zinc-200 bg-white p-1.5 shadow-xl dark:border-zinc-800 dark:bg-zinc-900 ${
            placement === "top" ? "bottom-full mb-1.5" : "top-full mt-1.5"
          } ${dropdownClassName}`}
        >
          <div className="relative mb-1.5">
            <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3 w-3 -translate-y-1/2 text-zinc-400" />
            <input
              ref={searchInputRef}
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && query.trim()) {
                  e.preventDefault();
                  selectValue(query.trim());
                }
              }}
              placeholder={t(
                "搜索模型或输入自定义 ID 后回车...",
                "Filter models or type custom ID + Enter..."
              )}
              className="w-full rounded-lg border border-zinc-200 bg-zinc-50 py-1.5 pl-7 pr-2.5 font-mono text-[11px] text-zinc-900 outline-none focus:border-indigo-500 focus:bg-white dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
            />
          </div>

          <div className="max-h-64 space-y-1 overflow-y-auto pr-0.5">
            {allowEmpty && !normalizedQuery && (
              <button
                type="button"
                role="option"
                aria-selected={value === ""}
                onClick={() => selectValue("")}
                className={`flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 text-left text-[11px] transition ${
                  value === ""
                    ? "bg-indigo-500/12 font-medium text-indigo-800 dark:bg-indigo-500/20 dark:text-indigo-200"
                    : "text-zinc-500 hover:bg-zinc-100 dark:text-zinc-400 dark:hover:bg-zinc-800"
                }`}
              >
                <span>{emptyLabel ?? t("默认 / 自动选择", "Default / Auto")}</span>
                {value === "" && <Check className="h-3.5 w-3.5 text-indigo-500" />}
              </button>
            )}

            {query.trim() && !exactMatchExists && (
              <button
                type="button"
                onClick={() => selectValue(query.trim())}
                className="flex w-full items-center justify-between rounded-lg border border-dashed border-indigo-400/50 bg-indigo-500/8 px-2.5 py-1.5 text-left text-[11px] text-indigo-700 transition hover:bg-indigo-500/15 dark:text-indigo-300"
              >
                <span>
                  {t("使用自定义模型 ID：", "Use custom model ID:")}{" "}
                  <strong className="font-mono">{query.trim()}</strong>
                </span>
              </button>
            )}

            {filteredGroups.length === 0 && !query.trim() && (
              <div className="py-4 text-center text-[11px] text-zinc-400">
                {t("暂无预设模型", "No preset models")}
              </div>
            )}

            {filteredGroups.map((group) => (
              <div key={group.provider} className="space-y-0.5">
                {!activePreset && (
                  <div className="px-2 pt-1.5 pb-0.5 text-[10px] font-semibold uppercase tracking-wide text-zinc-400">
                    {group.label}
                  </div>
                )}
                {group.options.map(renderOptionRow)}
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

export function ModelTierCorrespondenceHint({
  provider,
  selectedModel,
  onSelectModel,
  compact = false,
}: ModelTierCorrespondenceHintProps) {
  const { t } = useI18n();
  const isAntigravity =
    provider === "antigravity" ||
    selectedModel === "gemini-pro-orchestrator-neon" ||
    selectedModel === "gemini-4-neon-high" ||
    selectedModel === "pro" ||
    selectedModel === "flash" ||
    selectedModel === "flash_lite";

  if (!isAntigravity) return null;

  return (
    <div
      className={`rounded-lg border border-indigo-500/20 bg-indigo-500/5 text-[10px] text-zinc-600 dark:text-zinc-300 ${
        compact ? "px-2 py-1" : "px-2.5 py-2"
      }`}
    >
      <div className="flex flex-wrap items-center gap-1.5">
        <span className="inline-flex items-center gap-1 font-medium text-indigo-700 dark:text-indigo-300">
          <Sparkles className="h-2.5 w-2.5" />
          {t("Antigravity 推荐默认：", "Antigravity default:")}
        </span>
        {onSelectModel ? (
          <button
            type="button"
            onClick={() => onSelectModel("gemini-pro-orchestrator-neon")}
            title={t(
              "点击选择 Orchestrator (Neon) — gemini-pro-orchestrator-neon（默认）",
              "Select Orchestrator (Neon) — gemini-pro-orchestrator-neon (default)"
            )}
            className={`inline-flex items-center gap-1 rounded px-1.5 py-0.5 transition ${
              !selectedModel || selectedModel === "gemini-pro-orchestrator-neon"
                ? "bg-indigo-500/20 text-indigo-800 ring-1 ring-indigo-500/40 dark:text-indigo-200"
                : "bg-white/80 text-zinc-600 hover:bg-indigo-500/10 dark:bg-zinc-900/80 dark:text-zinc-300"
            }`}
          >
            <span className="font-mono font-semibold">gemini-pro-orchestrator-neon</span>
            <span className="opacity-70">(Orchestrator Neon)</span>
          </button>
        ) : (
          <span className="inline-flex items-center gap-1 rounded bg-indigo-500/15 px-1.5 py-0.5 font-mono font-semibold text-indigo-800 dark:text-indigo-200">
            gemini-pro-orchestrator-neon
          </span>
        )}
        <span className="text-zinc-400">·</span>
        <span className="text-zinc-500 dark:text-zinc-400">
          {t("服务端档位：", "Server tiers:")}
        </span>
        {ANTIGRAVITY_TIER_GUIDE.map((item) => {
          const isActive = selectedModel === item.tier;
          const content = (
            <>
              <span className="font-mono font-semibold">{item.label}</span>
              <span className="opacity-70">→</span>
              <span className="font-mono">{item.mapsTo}</span>
              {!compact && (
                <span className="opacity-65">({t(item.effortHintZh, item.effortHintEn)})</span>
              )}
            </>
          );
          if (onSelectModel) {
            return (
              <button
                key={item.tier}
                type="button"
                onClick={() => onSelectModel(item.tier)}
                title={t(
                  `点击选择 ${item.label}（${item.effortHintZh}）`,
                  `Select ${item.label} (${item.effortHintEn})`
                )}
                className={`inline-flex items-center gap-1 rounded px-1.5 py-0.5 transition ${
                  isActive
                    ? "bg-indigo-500/20 text-indigo-800 ring-1 ring-indigo-500/40 dark:text-indigo-200"
                    : "bg-white/80 text-zinc-600 hover:bg-indigo-500/10 dark:bg-zinc-900/80 dark:text-zinc-300"
                }`}
              >
                {content}
              </button>
            );
          }
          return (
            <span
              key={item.tier}
              className={`inline-flex items-center gap-1 rounded px-1.5 py-0.5 ${
                isActive
                  ? "bg-indigo-500/20 text-indigo-800 dark:text-indigo-200"
                  : "bg-white/80 text-zinc-600 dark:bg-zinc-900/80 dark:text-zinc-300"
              }`}
            >
              {content}
            </span>
          );
        })}
      </div>
    </div>
  );
}
