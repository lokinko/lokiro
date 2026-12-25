import type { AntigravityProjectInfo, Workspace, WorkspaceProjectBindingStatus } from "../types";

export function normalizeWorkingPath(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  let s = trimmed.replace(/\\/g, "/");
  let isUnc = false;

  if (s.startsWith("//?/")) {
    const rest = s.slice(4);
    isUnc = /^unc\//i.test(rest);
    s = isUnc ? rest.slice(4) : rest;
  } else if (s.startsWith("//") && !s.startsWith("///")) {
    isUnc = true;
    s = s.slice(2);
  }

  let kind: "unc" | "posix" | "drive_rooted" | "drive_relative" | "relative" = "relative";
  let drive = "";
  let remainder = s;
  if (isUnc || s.startsWith("/")) {
    kind = isUnc ? "unc" : "posix";
    remainder = s.replace(/^\/+/, "");
  } else if (/^[A-Za-z]:/.test(s)) {
    drive = s[0].toUpperCase();
    const rooted = s.length === 2 || s[2] === "/";
    kind = rooted ? "drive_rooted" : "drive_relative";
    remainder = rooted ? s.slice(3).replace(/^\/+/, "") : s.slice(2);
  }

  const segs: string[] = [];
  for (const seg of remainder.split("/")) {
    if (!seg || seg === ".") continue;
    if (seg === "..") {
      if (kind === "relative" || kind === "drive_relative") {
        if (segs.length > 0 && segs[segs.length - 1] !== "..") segs.pop();
        else segs.push("..");
      } else if (kind !== "unc" || segs.length > 2) segs.pop();
    } else segs.push(seg);
  }

  const joined = segs.join("/");
  if (kind === "unc") return `//${joined}`;
  if (kind === "posix") return joined ? `/${joined}` : "/";
  if (kind === "drive_rooted") return joined ? `${drive}:/${joined}` : `${drive}:/`;
  if (kind === "drive_relative") return joined ? `${drive}:${joined}` : `${drive}:`;
  return joined || ".";
}

export function workingPathKey(raw: string): string {
  const norm = normalizeWorkingPath(raw);
  return norm.startsWith("//") || /^[A-Za-z]:/.test(norm) ? norm.toLowerCase() : norm;
}

export function deriveWorkspaceNameFromPath(raw: string): string {
  const norm = normalizeWorkingPath(raw);
  if (!norm || norm === "/" || norm === "." || norm === "..") return "workspace";
  const trimmed = norm.replace(/\/+$/, "");
  if (/^[A-Za-z]:$/.test(trimmed)) return trimmed[0].toUpperCase();
  const parts = trimmed.split("/").filter((seg) => seg && seg !== "." && seg !== "..");
  const candidate = parts[parts.length - 1] ?? "";
  return !candidate ? "workspace" : /^[A-Za-z]:$/.test(candidate) ? candidate[0].toUpperCase() : candidate;
}

export function findWorkspaceByWorkingPath<T extends { root_path: string }>(workspaces: readonly T[], rawPath: string): T | undefined {
  const key = workingPathKey(rawPath);
  return key ? workspaces.find((ws) => workingPathKey(ws.root_path) === key) : undefined;
}

function safePercentDecode(input: string): string {
  try { return decodeURIComponent(input); } catch {
    return input.replace(/%([0-9A-Fa-f]{2})/g, (_m, hex: string) => String.fromCharCode(parseInt(hex, 16)));
  }
}

export function normalizeAntigravityProjectPath(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed || !/^file:\/\//i.test(trimmed)) return normalizeWorkingPath(trimmed);
  const after = trimmed.slice(7);
  const isLocal = /^localhost(\/|$)/i.test(after);
  const isUncHost = !after.startsWith("/") && !isLocal;
  const decoded = safePercentDecode(isLocal ? after.slice(9) || "/" : after).replace(/\\/g, "/");
  if (isUncHost) return normalizeWorkingPath(`//${decoded.replace(/^\/+/, "")}`);
  const noLead = decoded.replace(/^\/+/, "");
  return normalizeWorkingPath(/^[A-Za-z]:/.test(noLead) ? noLead : decoded);
}

