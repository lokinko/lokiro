import { useEffect, useMemo, useState } from "react";
import {
  AlertTriangle,
  Bot,
  Check,
  CheckCircle2,
  ChevronDown,
  Copy,
  KeyRound,
  Link2,
  Loader2,
  Lock,
  Plug,
  Plus,
  RefreshCw,
  Save,
  ShieldCheck,
  SlidersHorizontal,
  Sparkles,
  Trash2,
  Unlink,
  XCircle,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type {
  AgentProvider,
  AgentTransport,
  ConnectorProfile,
  ProviderModelPreset,
  ReasoningEffort,
} from "../../types";
import {
  DEFAULT_PROVIDER_PRESETS,
  findProviderPreset,
  mergeProviderPresets,
  normalizeModelOptions,
} from "../../utils/modelPresets";
import { deriveWorkspaceAntigravityBinding } from "../../utils/workspacePath";
import { formatRelativeTime } from "../../utils/diff";
import { ModelSelector, ModelTierCorrespondenceHint } from "../shared/ModelSelector";
import { ProviderBadge } from "../shared/StatusBadges";

interface ConnectorsViewProps {
  store: LokiroStore;
}

const EFFORT_LABELS: { value: ReasoningEffort | ""; zh: string; en: string }[] = [
  { value: "", zh: "默认", en: "Default" },
  { value: "minimal", zh: "极简", en: "Minimal" },
  { value: "low", zh: "低", en: "Low" },
  { value: "medium", zh: "中", en: "Medium" },
  { value: "high", zh: "高", en: "High" },
  { value: "xhigh", zh: "超高", en: "XHigh" },
  { value: "max", zh: "最大", en: "Max" },
];

const FALLBACK_PRESETS: ProviderModelPreset[] = DEFAULT_PROVIDER_PRESETS;

export function ConnectorsView({ store }: ConnectorsViewProps) {
  const { t } = useI18n();
  const [sectionTab, setSectionTab] = useState<"setup" | "agents">("setup");
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [initializing, setInitializing] = useState(false);
  const [savingProfile, setSavingProfile] = useState(false);
  const [syncingProject, setSyncingProject] = useState(false);
  const [showAdvanced, setShowAdvanced] = useState(false);

  const activeHostProjectId =
    store.connectors?.host_antigravity_project_id ?? store.hostAntigravityProjectId;
  const activeHostWorkspaceRoot =
    store.connectors?.host_workspace_root ?? store.hostWorkspaceRoot;

  const activeWorkspaceBinding = useMemo(() => {
    if (!store.activeWorkspace) return null;
    return deriveWorkspaceAntigravityBinding(
      store.activeWorkspace,
      store.antigravityProjects,
      activeHostProjectId,
      activeHostWorkspaceRoot
    );
  }, [
    store.activeWorkspace,
    store.antigravityProjects,
    activeHostProjectId,
    activeHostWorkspaceRoot,
  ]);

  const handleSyncActiveWorkspaceProject = async () => {
    if (!store.activeWorkspace || syncingProject) return;
    setSyncingProject(true);
    try {
      await store.resolveWorkspaceAntigravityProject(store.activeWorkspace.id, {
        create_if_missing: true,
      });
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error
          ? err.message
          : t("同步 Antigravity 项目失败", "Failed to sync Antigravity project")
      );
    } finally {
      setSyncingProject(false);
    }
  };

  const presets = useMemo(() => {
    const base =
      store.connectors?.provider_presets && store.connectors.provider_presets.length > 0
        ? store.connectors.provider_presets
        : FALLBACK_PRESETS;
    return mergeProviderPresets(base);
  }, [store.connectors?.provider_presets]);

  const [editingProfileId, setEditingProfileId] = useState<string | null>(null);
  const [profileName, setProfileName] = useState("Antigravity Architect");
  const [provider, setProvider] = useState<AgentProvider>("antigravity");
  const [transport, setTransport] = useState<AgentTransport>("antigravity_conversation");
  const [model, setModel] = useState("gemini-pro-orchestrator-neon");
  const [effort, setEffort] = useState<ReasoningEffort | "">("high");
  const [mcpAlias, setMcpAlias] = useState("lokiro");
  const [customMcpUrl, setCustomMcpUrl] = useState("");
  const [rolesInput, setRolesInput] = useState("architect, reviewer");
  const [snippetTab, setSnippetTab] = useState<"antigravity" | "codex" | "prompt">("antigravity");

  const activePreset = useMemo(
    () => findProviderPreset(presets, provider) ?? presets[0],
    [presets, provider]
  );
  const activeModelOptions = useMemo(
    () => normalizeModelOptions(activePreset),
    [activePreset]
  );

  useEffect(() => {
    if (editingProfileId) return;
    if (!activePreset) return;
    if (!activePreset.supported_transports.includes(transport)) {
      setTransport(activePreset.default_transport);
    }
  }, [activePreset, editingProfileId, transport]);

  const taskMap = new Map(store.tasks.map((item) => [item.id, item]));
  const mcpUrl =
    customMcpUrl.trim() || store.connectors?.mcp_http_url || "http://127.0.0.1:7420/mcp";
  const alias = mcpAlias.trim() || "lokiro";
  const parsedRoles = useMemo(
    () =>
      rolesInput
        .split(",")
        .map((r) => r.trim())
        .filter(Boolean),
    [rolesInput]
  );

  const antigravityJson = useMemo(
    () =>
      JSON.stringify(
        {
          mcpServers: {
            [alias]: {
              serverUrl: mcpUrl,
            },
          },
        },
        null,
        2
      ),
    [alias, mcpUrl]
  );

  const codexCmd = useMemo(() => `codex mcp add ${alias} --url ${mcpUrl}`, [alias, mcpUrl]);

  const codexLaunchCmd = useMemo(() => {
    const parts = ["codex"];
    if (model.trim()) parts.push("-m", model.trim());
    if (effort) parts.push("-c", `'model_reasoning_effort="${effort}"'`);
    return parts.join(" ");
  }, [model, effort]);

  const bootstrapPrompt = useMemo(() => {
    const meta: Record<string, string> = {};
    if (model.trim()) meta.model = model.trim();
    if (effort) meta.effort = effort;
    const lines = [
      `Connect to Lokiro MCP at \`${mcpUrl}\` (workspace \`${store.activeWorkspaceId || "default"}\`):`,
      model.trim() ? `- Model: \`${model.trim()}\`` : null,
      effort ? `- Reasoning Effort: \`${effort}\`` : null,
      `1. Call \`agent_register\` with workspace_id="${store.activeWorkspaceId || "default"}", name="${profileName.trim() || alias}", provider="${provider}", transport="${transport}",${model.trim() ? ` model="${model.trim()}",` : ""}${effort ? ` effort="${effort}",` : ""} capabilities=${JSON.stringify(parsedRoles)}, metadata=${JSON.stringify(meta)}.`,
      `2. Call \`task_list_ready\` / \`task_claim_next\` and \`context_get_packet\` to claim ready tasks.`,
      `3. Use \`peer_discover\` & \`discussion_post\` inside your compiled boundary, then \`task_submit_handoff\`.`,
    ].filter(Boolean);
    return lines.join("\n");
  }, [
    mcpUrl,
    store.activeWorkspaceId,
    model,
    effort,
    profileName,
    alias,
    provider,
    transport,
    parsedRoles,
  ]);

  const copyText = async (key: string, text: string) => {
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(text);
      } else {
        const ta = document.createElement("textarea");
        ta.value = text;
        ta.style.position = "fixed";
        ta.style.opacity = "0";
        document.body.appendChild(ta);
        ta.select();
        document.execCommand("copy");
        document.body.removeChild(ta);
      }
      setCopiedKey(key);
      window.setTimeout(() => setCopiedKey(null), 2000);
    } catch {
      store.notify("error", t("复制失败，请手动复制", "Copy failed, please copy manually"));
    }
  };

  const handleProviderChange = (nextProvider: AgentProvider) => {
    setEditingProfileId(null);
    setProvider(nextProvider);
    const preset = findProviderPreset(presets, nextProvider);
    if (preset) {
      setTransport(preset.default_transport);
      setModel(preset.default_model ?? "");
      setEffort(preset.default_effort ?? "");
    } else {
      setModel("");
      setEffort("");
    }
    if (nextProvider === "antigravity") {
      setProfileName("Antigravity Session");
      setSnippetTab("antigravity");
    } else if (nextProvider === "codex") {
      setProfileName("Codex Worker");
      setSnippetTab("codex");
    } else {
      setProfileName(`${nextProvider.toUpperCase()} Worker`);
      setSnippetTab("prompt");
    }
  };

  const loadProfileIntoEditor = (profile: ConnectorProfile) => {
    setEditingProfileId(profile.id);
    setProfileName(profile.name);
    setProvider(profile.provider);
    setTransport(profile.transport);
    setModel(profile.model ?? "");
    setEffort(profile.effort ?? "");
    setMcpAlias(profile.mcp_server_name || "lokiro");
    setCustomMcpUrl(profile.custom_mcp_url ?? "");
    setRolesInput(profile.roles.join(", "));
    setSnippetTab(
      profile.provider === "antigravity"
        ? "antigravity"
        : profile.provider === "codex"
        ? "codex"
        : "prompt"
    );
  };

  const resetEditor = () => {
    setEditingProfileId(null);
    handleProviderChange(provider);
  };

  const handleSaveProfile = async (e: React.FormEvent) => {
    e.preventDefault();
    setSavingProfile(true);
    try {
      const payload = {
        name: profileName.trim() || `${provider} ${model.trim() || "connector"}`,
        provider,
        transport,
        model: model.trim() || null,
        effort: effort || null,
        roles: parsedRoles,
        mcp_server_name: alias,
        custom_mcp_url: customMcpUrl.trim() || null,
      };
      if (editingProfileId) {
        await store.updateConnectorProfile(editingProfileId, payload);
      } else {
        const created = await store.createConnectorProfile(payload);
        setEditingProfileId(created.id);
      }
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("保存连接器配置失败", "Failed to save profile")
      );
    } finally {
      setSavingProfile(false);
    }
  };

  const handleDeleteProfile = async (profileId: string) => {
    try {
      await store.deleteConnectorProfile(profileId);
      if (editingProfileId === profileId) {
        setEditingProfileId(null);
      }
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("删除配置失败", "Failed to delete profile")
      );
    }
  };

  const handleReleaseLease = async (leaseId: string) => {
    try {
      await store.releaseLease(leaseId);
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("释放租约失败", "Failed to release lease")
      );
    }
  };

  const handleInit = async () => {
    setInitializing(true);
    try {
      await store.initConnectors({
        mcp_url: customMcpUrl.trim() || undefined,
        mcp_server_name: alias,
        provider,
        transport,
        model: model.trim() || null,
        effort: effort || null,
        roles: parsedRoles,
        agent_name: profileName.trim() || alias,
        write: true,
      });
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("写入配置失败", "Failed to write MCP config")
      );
    } finally {
      setInitializing(false);
    }
  };

  const savedProfiles = store.connectors?.profiles ?? [];
  const fieldCls =
    "w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-xs text-zinc-900 outline-none transition focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100";

  return (
    <div className="flex h-full flex-col overflow-hidden bg-zinc-50 dark:bg-zinc-950">
      {/* Slim Sub-header */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-zinc-200/80 bg-white/70 px-5 py-2.5 backdrop-blur-xs dark:border-zinc-800/80 dark:bg-zinc-950/70">
        <div className="inline-flex rounded-lg bg-zinc-100 p-0.5 text-xs dark:bg-zinc-900">
          <button
            type="button"
            onClick={() => setSectionTab("setup")}
            className={`inline-flex items-center gap-1.5 rounded-md px-3 py-1 font-medium transition ${
              sectionTab === "setup"
                ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100"
                : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400"
            }`}
          >
            <SlidersHorizontal className="h-3.5 w-3.5" />
            {t("配置与接入", "Profiles & Setup")}
          </button>
          <button
            type="button"
            onClick={() => setSectionTab("agents")}
            className={`inline-flex items-center gap-1.5 rounded-md px-3 py-1 font-medium transition ${
              sectionTab === "agents"
                ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100"
                : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400"
            }`}
          >
            <Bot className="h-3.5 w-3.5" />
            {t(`在线智能体与环境 (${store.agents.length})`, `Agents & System (${store.agents.length})`)}
          </button>
        </div>

        <button
          type="button"
          disabled={initializing}
          onClick={() => void handleInit()}
          className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-3 py-1.5 text-xs font-medium text-white shadow-xs transition hover:bg-indigo-500 disabled:opacity-50"
        >
          <Plug className="h-3.5 w-3.5" />
          {initializing
            ? t("写入中...", "Writing...")
            : t("写入 .agents/mcp_config.json", "Write .agents/mcp_config.json")}
        </button>
      </div>

      {/* Main Content */}
      <div className="flex-1 overflow-y-auto p-5">
        {sectionTab === "setup" ? (
          <div className="mx-auto max-w-5xl space-y-5">
            {/* Saved Profiles Strip */}
            {savedProfiles.length > 0 && (
              <div>
                <div className="mb-2.5 flex items-center justify-between">
                  <h3 className="text-xs font-semibold text-zinc-700 dark:text-zinc-300">
                    {t(`已保存配置 (${savedProfiles.length})`, `Saved Profiles (${savedProfiles.length})`)}
                  </h3>
                  {editingProfileId && (
                    <button
                      type="button"
                      onClick={resetEditor}
                      className="inline-flex items-center gap-1 rounded-lg px-2 py-1 text-[11px] font-medium text-indigo-600 hover:bg-indigo-500/10 dark:text-indigo-400"
                    >
                      <Plus className="h-3 w-3" /> {t("新建配置", "New Profile")}
                    </button>
                  )}
                </div>

                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2 lg:grid-cols-3">
                  {savedProfiles.map((prof) => {
                    const selected = editingProfileId === prof.id;
                    return (
                      <div
                        key={prof.id}
                        onClick={() => loadProfileIntoEditor(prof)}
                        className={`group cursor-pointer rounded-xl border p-3 transition ${
                          selected
                            ? "border-indigo-500 bg-white shadow-xs ring-2 ring-indigo-500/15 dark:bg-zinc-900"
                            : "border-zinc-200/80 bg-white hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-900 dark:hover:border-zinc-700"
                        }`}
                      >
                        <div className="flex items-start justify-between gap-2">
                          <span className="truncate text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                            {prof.name}
                          </span>
                          <div className="flex shrink-0 items-center gap-1">
                            <ProviderBadge provider={prof.provider} />
                            <button
                              type="button"
                              aria-label={t("删除配置", "Delete profile")}
                              title={t("删除配置", "Delete profile")}
                              onClick={(e) => {
                                e.stopPropagation();
                                void handleDeleteProfile(prof.id);
                              }}
                              className="rounded p-1 text-zinc-400 transition hover:bg-rose-500/10 hover:text-rose-500 focus-visible:opacity-100 sm:[@media(hover:hover)]:opacity-0 sm:group-hover:opacity-100"
                            >
                              <Trash2 className="h-3 w-3" />
                            </button>
                          </div>
                        </div>
                        <div className="mt-1.5 flex flex-wrap items-center gap-1.5 font-mono text-[10px] text-zinc-500 dark:text-zinc-400">
                          {prof.model && <span>{prof.model}</span>}
                          {prof.model && prof.effort && <span>·</span>}
                          {prof.effort && <span>{prof.effort}</span>}
                        </div>
                      </div>
                    );
                  })}
                </div>
              </div>
            )}

            {/* Profile Builder + Snippet Card */}
            <section className="rounded-2xl border border-zinc-200/80 bg-white p-5 shadow-2xs dark:border-zinc-800 dark:bg-zinc-900">
              <div className="grid grid-cols-1 gap-6 lg:grid-cols-12">
                {/* Simplified Form */}
                <form onSubmit={handleSaveProfile} className="space-y-4 text-xs lg:col-span-6">
                  <div className="grid grid-cols-2 gap-3">
                    <div>
                      <label className="mb-1 block text-[11px] font-medium text-zinc-500 dark:text-zinc-400">
                        {t("提供方", "Provider")}
                      </label>
                      <select
                        value={provider}
                        onChange={(e) => handleProviderChange(e.target.value as AgentProvider)}
                        className={fieldCls}
                      >
                        {presets.map((p) => (
                          <option key={p.provider} value={p.provider}>
                            {p.label}
                          </option>
                        ))}
                      </select>
                    </div>
                    <div>
                      <label className="mb-1 block text-[11px] font-medium text-zinc-500 dark:text-zinc-400">
                        {t("配置名称", "Profile Name")}
                      </label>
                      <input
                        required
                        value={profileName}
                        onChange={(e) => setProfileName(e.target.value)}
                        className={fieldCls}
                      />
                    </div>
                  </div>

                  {/* Unified Model Selector + Full Presets */}
                  <div className="space-y-1.5">
                    <label className="block text-[11px] font-medium text-zinc-500 dark:text-zinc-400">
                      {t("模型", "Model")}
                    </label>
                    <ModelSelector
                      ariaLabel={t("模型", "Model")}
                      value={model}
                      onChange={setModel}
                      presets={presets}
                      provider={provider}
                      allowEmpty
                      emptyLabel={t("默认（跟随提供方/推理强度）", "Default (follow provider / effort)")}
                      placeholder={t("选择预设或输入任意模型 ID...", "Choose preset or type any model ID...")}
                    />
                    {activeModelOptions.length > 0 && (
                      <div className="flex flex-wrap gap-1">
                        {activeModelOptions.map((opt) => (
                          <button
                            key={opt.id}
                            type="button"
                            title={
                              [opt.label, opt.mapsTo ? `→ ${opt.mapsTo}` : null, opt.description]
                                .filter(Boolean)
                                .join(" · ")
                            }
                            onClick={() => setModel(opt.id)}
                            className={`inline-flex items-center gap-1 rounded-md px-2 py-0.5 font-mono text-[10px] transition ${
                              model === opt.id
                                ? "bg-indigo-500/15 text-indigo-700 ring-1 ring-indigo-500/30 dark:text-indigo-300"
                                : "bg-zinc-100 text-zinc-500 hover:bg-zinc-200/70 dark:bg-zinc-800 dark:text-zinc-400"
                            }`}
                          >
                            <span>{opt.id}</span>
                            {opt.kind === "tier" && (
                              <span className="font-sans text-[9px] opacity-70">
                                {t("档位", "tier")}
                              </span>
                            )}
                          </button>
                        ))}
                      </div>
                    )}
                    <ModelTierCorrespondenceHint
                      provider={provider}
                      selectedModel={model}
                      onSelectModel={setModel}
                    />
                  </div>

                  {/* Reasoning Effort */}
                  <div>
                    <label className="mb-1.5 block text-[11px] font-medium text-zinc-500 dark:text-zinc-400">
                      {t("推理强度", "Reasoning Effort")}
                    </label>
                    <div className="flex flex-wrap gap-1">
                      {EFFORT_LABELS.map((item) => {
                        const supported =
                          item.value === "" ||
                          !activePreset ||
                          activePreset.efforts.includes(item.value);
                        const active = effort === item.value;
                        return (
                          <button
                            key={item.en}
                            type="button"
                            onClick={() => setEffort(item.value)}
                            className={`rounded-lg px-2.5 py-1 text-[11px] font-medium transition ${
                              active
                                ? "bg-zinc-900 text-white dark:bg-zinc-100 dark:text-zinc-950"
                                : supported
                                ? "bg-zinc-100 text-zinc-600 hover:bg-zinc-200/70 dark:bg-zinc-800 dark:text-zinc-300 dark:hover:bg-zinc-700"
                                : "bg-zinc-50 text-zinc-400 opacity-50 dark:bg-zinc-900"
                            }`}
                          >
                            {t(item.zh, item.en)}
                          </button>
                        );
                      })}
                    </div>
                  </div>

                  {/* Collapsible Connection Details */}
                  <div>
                    <button
                      type="button"
                      onClick={() => setShowAdvanced((v) => !v)}
                      className="inline-flex items-center gap-1 text-[11px] font-medium text-zinc-500 transition hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                    >
                      <ChevronDown
                        className={`h-3.5 w-3.5 transition-transform ${
                          showAdvanced ? "rotate-180" : ""
                        }`}
                      />
                      {t("连接详情（传输模式、别名、角色）", "Connection details (transport, alias, roles)")}
                    </button>

                    {showAdvanced && (
                      <div className="mt-2.5 grid grid-cols-2 gap-2.5 rounded-xl border border-zinc-200/80 bg-zinc-50/70 p-3 dark:border-zinc-800 dark:bg-zinc-950/60">
                        <div>
                          <label className="mb-1 block text-[11px] text-zinc-500">
                            {t("传输模式", "Transport")}
                          </label>
                          <select
                            value={transport}
                            onChange={(e) => setTransport(e.target.value as AgentTransport)}
                            className={`${fieldCls} font-mono text-[11px]`}
                          >
                            {(activePreset?.supported_transports ?? [
                              "mcp_streamable_http",
                              "mcp_stdio",
                            ]).map((tr) => (
                              <option key={tr} value={tr}>
                                {tr}
                              </option>
                            ))}
                          </select>
                        </div>
                        <div>
                          <label className="mb-1 block text-[11px] text-zinc-500">
                            {t("MCP 别名", "MCP Alias")}
                          </label>
                          <input
                            value={mcpAlias}
                            onChange={(e) => setMcpAlias(e.target.value)}
                            placeholder="lokiro"
                            className={`${fieldCls} font-mono text-[11px]`}
                          />
                        </div>
                        <div>
                          <label className="mb-1 block text-[11px] text-zinc-500">
                            {t("角色标签", "Roles (comma-sep)")}
                          </label>
                          <input
                            value={rolesInput}
                            onChange={(e) => setRolesInput(e.target.value)}
                            placeholder="architect, reviewer"
                            className={`${fieldCls} font-mono text-[11px]`}
                          />
                        </div>
                        <div>
                          <label className="mb-1 block text-[11px] text-zinc-500">
                            {t("自定义 MCP URL", "Custom MCP URL")}
                          </label>
                          <input
                            value={customMcpUrl}
                            onChange={(e) => setCustomMcpUrl(e.target.value)}
                            placeholder={
                              store.connectors?.mcp_http_url || "http://127.0.0.1:7420/mcp"
                            }
                            className={`${fieldCls} font-mono text-[11px]`}
                          />
                        </div>
                      </div>
                    )}
                  </div>

                  <div className="flex items-center justify-end gap-2 pt-1">
                    {editingProfileId && (
                      <button
                        type="button"
                        onClick={resetEditor}
                        className="rounded-lg px-3 py-1.5 text-xs font-medium text-zinc-500 hover:bg-zinc-100 dark:hover:bg-zinc-800"
                      >
                        {t("重置", "Reset")}
                      </button>
                    )}
                    <button
                      type="submit"
                      disabled={savingProfile}
                      className="inline-flex items-center gap-1.5 rounded-lg bg-zinc-900 px-3.5 py-1.5 text-xs font-medium text-white transition hover:bg-zinc-800 disabled:opacity-50 dark:bg-zinc-100 dark:text-zinc-950 dark:hover:bg-white"
                    >
                      <Save className="h-3.5 w-3.5" />
                      {savingProfile
                        ? t("保存中...", "Saving...")
                        : editingProfileId
                        ? t("更新配置", "Update Profile")
                        : t("保存配置", "Save Profile")}
                    </button>
                  </div>
                </form>

                {/* Generated Snippet Panel */}
                <div className="flex flex-col space-y-2.5 lg:col-span-6">
                  <div className="flex items-center justify-between gap-2">
                    <div className="inline-flex rounded-lg bg-zinc-100 p-0.5 text-[11px] font-medium dark:bg-zinc-950">
                      <button
                        type="button"
                        onClick={() => setSnippetTab("antigravity")}
                        className={`rounded-md px-2.5 py-1 transition ${
                          snippetTab === "antigravity"
                            ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100"
                            : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400"
                        }`}
                      >
                        MCP JSON
                      </button>
                      <button
                        type="button"
                        onClick={() => setSnippetTab("codex")}
                        className={`rounded-md px-2.5 py-1 transition ${
                          snippetTab === "codex"
                            ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100"
                            : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400"
                        }`}
                      >
                        Codex CLI
                      </button>
                      <button
                        type="button"
                        onClick={() => setSnippetTab("prompt")}
                        className={`rounded-md px-2.5 py-1 transition ${
                          snippetTab === "prompt"
                            ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100"
                            : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400"
                        }`}
                      >
                        {t("引导词", "Prompt")}
                      </button>
                    </div>

                    <button
                      type="button"
                      onClick={() =>
                        void copyText(
                          `snippet-${snippetTab}`,
                          snippetTab === "antigravity"
                            ? antigravityJson
                            : snippetTab === "codex"
                            ? `${codexCmd}\n${codexLaunchCmd}`
                            : bootstrapPrompt
                        )
                      }
                      className="inline-flex items-center gap-1 rounded-lg border border-zinc-200 px-2.5 py-1 text-[11px] font-medium text-zinc-600 transition hover:bg-zinc-50 dark:border-zinc-800 dark:text-zinc-300 dark:hover:bg-zinc-800"
                    >
                      {copiedKey === `snippet-${snippetTab}` ? (
                        <>
                          <Check className="h-3 w-3 text-emerald-500" /> {t("已复制", "Copied")}
                        </>
                      ) : (
                        <>
                          <Copy className="h-3 w-3" /> {t("复制", "Copy")}
                        </>
                      )}
                    </button>
                  </div>

                  {snippetTab === "antigravity" && (
                    <pre className="flex-1 overflow-x-auto rounded-xl border border-zinc-200/80 bg-zinc-950 p-3.5 font-mono text-[11px] leading-relaxed text-zinc-200 dark:border-zinc-800">
                      {antigravityJson}
                    </pre>
                  )}

                  {snippetTab === "codex" && (
                    <div className="space-y-2.5">
                      <div>
                        <div className="mb-1 text-[11px] text-zinc-500">
                          {t("1. 注册 MCP 服务", "1. Register MCP")}
                        </div>
                        <pre className="overflow-x-auto rounded-xl border border-zinc-200/80 bg-zinc-950 p-3 font-mono text-[11px] text-emerald-300 dark:border-zinc-800">
                          {codexCmd}
                        </pre>
                      </div>
                      <div>
                        <div className="mb-1 text-[11px] text-zinc-500">
                          {t("2. 指定模型与推理强度启动", "2. Launch with Model & Effort")}
                        </div>
                        <pre className="overflow-x-auto rounded-xl border border-zinc-200/80 bg-zinc-950 p-3 font-mono text-[11px] text-sky-300 dark:border-zinc-800">
                          {codexLaunchCmd}
                        </pre>
                      </div>
                    </div>
                  )}

                  {snippetTab === "prompt" && (
                    <pre className="flex-1 overflow-x-auto whitespace-pre-wrap rounded-xl border border-zinc-200/80 bg-zinc-950 p-3.5 font-mono text-[11px] leading-relaxed text-amber-200/90 dark:border-zinc-800">
                      {bootstrapPrompt}
                    </pre>
                  )}
                </div>
              </div>
            </section>
          </div>
        ) : (
          <div className="mx-auto max-w-5xl space-y-5">
            {/* Registered Agents */}
            <section className="overflow-hidden rounded-2xl border border-zinc-200/80 bg-white shadow-2xs dark:border-zinc-800 dark:bg-zinc-900">
              <div className="flex flex-wrap items-center justify-between gap-2 border-b border-zinc-200/80 px-4 py-3 dark:border-zinc-800">
                <h3 className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                  {t(`已注册智能体 (${store.agents.length})`, `Registered Agents (${store.agents.length})`)}
                </h3>
                <span className="font-mono text-[11px] text-zinc-400">{mcpUrl}</span>
              </div>

              <div className="overflow-x-auto">
                <table className="w-full text-left text-xs">
                  <thead className="bg-zinc-50 text-[11px] text-zinc-500 dark:bg-zinc-950 dark:text-zinc-400">
                    <tr>
                      <th className="px-4 py-2.5 font-medium">{t("智能体", "Agent")}</th>
                      <th className="px-4 py-2.5 font-medium">{t("提供方", "Provider")}</th>
                      <th className="px-4 py-2.5 font-medium">{t("模型", "Model")}</th>
                      <th className="px-4 py-2.5 font-medium">{t("状态", "Status")}</th>
                      <th className="px-4 py-2.5 font-medium">{t("当前任务", "Current Task")}</th>
                      <th className="px-4 py-2.5 font-medium">{t("最近心跳", "Heartbeat")}</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-zinc-200/70 dark:divide-zinc-800">
                    {store.agents.length === 0 && (
                      <tr>
                        <td colSpan={6} className="px-4 py-8 text-center text-zinc-400">
                          {t("暂无已连接的智能体。", "No agents connected yet.")}
                        </td>
                      </tr>
                    )}
                    {store.agents.map((agent) => {
                      const agentModel =
                        typeof agent.metadata?.model === "string" ? agent.metadata.model : null;
                      const agentEffort =
                        typeof agent.metadata?.effort === "string" ? agent.metadata.effort : null;
                      return (
                        <tr
                          key={agent.id}
                          className="hover:bg-zinc-50/70 dark:hover:bg-zinc-950/40"
                        >
                          <td className="px-4 py-2.5">
                            <div className="font-medium text-zinc-900 dark:text-zinc-100">
                              {agent.name}
                            </div>
                            <div className="font-mono text-[10px] text-zinc-400">
                              {agent.transport}
                            </div>
                          </td>
                          <td className="px-4 py-2.5">
                            <ProviderBadge provider={agent.provider} />
                          </td>
                          <td className="px-4 py-2.5 font-mono text-[11px] text-zinc-600 dark:text-zinc-300">
                            {agentModel || agentEffort
                              ? [agentModel, agentEffort].filter(Boolean).join(" · ")
                              : t("默认", "default")}
                          </td>
                          <td className="px-4 py-2.5">
                            <span
                              className={`inline-flex items-center gap-1.5 rounded-full px-2 py-0.5 text-[10px] font-medium capitalize ${
                                agent.status === "busy"
                                  ? "bg-amber-500/10 text-amber-700 dark:text-amber-300"
                                  : agent.status === "idle"
                                  ? "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300"
                                  : "bg-rose-500/10 text-rose-700 dark:text-rose-300"
                              }`}
                            >
                              <span
                                className={`h-1.5 w-1.5 rounded-full ${
                                  agent.status === "busy"
                                    ? "bg-amber-400 animate-pulse"
                                    : agent.status === "idle"
                                    ? "bg-emerald-400"
                                    : "bg-rose-500"
                                }`}
                              />
                              {agent.status === "busy"
                                ? t("忙碌", "busy")
                                : agent.status === "idle"
                                ? t("空闲", "idle")
                                : agent.status === "offline"
                                ? t("离线", "offline")
                                : agent.status === "error"
                                ? t("异常", "error")
                                : agent.status}
                            </span>
                          </td>
                          <td className="px-4 py-2.5 text-[11px] text-zinc-600 dark:text-zinc-300">
                            {agent.current_task_id
                              ? taskMap.get(agent.current_task_id)?.title ?? agent.current_task_id
                              : "—"}
                          </td>
                          <td className="px-4 py-2.5 font-mono text-[11px] text-zinc-400">
                            {formatRelativeTime(agent.last_heartbeat_at)}
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            </section>

            {/* Local Runtimes & Active File Leases */}
            <div className="grid grid-cols-1 gap-5 lg:grid-cols-2">
              <section className="rounded-2xl border border-zinc-200/80 bg-white p-4 shadow-2xs dark:border-zinc-800 dark:bg-zinc-900">
                <div className="mb-3 flex items-center justify-between">
                  <div className="flex items-center gap-1.5">
                    <ShieldCheck className="h-4 w-4 text-emerald-500" />
                    <h3 className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                      {t("本地运行时环境", "Local Runtimes")}
                    </h3>
                  </div>
                  <span className="text-[10px] text-zinc-400">
                    {t("零 Token 抓取", "Zero token extraction")}
                  </span>
                </div>

                <div className="space-y-1.5">
                  {(store.connectors?.runtimes ?? []).map((rt) => (
                    <div
                      key={rt.name}
                      className="flex items-center justify-between rounded-xl bg-zinc-50 px-3 py-2 text-xs dark:bg-zinc-950"
                    >
                      <div className="flex items-center gap-2">
                        {rt.available ? (
                          <CheckCircle2 className="h-3.5 w-3.5 text-emerald-500" />
                        ) : (
                          <XCircle className="h-3.5 w-3.5 text-zinc-400" />
                        )}
                        <span className="font-mono font-medium text-zinc-900 dark:text-zinc-100">
                          {rt.name}
                        </span>
                        {rt.version && (
                          <span className="font-mono text-[10px] text-zinc-400">{rt.version}</span>
                        )}
                      </div>
                      <span
                        className={`text-[11px] ${
                          rt.available
                            ? "text-emerald-600 dark:text-emerald-400"
                            : "text-zinc-400"
                        }`}
                      >
                        {rt.available ? t("就绪", "Ready") : t("未检测到", "Missing")}
                      </span>
                    </div>
                  ))}
                </div>

                {store.connectors?.env_keys && (
                  <div className="mt-4">
                    <div className="mb-2 flex items-center gap-1.5 text-[11px] font-medium text-zinc-500">
                      <KeyRound className="h-3 w-3" />
                      {t("环境变量密钥（仅检测是否存在）", "API Keys (presence only)")}
                    </div>
                    <div className="flex flex-wrap gap-1.5">
                      {Object.entries(store.connectors.env_keys).map(([k, present]) => (
                        <span
                          key={k}
                          className={`rounded-md px-2 py-0.5 font-mono text-[10px] ${
                            present
                              ? "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300"
                              : "bg-zinc-100 text-zinc-400 dark:bg-zinc-950"
                          }`}
                        >
                          {k}: {present ? "SET" : "UNSET"}
                        </span>
                      ))}
                    </div>
                  </div>
                )}

                {/* Antigravity Host Session vs Active Workspace Project Binding */}
                {store.activeWorkspace && activeWorkspaceBinding && (
                  <div className="mt-4 rounded-xl border border-zinc-200/80 bg-zinc-50/80 p-3 dark:border-zinc-800 dark:bg-zinc-950/70">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex items-center gap-1.5">
                        {activeWorkspaceBinding.status === "mismatch" ? (
                          <AlertTriangle className="h-3.5 w-3.5 text-amber-500" />
                        ) : activeWorkspaceBinding.status === "unbound" ? (
                          <Unlink className="h-3.5 w-3.5 text-zinc-400" />
                        ) : (
                          <Link2 className="h-3.5 w-3.5 text-emerald-500" />
                        )}
                        <span className="text-[11px] font-semibold text-zinc-800 dark:text-zinc-200">
                          {t(
                            "Antigravity 会话与工作空间项目对应",
                            "Antigravity Session & Workspace Binding"
                          )}
                        </span>
                      </div>
                      <div className="flex items-center gap-1.5">
                        <button
                          type="button"
                          disabled={store.antigravityProjectsLoading}
                          onClick={() => void store.refreshAntigravityProjects()}
                          className="inline-flex items-center gap-1 rounded-md border border-zinc-200 bg-white px-2 py-0.5 text-[10px] font-medium text-zinc-600 transition hover:bg-zinc-50 disabled:opacity-50 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300"
                        >
                          <RefreshCw
                            className={`h-2.5 w-2.5 ${
                              store.antigravityProjectsLoading ? "animate-spin" : ""
                            }`}
                          />
                          {t("刷新", "Refresh")}
                        </button>
                        <button
                          type="button"
                          disabled={syncingProject}
                          onClick={() => void handleSyncActiveWorkspaceProject()}
                          className="inline-flex items-center gap-1 rounded-md bg-indigo-600 px-2 py-0.5 text-[10px] font-medium text-white transition hover:bg-indigo-500 disabled:opacity-50"
                        >
                          {syncingProject ? (
                            <Loader2 className="h-2.5 w-2.5 animate-spin" />
                          ) : (
                            <Sparkles className="h-2.5 w-2.5" />
                          )}
                          {t("一键同步", "Sync Project")}
                        </button>
                      </div>
                    </div>

                    <div className="mt-2.5 space-y-1.5 text-[11px]">
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-zinc-500 dark:text-zinc-400">
                          {t("宿主会话目录", "Host Workspace")}
                        </span>
                        <span
                          title={activeHostWorkspaceRoot ?? undefined}
                          className="max-w-[240px] truncate font-mono text-[10px] text-zinc-700 dark:text-zinc-300"
                        >
                          {activeHostWorkspaceRoot ?? t("未检测到", "Unknown")}
                        </span>
                      </div>
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-zinc-500 dark:text-zinc-400">
                          {t("宿主 Project ID", "Host Project ID")}
                        </span>
                        <span className="max-w-[240px] truncate font-mono text-[10px] text-zinc-700 dark:text-zinc-300">
                          {activeHostProjectId ?? "—"}
                        </span>
                      </div>
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-zinc-500 dark:text-zinc-400">
                          {t("当前工作空间", "Active Workspace")}
                        </span>
                        <span
                          title={activeWorkspaceBinding.normalizedRootPath}
                          className="max-w-[240px] truncate font-mono text-[10px] text-zinc-900 dark:text-zinc-100"
                        >
                          {store.activeWorkspace.name} ({activeWorkspaceBinding.normalizedRootPath})
                        </span>
                      </div>
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-zinc-500 dark:text-zinc-400">
                          {t("绑定 Project ID", "Bound Project ID")}
                        </span>
                        <span
                          className={`rounded-md px-1.5 py-0.5 font-mono text-[10px] font-medium ${
                            activeWorkspaceBinding.status === "bound" ||
                            activeWorkspaceBinding.status === "host_matched"
                              ? "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300"
                              : activeWorkspaceBinding.status === "mismatch"
                              ? "bg-amber-500/15 text-amber-700 dark:text-amber-300"
                              : "bg-zinc-200/70 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-400"
                          }`}
                        >
                          {activeWorkspaceBinding.boundProjectId ??
                            t(activeWorkspaceBinding.labelZh, activeWorkspaceBinding.labelEn)}
                        </span>
                      </div>
                    </div>

                    {(activeWorkspaceBinding.warningZh || activeWorkspaceBinding.warningEn) && (
                      <p className="mt-2 rounded-lg border border-amber-300/70 bg-amber-50/80 px-2.5 py-1.5 text-[10px] text-amber-800 dark:border-amber-500/35 dark:bg-amber-950/35 dark:text-amber-200">
                        {t(
                          activeWorkspaceBinding.warningZh ?? "",
                          activeWorkspaceBinding.warningEn ?? ""
                        )}
                      </p>
                    )}
                  </div>
                )}
              </section>

              <section className="overflow-hidden rounded-2xl border border-zinc-200/80 bg-white shadow-2xs dark:border-zinc-800 dark:bg-zinc-900">
                <div className="flex items-center gap-1.5 border-b border-zinc-200/80 px-4 py-3 dark:border-zinc-800">
                  <Lock className="h-3.5 w-3.5 text-amber-500" />
                  <h3 className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                    {t(`活跃文件租约 (${store.leases.length})`, `Active File Leases (${store.leases.length})`)}
                  </h3>
                </div>
                <div className="divide-y divide-zinc-200/70 dark:divide-zinc-800">
                  {store.leases.length === 0 && (
                    <div className="px-4 py-8 text-center text-xs text-zinc-400">
                      {t("当前无活跃文件租约。", "No active file leases.")}
                    </div>
                  )}
                  {store.leases.map((lease) => (
                    <div
                      key={lease.id}
                      className="flex items-center justify-between gap-2 px-4 py-2.5 text-xs"
                    >
                      <div className="min-w-0">
                        <div className="truncate font-mono text-[11px] font-medium text-amber-700 dark:text-amber-300">
                          {lease.glob_pattern}
                        </div>
                        <div className="truncate text-[11px] text-zinc-500">
                          {taskMap.get(lease.task_id)?.title ?? lease.task_id} · {lease.agent_id}
                        </div>
                      </div>
                      <button
                        type="button"
                        onClick={() => void handleReleaseLease(lease.id)}
                        className="shrink-0 rounded-lg px-2 py-1 text-[11px] font-medium text-rose-600 transition hover:bg-rose-500/10 dark:text-rose-400"
                      >
                        {t("释放", "Release")}
                      </button>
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
