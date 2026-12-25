import { useEffect, useMemo, useState } from "react";
import { AlertTriangle, Bot, Check, CheckCircle2, ChevronDown, Copy, Link2, Link2 as Unlink, Loader2, Lock, Lock as KeyRound, Plug, Plus, RefreshCw, Save, ShieldCheck, SlidersHorizontal, Sparkles, Trash2, XCircle } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { AgentProvider, AgentTransport, ConnectorProfile, ReasoningEffort } from "../../types";
import { buildTaskMap, formatRelativeTime, parseCsvList } from "../../utils/format";
import { DEFAULT_PROVIDER_PRESETS, findProviderPreset, getAntigravityDefaultModel, isLiveModelCatalogSource, mergeProviderPresets, normalizeModelOptions } from "../../utils/modelPresets";
import { deriveWorkspaceAntigravityBinding, isCodexProjectId } from "../../utils/workspacePath";
import { ModelSelector, ModelTierCorrespondenceHint } from "../shared/ModelSelector";
import { ProviderBadge } from "../shared/StatusBadges";
import { Field } from "../shared/ui";

interface ConnectorsViewProps { store: LokiroStore; }

const EFFORT_LABELS: { value: ReasoningEffort | ""; zh: string; en: string }[] = [
  { value: "", zh: "默认", en: "Default" }, { value: "minimal", zh: "极简", en: "Minimal" }, { value: "low", zh: "低", en: "Low" },
  { value: "medium", zh: "中", en: "Medium" }, { value: "high", zh: "高", en: "High" }, { value: "xhigh", zh: "超高", en: "XHigh" }, { value: "max", zh: "最大", en: "Max" },
];
const AGENT_STATUS: Record<string, { zh: string; en: string; badge: string; dot: string }> = {
  busy: { zh: "忙碌", en: "busy", badge: "bg-amber-500/10 text-amber-700 dark:text-amber-300", dot: "bg-amber-400 animate-pulse" },
  idle: { zh: "空闲", en: "idle", badge: "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300", dot: "bg-emerald-400" },
  offline: { zh: "离线", en: "offline", badge: "bg-rose-500/10 text-rose-700 dark:text-rose-300", dot: "bg-rose-500" },
  error: { zh: "异常", en: "error", badge: "bg-rose-500/10 text-rose-700 dark:text-rose-300", dot: "bg-rose-500" },
};
const PRE_CLS = "overflow-x-auto rounded-xl border border-zinc-200 bg-zinc-950 p-3 lk-mono-xs leading-relaxed dark:border-zinc-800";
const segBtn = (active: boolean) => `inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 font-medium transition ${active ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100" : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400"}`;
const snippetForProvider = (p: AgentProvider) => (p === "antigravity" ? "antigravity" : p === "codex" ? "codex" : "prompt") as "antigravity" | "codex" | "prompt";