export function antigravityProjectPathMatches(workspaceRoot: string, candidatePath: string): boolean {
  const left = workingPathKey(normalizeAntigravityProjectPath(workspaceRoot));
  return Boolean(left) && left === workingPathKey(normalizeAntigravityProjectPath(candidatePath));
}

export const ANTIGRAVITY_STANDALONE_PROJECT_ID = "outside-of-project";
export const CODEX_PROJECT_ID_PREFIX = "codex:";

export function isStandaloneAntigravityProjectId(raw?: string | null): boolean {
  const t = (raw ?? "").trim().toLowerCase();
  return t === ANTIGRAVITY_STANDALONE_PROJECT_ID || t === "standalone";
}

export function isCodexProjectId(raw?: string | null): boolean {
  const t = (raw ?? "").trim().toLowerCase();
  return t.length > CODEX_PROJECT_ID_PREFIX.length && t.startsWith(CODEX_PROJECT_ID_PREFIX);
}

export function getDiscoveredProjectProvider(proj: Pick<AntigravityProjectInfo, "id" | "provider">): "antigravity" | "codex" {
  return (proj.provider ?? "").trim().toLowerCase() === "codex" || isCodexProjectId(proj.id) ? "codex" : "antigravity";
}

export interface DerivedWorkspaceAntigravityBinding {
  status: WorkspaceProjectBindingStatus; normalizedRootPath: string;
  boundProjectId: string | null; boundProject: AntigravityProjectInfo | null;
  matchedProject: AntigravityProjectInfo | null; matchedProjects: AntigravityProjectInfo[];
  hostProjectId: string | null; hostWorkspaceRoot: string | null;
  labelZh: string; labelEn: string; warningZh: string | null; warningEn: string | null;
}