export function ConnectorsView({ store }: ConnectorsViewProps) {
  const { t, locale } = useI18n();
  const [sectionTab, setSectionTab] = useState<"setup" | "agents">("setup");
  const [snippetTab, setSnippetTab] = useState<"antigravity" | "codex" | "prompt">("antigravity");
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [ui, setUi] = useState({ initializing: false, savingProfile: false, syncingProject: false, showAdvanced: false });
  const [form, setForm] = useState(() => ({
    editingId: null as string | null,
    name: "Antigravity Architect",
    provider: "antigravity" as AgentProvider,
    transport: "antigravity_conversation" as AgentTransport,
    model: getAntigravityDefaultModel(store.connectors?.provider_presets),
    effort: (findProviderPreset(mergeProviderPresets(store.connectors?.provider_presets), "antigravity")?.default_effort ?? "high") as ReasoningEffort | "",
    mcpAlias: "lokiro",
    customMcpUrl: "",
    rolesInput: "architect, reviewer",
  }));
  const [modelTouched, setModelTouched] = useState(false);
  const [effortTouched, setEffortTouched] = useState(false);
  const patchUi = (p: Partial<typeof ui>) => setUi((prev) => ({ ...prev, ...p }));
  const patchForm = (p: Partial<typeof form>) => setForm((prev) => ({ ...prev, ...p }));

  const runAction = async (flag: "initializing" | "savingProfile" | "syncingProject" | null, fn: () => Promise<void>, zhErr: string, enErr: string) => {
    if (flag) patchUi({ [flag]: true });
    try { await fn(); }
    catch (err) { store.notify("error", err instanceof Error ? err.message : t(zhErr, enErr)); }
    finally { if (flag) patchUi({ [flag]: false }); }
  };

  const activeHostProjectId = store.connectors?.host_antigravity_project_id ?? store.hostAntigravityProjectId;
  const activeHostWorkspaceRoot = store.connectors?.host_workspace_root ?? store.hostWorkspaceRoot;
  const activeWorkspaceBinding = useMemo(
    () => (store.activeWorkspace ? deriveWorkspaceAntigravityBinding(store.activeWorkspace, store.antigravityProjects, activeHostProjectId, activeHostWorkspaceRoot) : null),
    [store.activeWorkspace, store.antigravityProjects, activeHostProjectId, activeHostWorkspaceRoot]
  );

  const presets = useMemo(() => mergeProviderPresets(store.connectors?.provider_presets?.length ? store.connectors.provider_presets : DEFAULT_PROVIDER_PRESETS), [store.connectors?.provider_presets]);
  const activePreset = useMemo(() => findProviderPreset(presets, form.provider) ?? presets[0], [presets, form.provider]);
  const antigravityPreset = useMemo(() => findProviderPreset(presets, "antigravity"), [presets]);
  const activeModelOptions = useMemo(() => normalizeModelOptions(activePreset), [activePreset]);

  const handleModelChange = (model: string) => { setModelTouched(true); patchForm({ model }); };
  const handleEffortChange = (effort: ReasoningEffort | "") => { setEffortTouched(true); patchForm({ effort }); };

  useEffect(() => {
    if (form.editingId || !activePreset) return;
    const patch: Partial<typeof form> = {};
    if (!activePreset.supported_transports.includes(form.transport)) patch.transport = activePreset.default_transport;
    if (!modelTouched) {
      const nextDefaultModel = activePreset.default_model ?? "";
      if (nextDefaultModel && form.model !== nextDefaultModel) patch.model = nextDefaultModel;
    }
    if (!effortTouched) {
      const nextDefaultEffort = activePreset.default_effort ?? "";
      if (form.effort !== nextDefaultEffort) patch.effort = nextDefaultEffort;
    }
    if (Object.keys(patch).length > 0) patchForm(patch);
  }, [activePreset, effortTouched, form.editingId, form.effort, form.model, form.transport, modelTouched]);

  const taskMap = useMemo(() => buildTaskMap(store.tasks), [store.tasks]);
  const mcpUrl = form.customMcpUrl.trim() || store.connectors?.mcp_http_url || "http://127.0.0.1:7420/mcp";
  const alias = form.mcpAlias.trim() || "lokiro";
  const parsedRoles = useMemo(() => parseCsvList(form.rolesInput), [form.rolesInput]);
  const antigravityJson = useMemo(() => JSON.stringify({ mcpServers: { [alias]: { serverUrl: mcpUrl } } }, null, 2), [alias, mcpUrl]);
  const codexCmd = `codex mcp add ${alias} --url ${mcpUrl}`;
  const codexLaunchCmd = useMemo(() => ["codex", ...(form.model.trim() ? ["-m", form.model.trim()] : []), ...(form.effort ? ["-c", `'model_reasoning_effort="${form.effort}"'`] : [])].join(" "), [form.model, form.effort]);
  const bootstrapPrompt = useMemo(() => {
    const m = form.model.trim();
    const meta: Record<string, string> = { ...(m ? { model: m } : {}), ...(form.effort ? { effort: form.effort } : {}) };
    const wsId = store.activeWorkspaceId || "default";
    return [
      `Connect to Lokiro MCP at \`${mcpUrl}\` (workspace \`${wsId}\`):`,
      m ? `- Model: \`${m}\`` : null, form.effort ? `- Reasoning Effort: \`${form.effort}\`` : null,
      `1. Call \`agent_register\` with workspace_id="${wsId}", name="${form.name.trim() || alias}", provider="${form.provider}", transport="${form.transport}",${m ? ` model="${m}",` : ""}${form.effort ? ` effort="${form.effort}",` : ""} capabilities=${JSON.stringify(parsedRoles)}, metadata=${JSON.stringify(meta)}.`,
      `2. Call \`task_list_ready\` / \`task_claim_next\` and \`context_get_packet\` to claim ready tasks.`,
      `3. Use \`peer_discover\` & \`discussion_post\` inside your compiled boundary, then \`task_submit_handoff\`.`,
    ].filter(Boolean).join("\n");
  }, [mcpUrl, store.activeWorkspaceId, form, alias, parsedRoles]);

  const copyText = async (key: string, text: string) => {
    try {
      if (navigator.clipboard?.writeText) await navigator.clipboard.writeText(text);
      else { const ta = Object.assign(document.createElement("textarea"), { value: text }); ta.style.cssText = "position:fixed;opacity:0"; document.body.appendChild(ta); ta.select(); document.execCommand("copy"); document.body.removeChild(ta); }
      setCopiedKey(key);
      window.setTimeout(() => setCopiedKey(null), 2000);
    } catch { store.notify("error", t("复制失败，请手动复制", "Copy failed, please copy manually")); }
  };

  const handleProviderChange = (nextProvider: AgentProvider) => {
    setModelTouched(false);
    setEffortTouched(false);
    const preset = findProviderPreset(presets, nextProvider);
    patchForm({ editingId: null, provider: nextProvider, name: nextProvider === "antigravity" ? "Antigravity Session" : nextProvider === "codex" ? "Codex Worker" : `${nextProvider.toUpperCase()} Worker`, transport: preset?.default_transport ?? form.transport, model: preset?.default_model ?? "", effort: preset?.default_effort ?? "" });
    setSnippetTab(snippetForProvider(nextProvider));
  };

  const loadProfileIntoEditor = (p: ConnectorProfile) => {
    setModelTouched(true);
    setEffortTouched(true);
    setForm({ editingId: p.id, name: p.name, provider: p.provider, transport: p.transport, model: p.model ?? "", effort: p.effort ?? "", mcpAlias: p.mcp_server_name || "lokiro", customMcpUrl: p.custom_mcp_url ?? "", rolesInput: p.roles.join(", ") });
    setSnippetTab(snippetForProvider(p.provider));
  };

  const handleSaveProfile = (e: React.FormEvent) => {
    e.preventDefault();
    void runAction("savingProfile", async () => {
      const payload = { name: form.name.trim() || `${form.provider} ${form.model.trim() || "connector"}`, provider: form.provider, transport: form.transport, model: form.model.trim() || null, effort: form.effort || null, roles: parsedRoles, mcp_server_name: alias, custom_mcp_url: form.customMcpUrl.trim() || null };
      if (form.editingId) await store.updateConnectorProfile(form.editingId, payload);
      else patchForm({ editingId: (await store.createConnectorProfile(payload)).id });
    }, "保存连接器配置失败", "Failed to save profile");
  };

  const savedProfiles = store.connectors?.profiles ?? [];

  return (
    <div className="flex h-full flex-col overflow-hidden bg-zinc-50 dark:bg-zinc-950">
      <div className="lk-toolbar">
        <div className="inline-flex rounded-lg bg-zinc-100 p-0.5 text-xs dark:bg-zinc-900">
          <button type="button" onClick={() => setSectionTab("setup")} className={segBtn(sectionTab === "setup")}><SlidersHorizontal className="h-3.5 w-3.5" />{t("配置与接入", "Profiles & Setup")}</button>
          <button type="button" onClick={() => setSectionTab("agents")} className={segBtn(sectionTab === "agents")}><Bot className="h-3.5 w-3.5" />{t(`在线智能体与环境 (${store.agents.length})`, `Agents & System (${store.agents.length})`)}</button>
        </div>
        <button type="button" disabled={ui.initializing} onClick={() => void runAction("initializing", async () => { await store.initConnectors({ mcp_url: form.customMcpUrl.trim() || undefined, mcp_server_name: alias, provider: form.provider, transport: form.transport, model: form.model.trim() || null, effort: form.effort || null, roles: parsedRoles, agent_name: form.name.trim() || alias, write: true }); }, "写入配置失败", "Failed to write MCP config")} className="lk-btn-primary">
          <Plug className="h-3.5 w-3.5" />{ui.initializing ? t("写入中...", "Writing...") : t("写入 .agents/mcp_config.json", "Write .agents/mcp_config.json")}
        </button>
      </div>

      <div className="flex-1 overflow-y-auto p-5">
        {sectionTab === "setup" ? (
          <div className="mx-auto max-w-5xl space-y-5">
            {savedProfiles.length > 0 && (
              <div>
                <div className="lk-row-between mb-2.5">
                  <h3 className="lk-heading text-xs">{t(`已保存配置 (${savedProfiles.length})`, `Saved Profiles (${savedProfiles.length})`)}</h3>
                  {form.editingId && <button type="button" onClick={() => handleProviderChange(form.provider)} className="lk-btn-ghost px-2 py-1 text-[11px] text-indigo-600 dark:text-indigo-400"><Plus className="h-3 w-3" />{t("新建配置", "New Profile")}</button>}
                </div>
                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2 lg:grid-cols-3">
                  {savedProfiles.map((prof) => (
                    <div key={prof.id} onClick={() => loadProfileIntoEditor(prof)} className={`lk-panel group cursor-pointer p-3 transition ${form.editingId === prof.id ? "border-indigo-500 shadow-xs ring-2 ring-indigo-500/30" : "hover:border-zinc-300 dark:hover:border-zinc-700"}`}>
                      <div className="lk-row-between items-start flex-nowrap">
                        <span className="truncate text-xs font-semibold lk-tx-strong">{prof.name}</span>
                        <div className="lk-row shrink-0 gap-1">
                          <ProviderBadge provider={prof.provider} />
                          <button type="button" aria-label={t("删除配置", "Delete profile")} title={t("删除配置", "Delete profile")} onClick={(e) => { e.stopPropagation(); void runAction(null, async () => { await store.deleteConnectorProfile(prof.id); if (form.editingId === prof.id) patchForm({ editingId: null }); }, "删除配置失败", "Failed to delete profile"); }} className="rounded p-1 text-zinc-400 transition hover:bg-rose-500/20 hover:text-rose-500 focus-visible:opacity-100 sm:[@media(hover:hover)]:opacity-0 sm:group-hover:opacity-100"><Trash2 className="h-3 w-3" /></button>
                        </div>
                      </div>
                      <div className="mt-1.5 lk-mono-2xs lk-tx-sub">{[prof.model, prof.effort].filter(Boolean).join(" · ")}</div>
                    </div>
                  ))}
                </div>
              </div>
            )}

            <section className="lk-card p-5">
              <div className="grid grid-cols-1 gap-6 lg:grid-cols-12">
                <form onSubmit={handleSaveProfile} className="space-y-4 text-xs lg:col-span-6">
                  <div className="grid grid-cols-2 gap-3">
                    <Field label={t("提供方", "Provider")}>
                      <select value={form.provider} onChange={(e) => handleProviderChange(e.target.value as AgentProvider)} className="lk-input">
                        {presets.map((p) => <option key={p.provider} value={p.provider}>{p.label}</option>)}
                      </select>
                    </Field>
                    <Field label={t("配置名称", "Profile Name")}><input required value={form.name} onChange={(e) => patchForm({ name: e.target.value })} className="lk-input" /></Field>
                  </div>

                  <div className="space-y-1.5">
                    <div className="lk-row-between flex-wrap gap-2">
                      <label className="lk-label mb-0">{t("模型", "Model")}</label>
                      {form.provider === "antigravity" && (
                        <div className="flex items-center gap-1.5 text-[10px]">
                          <span
                            title={antigravityPreset?.models_source ?? undefined}
                            className={`inline-flex items-center gap-1 rounded px-1.5 py-0.5 font-medium ${
                              isLiveModelCatalogSource(antigravityPreset?.models_source)
                                ? "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300"
                                : "bg-amber-500/12 text-amber-700 dark:text-amber-300"
                            }`}
                          >
                            <span
                              className={`h-1.5 w-1.5 rounded-full ${
                                isLiveModelCatalogSource(antigravityPreset?.models_source)
                                  ? "bg-emerald-500"
                                  : "bg-amber-500"
                              }`}
                            />
                            {isLiveModelCatalogSource(antigravityPreset?.models_source)
                              ? t("实时", "Live")
                              : t("回退预设", "Fallback")}
                          </span>
                          {antigravityPreset?.models_refreshed_at && (
                            <span className="text-zinc-400 dark:text-zinc-500">
                              {formatRelativeTime(antigravityPreset.models_refreshed_at, locale)}
                            </span>
                          )}
                          <button
                            type="button"
                            disabled={store.antigravityModelsRefreshing}
                            onClick={() => void store.refreshAntigravityModels({ force: true })}
                            title={t("从当前 Antigravity 应用刷新模型列表", "Refresh live models from Antigravity app")}
                            className="lk-btn-secondary px-1.5 py-0.5 text-[10px]"
                          >
                            <RefreshCw className={`h-2.5 w-2.5 ${store.antigravityModelsRefreshing ? "animate-spin" : ""}`} />
                            {t("刷新", "Refresh")}
                          </button>
                        </div>
                      )}
                    </div>
                    <ModelSelector
                      ariaLabel={t("模型", "Model")}
                      value={form.model}
                      onChange={handleModelChange}
                      presets={presets}
                      provider={form.provider}
                      allowEmpty
                      emptyLabel={t("默认（跟随提供方/推理强度）", "Default (follow provider / effort)")}
                      placeholder={t("选择预设或输入任意模型 ID...", "Choose preset or type any model ID...")}
                      onRefreshModels={store.refreshAntigravityModels}
                      refreshingModels={store.antigravityModelsRefreshing}
                      autoRefreshOnOpen
                    />
                    {activeModelOptions.length > 0 && (
                      <div className="flex flex-wrap gap-1">
                        {activeModelOptions.map((opt) => (
                          <button key={opt.id} type="button" title={[opt.label, opt.mapsTo ? `→ ${opt.mapsTo}` : null, opt.description].filter(Boolean).join(" · ")} onClick={() => handleModelChange(opt.id)} className={`lk-pill border-transparent font-mono transition ${form.model === opt.id ? "bg-indigo-500/10 text-indigo-700 ring-1 ring-indigo-500/30 dark:text-indigo-300" : "bg-zinc-100 text-zinc-500 hover:bg-zinc-200 dark:bg-zinc-800 dark:text-zinc-400"}`}>
                            <span>{opt.id}</span>{opt.kind === "tier" && <span className="font-sans text-[9px] opacity-70">{t("档位", "tier")}</span>}
                          </button>
                        ))}
                      </div>
                    )}
                    <ModelTierCorrespondenceHint provider={form.provider} selectedModel={form.model} onSelectModel={handleModelChange} preset={antigravityPreset} />
                  </div>

                  <Field label={t("推理强度", "Reasoning Effort")}>
                    <div className="flex flex-wrap gap-1">
                      {EFFORT_LABELS.map((item) => {
                        const supported = item.value === "" || !activePreset || activePreset.efforts.includes(item.value);
                        return <button key={item.en} type="button" onClick={() => handleEffortChange(item.value)} className={`rounded-lg px-2.5 py-1 text-[11px] font-medium transition ${form.effort === item.value ? "bg-zinc-900 text-white dark:bg-zinc-100 dark:text-zinc-950" : supported ? "bg-zinc-100 text-zinc-600 hover:bg-zinc-200 dark:bg-zinc-800 dark:text-zinc-300 dark:hover:bg-zinc-700" : "bg-zinc-50 text-zinc-400 opacity-50 dark:bg-zinc-900"}`}>{t(item.zh, item.en)}</button>;
                      })}
                    </div>
                  </Field>

                  <div>
                    <button type="button" onClick={() => patchUi({ showAdvanced: !ui.showAdvanced })} className="lk-row gap-1 text-[11px] font-medium text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200">
                      <ChevronDown className={`h-3.5 w-3.5 transition-transform ${ui.showAdvanced ? "rotate-180" : ""}`} />
                      {t("连接详情（传输模式、别名、角色）", "Connection details (transport, alias, roles)")}
                    </button>
                    {ui.showAdvanced && (
                      <div className="lk-subcard mt-2.5 grid grid-cols-2 gap-2.5 p-3">
                        <Field label={t("传输模式", "Transport")}>
                          <select value={form.transport} onChange={(e) => patchForm({ transport: e.target.value as AgentTransport })} className="lk-input lk-mono-xs">
                            {(activePreset?.supported_transports ?? ["mcp_streamable_http", "mcp_stdio"]).map((tr) => <option key={tr} value={tr}>{tr}</option>)}
                          </select>
                        </Field>
                        {([["mcpAlias", t("MCP 别名", "MCP Alias"), "lokiro"], ["rolesInput", t("角色标签", "Roles (comma-sep)"), "architect, reviewer"], ["customMcpUrl", t("自定义 MCP URL", "Custom MCP URL"), store.connectors?.mcp_http_url || "http://127.0.0.1:7420/mcp"]] as const).map(([key, label, ph]) => (
                          <Field key={key} label={label}><input value={form[key]} onChange={(e) => patchForm({ [key]: e.target.value })} placeholder={ph} className="lk-input lk-mono-xs" /></Field>
                        ))}
                      </div>
                    )}
                  </div>

                  <div className="lk-row justify-end pt-1">
                    {form.editingId && <button type="button" onClick={() => handleProviderChange(form.provider)} className="lk-btn-ghost">{t("重置", "Reset")}</button>}
                    <button type="submit" disabled={ui.savingProfile} className="lk-btn-primary bg-zinc-900 hover:bg-zinc-800 dark:bg-zinc-100 dark:text-zinc-950 dark:hover:bg-white">
                      <Save className="h-3.5 w-3.5" />{ui.savingProfile ? t("保存中...", "Saving...") : form.editingId ? t("更新配置", "Update Profile") : t("保存配置", "Save Profile")}
                    </button>
                  </div>
                </form>

                <div className="flex flex-col space-y-2.5 lg:col-span-6">
                  <div className="lk-row-between">
                    <div className="inline-flex rounded-lg bg-zinc-100 p-0.5 text-[11px] dark:bg-zinc-950">
                      {([["antigravity", "MCP JSON"], ["codex", "Codex CLI"], ["prompt", t("引导词", "Prompt")]] as const).map(([id, label]) => (
                        <button key={id} type="button" onClick={() => setSnippetTab(id)} className={segBtn(snippetTab === id)}>{label}</button>
                      ))}
                    </div>
                    <button type="button" onClick={() => void copyText(`snippet-${snippetTab}`, snippetTab === "antigravity" ? antigravityJson : snippetTab === "codex" ? `${codexCmd}\n${codexLaunchCmd}` : bootstrapPrompt)} className="lk-btn-secondary px-2.5 py-1 text-[11px]">
                      {copiedKey === `snippet-${snippetTab}` ? <><Check className="h-3 w-3 text-emerald-500" />{t("已复制", "Copied")}</> : <><Copy className="h-3 w-3" />{t("复制", "Copy")}</>}
                    </button>
                  </div>
                  {snippetTab === "antigravity" && <pre className={`${PRE_CLS} flex-1 text-zinc-200`}>{antigravityJson}</pre>}
                  {snippetTab === "codex" && (
                    <div className="space-y-2.5">
                      <div><div className="lk-label">{t("1. 注册 MCP 服务", "1. Register MCP")}</div><pre className={`${PRE_CLS} text-emerald-300`}>{codexCmd}</pre></div>
                      <div><div className="lk-label">{t("2. 指定模型与推理强度启动", "2. Launch with Model & Effort")}</div><pre className={`${PRE_CLS} text-sky-300`}>{codexLaunchCmd}</pre></div>
                    </div>
                  )}
                  {snippetTab === "prompt" && <pre className={`${PRE_CLS} flex-1 whitespace-pre-wrap text-amber-200`}>{bootstrapPrompt}</pre>}
                </div>
              </div>
            </section>
          </div>
        ) : (
          <div className="mx-auto max-w-5xl space-y-5">
            <section className="lk-card overflow-hidden p-0">
              <div className="lk-row-between border-b border-zinc-200 px-4 py-3 dark:border-zinc-800">
                <h3 className="lk-heading text-xs">{t(`已注册智能体 (${store.agents.length})`, `Registered Agents (${store.agents.length})`)}</h3>
                <span className="lk-muted font-mono">{mcpUrl}</span>
              </div>
              <div className="overflow-x-auto">
                <table className="w-full text-left text-xs">
                  <thead className="bg-zinc-50 text-[11px] text-zinc-500 dark:bg-zinc-950 dark:text-zinc-400">
                    <tr>{[t("智能体", "Agent"), t("提供方", "Provider"), t("模型", "Model"), t("状态", "Status"), t("当前任务", "Current Task"), t("最近心跳", "Heartbeat")].map((h) => <th key={h} className="px-4 py-2.5 font-medium">{h}</th>)}</tr>
                  </thead>
                  <tbody className="divide-y divide-zinc-200 dark:divide-zinc-800">
                    {store.agents.length === 0 && <tr><td colSpan={6} className="px-4 py-8 text-center text-zinc-400">{t("暂无已连接的智能体。", "No agents connected yet.")}</td></tr>}
                    {store.agents.map((agent) => {
                      const st = AGENT_STATUS[agent.status] ?? { zh: agent.status, en: agent.status, badge: "bg-rose-500/10 text-rose-700 dark:text-rose-300", dot: "bg-rose-500" };
                      const metaModel = [typeof agent.metadata?.model === "string" ? agent.metadata.model : null, typeof agent.metadata?.effort === "string" ? agent.metadata.effort : null].filter(Boolean).join(" · ");
                      return (
                        <tr key={agent.id} className="hover:bg-zinc-50 dark:hover:bg-zinc-950">
                          <td className="px-4 py-2.5"><div className="font-medium lk-tx-strong">{agent.name}</div><div className="lk-mono-2xs text-zinc-400">{agent.transport}</div></td>
                          <td className="px-4 py-2.5"><ProviderBadge provider={agent.provider} /></td>
                          <td className="px-4 py-2.5 lk-mono-xs lk-tx">{metaModel || t("默认", "default")}</td>
                          <td className="px-4 py-2.5"><span className={`lk-badge gap-1.5 capitalize ${st.badge}`}><span className={`h-1.5 w-1.5 rounded-full ${st.dot}`} />{t(st.zh, st.en)}</span></td>
                          <td className="px-4 py-2.5 text-[11px] lk-tx">{agent.current_task_id ? (taskMap.get(agent.current_task_id)?.title ?? agent.current_task_id) : "—"}</td>
                          <td className="px-4 py-2.5 lk-mono-xs text-zinc-400">{formatRelativeTime(agent.last_heartbeat_at)}</td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            </section>

            <div className="grid grid-cols-1 gap-5 lg:grid-cols-2">
              <section className="lk-card">
                <div className="lk-row-between mb-3">
                  <div className="lk-row gap-1.5"><ShieldCheck className="h-4 w-4 text-emerald-500" /><h3 className="lk-heading text-xs">{t("本地运行时环境", "Local Runtimes")}</h3></div>
                  <span className="text-[10px] text-zinc-400">{t("零 Token 抓取", "Zero token extraction")}</span>
                </div>
                <div className="space-y-1.5">
                  {(store.connectors?.runtimes ?? []).map((rt) => (
                    <div key={rt.name} className="lk-subcard lk-row-between px-3 py-2 text-xs">
                      <div className="lk-row">
                        {rt.available ? <CheckCircle2 className="h-3.5 w-3.5 text-emerald-500" /> : <XCircle className="h-3.5 w-3.5 text-zinc-400" />}
                        <span className="font-mono font-medium lk-tx-strong">{rt.name}</span>
                        {rt.version && <span className="lk-mono-2xs text-zinc-400">{rt.version}</span>}
                      </div>
                      <span className={`text-[11px] ${rt.available ? "text-emerald-600 dark:text-emerald-400" : "text-zinc-400"}`}>{rt.available ? t("就绪", "Ready") : t("未检测到", "Missing")}</span>
                    </div>
                  ))}
                </div>
                {store.connectors?.env_keys && (
                  <div className="mt-4">
                    <div className="lk-row mb-2 gap-1.5 text-[11px] font-medium text-zinc-500"><KeyRound className="h-3 w-3" />{t("环境变量密钥（仅检测是否存在）", "API Keys (presence only)")}</div>
                    <div className="flex flex-wrap gap-1.5">
                      {Object.entries(store.connectors.env_keys).map(([k, present]) => (
                        <span key={k} className={`lk-pill border-transparent font-mono ${present ? "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300" : "bg-zinc-100 text-zinc-400 dark:bg-zinc-950"}`}>{k}: {present ? "SET" : "UNSET"}</span>
                      ))}
                    </div>
                  </div>
                )}
                {store.activeWorkspace && activeWorkspaceBinding && (
                  <div className="lk-subcard mt-4 p-3">
                    <div className="lk-row-between">
                      <div className="lk-row gap-1.5">
                        {activeWorkspaceBinding.status === "mismatch" ? <AlertTriangle className="h-3.5 w-3.5 text-amber-500" /> : activeWorkspaceBinding.status === "unbound" ? <Unlink className="h-3.5 w-3.5 text-zinc-400" /> : <Link2 className="h-3.5 w-3.5 text-emerald-500" />}
                        <span className="text-[11px] font-semibold text-zinc-800 dark:text-zinc-200">{t("对话项目与工作空间绑定（Antigravity / Codex）", "Conversation Project & Workspace Binding (Antigravity / Codex)")}</span>
                      </div>
                      <div className="lk-row gap-1.5">
                        <button type="button" disabled={store.antigravityProjectsLoading} onClick={() => void store.refreshAntigravityProjects()} className="lk-btn-secondary px-2 py-0.5 text-[10px]"><RefreshCw className={`h-2.5 w-2.5 ${store.antigravityProjectsLoading ? "animate-spin" : ""}`} />{t("刷新", "Refresh")}</button>
                        <button type="button" disabled={ui.syncingProject} onClick={() => store.activeWorkspace && void runAction("syncingProject", async () => { await store.resolveWorkspaceAntigravityProject(store.activeWorkspace!.id, { create_if_missing: true }); }, "同步 Antigravity 项目失败", "Failed to sync Antigravity project")} className="lk-btn-primary px-2 py-0.5 text-[10px]">
                          {ui.syncingProject ? <Loader2 className="h-2.5 w-2.5 animate-spin" /> : <Sparkles className="h-2.5 w-2.5" />}{t("一键同步", "Sync Project")}
                        </button>
                      </div>
                    </div>
                    <div className="mt-2.5 space-y-1.5 text-[11px]">
                      {[
                        { label: t("宿主会话目录", "Host Workspace"), val: activeHostWorkspaceRoot ?? t("未检测到", "Unknown"), title: activeHostWorkspaceRoot ?? undefined },
                        { label: t("宿主 Project ID", "Host Project ID"), val: activeHostProjectId ?? "—" },
                        { label: t("当前工作空间", "Active Workspace"), val: `${store.activeWorkspace.name} (${activeWorkspaceBinding.normalizedRootPath})`, title: activeWorkspaceBinding.normalizedRootPath, strong: true },
                      ].map((row) => (
                        <div key={row.label} className="lk-row-between flex-nowrap"><span className="lk-muted">{row.label}</span><span title={row.title} className={`max-w-[240px] truncate lk-mono-2xs ${row.strong ? "lk-tx-strong" : "lk-tx"}`}>{row.val}</span></div>
                      ))}
                      <div className="lk-row-between flex-nowrap">
                        <span className="lk-muted">{activeWorkspaceBinding.boundProjectId && isCodexProjectId(activeWorkspaceBinding.boundProjectId) ? t("绑定 Codex 项目", "Bound Codex Project") : t("绑定 Project ID", "Bound Project ID")}</span>
                        <span className={`lk-pill border-transparent font-mono ${activeWorkspaceBinding.status === "bound" || activeWorkspaceBinding.status === "host_matched" ? "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300" : activeWorkspaceBinding.status === "mismatch" ? "bg-amber-500/10 text-amber-700 dark:text-amber-300" : "bg-zinc-200 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-400"}`}>{activeWorkspaceBinding.boundProjectId ?? t(activeWorkspaceBinding.labelZh, activeWorkspaceBinding.labelEn)}</span>
                      </div>
                    </div>
                    {(activeWorkspaceBinding.warningZh || activeWorkspaceBinding.warningEn) && <p className="mt-2 rounded-lg border border-amber-300 bg-amber-50 px-2.5 py-1.5 text-[10px] text-amber-800 dark:border-amber-500/30 dark:bg-amber-500/10 dark:text-amber-200">{t(activeWorkspaceBinding.warningZh ?? "", activeWorkspaceBinding.warningEn ?? "")}</p>}
                  </div>
                )}
              </section>

              <section className="lk-card overflow-hidden p-0">
                <div className="lk-row gap-1.5 border-b border-zinc-200 px-4 py-3 dark:border-zinc-800"><Lock className="h-3.5 w-3.5 text-amber-500" /><h3 className="lk-heading text-xs">{t(`活跃文件租约 (${store.leases.length})`, `Active File Leases (${store.leases.length})`)}</h3></div>
                <div className="divide-y divide-zinc-200 dark:divide-zinc-800">
                  {store.leases.length === 0 && <div className="px-4 py-8 text-center text-xs text-zinc-400">{t("当前无活跃文件租约。", "No active file leases.")}</div>}
                  {store.leases.map((lease) => (
                    <div key={lease.id} className="lk-row-between flex-nowrap px-4 py-2.5 text-xs">
                      <div className="min-w-0">
                        <div className="truncate lk-mono-xs font-medium text-amber-700 dark:text-amber-300">{lease.glob_pattern}</div>
                        <div className="lk-muted truncate">{taskMap.get(lease.task_id)?.title ?? lease.task_id} · {lease.agent_id}</div>
                      </div>
                      <button type="button" onClick={() => void runAction(null, async () => { await store.releaseLease(lease.id); }, "释放租约失败", "Failed to release lease")} className="lk-btn-ghost shrink-0 px-2 py-1 text-[11px] text-rose-600 hover:bg-rose-500/20 dark:text-rose-400">{t("释放", "Release")}</button>
                    </div>
                  ))}
                </div>
              </section>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