export function deriveWorkspaceAntigravityBinding(
  workspace: Pick<Workspace, "name" | "root_path" | "antigravity_project_id">,
  projects: readonly AntigravityProjectInfo[],
  hostProjectId?: string | null,
  hostWorkspaceRoot?: string | null
): DerivedWorkspaceAntigravityBinding {
  const cleanHostPid = hostProjectId?.trim() || null;
  const cleanHostRoot = hostWorkspaceRoot?.trim() ? normalizeAntigravityProjectPath(hostWorkspaceRoot) : null;
  const rawRoot = normalizeAntigravityProjectPath(workspace.root_path);
  const normRoot = rawRoot === "." && cleanHostRoot ? cleanHostRoot : rawRoot;
  const wsKey = workingPathKey(normRoot);
  const hostKey = cleanHostRoot ? workingPathKey(cleanHostRoot) : "";
  const boundPid = workspace.antigravity_project_id?.trim() || null;

  const matchesRoot = (p: AntigravityProjectInfo) => p.workspace_paths.some((c) => antigravityProjectPathMatches(normRoot, c));
  const matchedProjects = wsKey
    ? [...projects.filter((p) => getDiscoveredProjectProvider(p) === "antigravity" && matchesRoot(p)),
       ...projects.filter((p) => getDiscoveredProjectProvider(p) === "codex" && !p.remote_host && matchesRoot(p))]
    : [];
  const matchedProject = matchedProjects[0] ?? null;
  const boundProject = boundPid ? projects.find((p) => p.id === boundPid) ?? null : null;
  const isHostSame = Boolean(hostKey && wsKey && hostKey === wsKey);
  const isCrossHost = Boolean(hostKey && wsKey && hostKey !== wsKey);

  let status: WorkspaceProjectBindingStatus = "unbound", labelZh = "未绑定项目", labelEn = "Unbound";
  let warningZh: string | null = null, warningEn: string | null = null;

  if (boundPid) {
    if (isStandaloneAntigravityProjectId(boundPid)) {
      status = "bound"; labelZh = "独立工作区会话 (outside-of-project)"; labelEn = "Standalone (outside-of-project)";
    } else {
      const isCodex = isCodexProjectId(boundPid);
      const pathConflict = Boolean(boundProject && (!isCodex || !boundProject.remote_host) && boundProject.workspace_paths.length > 0 && !matchesRoot(boundProject));
      const wrongHost = !isCodex && Boolean(isCrossHost && cleanHostPid && cleanHostPid === boundPid && matchedProject?.id !== boundPid);
      if (pathConflict || wrongHost) {
        status = "mismatch"; labelZh = "项目路径失配"; labelEn = "Project Mismatch";
        const sZh = matchedProject ? `检测到路径匹配的对话项目「${matchedProject.name}」(${matchedProject.id})，可一键同步。` : "请重新绑定与该路径对应的对话项目 ID（或使用独立工作区会话 `outside-of-project`）。";
        const sEn = matchedProject ? `Found matching project "${matchedProject.name}" (${matchedProject.id}) — click Sync to bind it.` : "Rebind to the matching project ID or switch to standalone (`outside-of-project`) mode.";
        warningZh = `工作区「${workspace.name}」(${normRoot}) 当前绑定的${isCodex ? " Codex 项目" : "项目"} ${boundPid} 与其目录不对应。${sZh}`;
        warningEn = `Workspace "${workspace.name}" (${normRoot}) is bound to ${isCodex ? "Codex project" : "project"} ${boundPid}, which targets a different path. ${sEn}`;
      } else {
        status = "bound";
        const name = boundProject?.name ?? (isCodex ? boundPid.slice(CODEX_PROJECT_ID_PREFIX.length) : boundPid);
        labelZh = isCodex ? `已绑定 Codex: ${name}` : `已绑定 ${name}`;
        labelEn = isCodex ? `Bound (Codex): ${name}` : `Bound: ${name}`;
      }
    }
  } else if (isHostSame && cleanHostPid) {
    status = "host_matched"; labelZh = "宿主会话一致"; labelEn = "Host Matched";
  } else if (isCrossHost) {
    if (cleanHostPid) {
      status = "mismatch"; labelZh = "与宿主项目不匹配"; labelEn = "Host Mismatch";
      const sZh = matchedProject ? `已发现同路径项目「${matchedProject.name}」(${matchedProject.id})，点击一键同步即可绑定。` : "运行任务时将自动使用独立工作区会话 (`outside-of-project`)，也可在 Antigravity / Codex 中打开该目录或点击一键同步/绑定。";
      const sEn = matchedProject ? `Matched project "${matchedProject.name}" (${matchedProject.id}) is ready — click Sync to bind it.` : "Lokiro runs custom directories in standalone (`outside-of-project`) mode automatically, or click Sync/Bind to save standalone or an explicit project ID.";
      warningZh = `工作区「${workspace.name}」(${normRoot}) 与当前宿主会话 (${cleanHostRoot ?? "host"} / ${cleanHostPid}) 路径不同且尚未绑定。${sZh}`;
      warningEn = `Workspace "${workspace.name}" (${normRoot}) differs from host session (${cleanHostRoot ?? "host"} / ${cleanHostPid}) and is unbound. ${sEn}`;
    } else {
      warningZh = `工作区「${workspace.name}」(${normRoot}) 与宿主目录不同且尚未绑定 Antigravity / Codex 对话项目。`;
      warningEn = `Workspace "${workspace.name}" (${normRoot}) differs from host directory and has no bound Antigravity / Codex project.`;
    }
  }

  return { status, normalizedRootPath: normRoot, boundProjectId: boundPid, boundProject, matchedProject, matchedProjects, hostProjectId: cleanHostPid, hostWorkspaceRoot: cleanHostRoot, labelZh, labelEn, warningZh, warningEn };
}
