/**
 * Cross-platform working path normalization, canonical comparison keys,
 * and workspace lookup utilities matching Lokiro's backend rules.
 *
 * Core invariant:
 *   Workspace = normalized working path (`root_path`), so tasks created for
 *   equivalent path spellings (e.g. `D:\Repo\App\`, `d:/repo/app`, `\\?\D:\Repo\App`)
 *   always map to the exact same Workspace.
 */

export function normalizeWorkingPath(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";

  let s = trimmed.replace(/\\/g, "/");
  let isUnc = false;

  if (s.startsWith("//?/")) {
    const rest = s.slice(4);
    if (rest.length >= 4 && rest.slice(0, 3).toLowerCase() === "unc" && rest[3] === "/") { isUnc = true; s = rest.slice(4); } else { s = rest; }
  } else if (s.startsWith("//") && !s.startsWith("///")) {
    isUnc = true;
    s = s.slice(2);
  }

  type RootKind = | { kind: "unc" }
    | { kind: "posix" }
    | { kind: "drive_rooted"; drive: string }
    | { kind: "drive_relative"; drive: string }
    | { kind: "relative" };

  let root: RootKind;
  let remainder: string;

  if (isUnc) {
    root = { kind: "unc" };
    remainder = s.replace(/^\/+/, "");
  } else if (s.startsWith("/")) {
    root = { kind: "posix" };
    remainder = s.replace(/^\/+/, "");
  } else if (/^[A-Za-z]:/.test(s)) {
    const drive = s[0].toUpperCase();
    if (s.length === 2) {
      root = { kind: "drive_rooted", drive };
      remainder = "";
    } else if (s[2] === "/") {
      root = { kind: "drive_rooted", drive };
      remainder = s.slice(3).replace(/^\/+/, "");
    } else {
      root = { kind: "drive_relative", drive };
      remainder = s.slice(2);
    }
  } else {
    root = { kind: "relative" };
    remainder = s;
  }

  const segments: string[] = [];
  for (const seg of remainder.split("/")) {
    if (!seg || seg === ".") continue;
    if (seg === "..") {
      if (root.kind === "relative" || root.kind === "drive_relative") {
        if (segments.length > 0 && segments[segments.length - 1] !== "..") { segments.pop(); } else { segments.push(".."); }
      } else if (root.kind === "unc") {
        if (segments.length > 2) { segments.pop(); }
      } else { segments.pop(); }
    } else { segments.push(seg); }
  }

  switch (root.kind) {
    case "unc":
      return `//${segments.join("/")}`;
    case "posix":
      return segments.length === 0 ? "/" : `/${segments.join("/")}`;
    case "drive_rooted":
      return segments.length === 0 ? `${root.drive}:/` : `${root.drive}:/${segments.join("/")}`;
    case "drive_relative":
      return segments.length === 0 ? `${root.drive}:` : `${root.drive}:${segments.join("/")}`;
    case "relative": return segments.length === 0 ? "." : segments.join("/");
  }
}

function isWindowsCaseInsensitivePath(normalized: string): boolean {
  return normalized.startsWith("//") || /^[A-Za-z]:/.test(normalized);
}

/**
 * Canonical comparison key for workspace grouping.
 * Case-insensitive for Windows drive & UNC paths; case-sensitive for POSIX paths.
 */
export function workingPathKey(raw: string): string { const normalized = normalizeWorkingPath(raw); return isWindowsCaseInsensitivePath(normalized) ? normalized.toLowerCase() : normalized; }

/**
 * Derives a default workspace display name from a working path's directory basename.
 */
export function deriveWorkspaceNameFromPath(raw: string): string {
  const norm = normalizeWorkingPath(raw);
  if (!norm || norm === "/" || norm === "." || norm === "..") { return "workspace"; }

  const trimmed = norm.replace(/\/+$/, "");
  if (/^[A-Za-z]:$/.test(trimmed)) { return trimmed[0].toUpperCase(); }

  const parts = trimmed.split("/").filter((seg) => seg && seg !== "." && seg !== "..");
  const candidate = parts.length > 0 ? parts[parts.length - 1] : "";
  if (!candidate) return "workspace";
  if (/^[A-Za-z]:$/.test(candidate)) return candidate[0].toUpperCase();
  return candidate;
}

import type { AntigravityProjectInfo, Workspace, WorkspaceProjectBindingStatus } from "../types";

/**
 * Finds an existing workspace whose normalized `root_path` matches `rawPath`.
 */
export function findWorkspaceByWorkingPath<T extends { root_path: string }>(workspaces: readonly T[], rawPath: string): T | undefined { const key = workingPathKey(rawPath); if (!key) return undefined; return workspaces.find((ws) => workingPathKey(ws.root_path) === key); }

function safePercentDecode(input: string): string {
  try { return decodeURIComponent(input); } catch { return input.replace(/%([0-9A-Fa-f]{2})/g, (_m, hex: string) => String.fromCharCode(parseInt(hex, 16))); }
}

/**
 * Normalizes a filesystem path or `file://` / `file:///` URI reported by Antigravity
 * into Lokiro's canonical lexical working path format.
 */
export function normalizeAntigravityProjectPath(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";

  let candidate = trimmed;
  if (/^file:\/\//i.test(trimmed)) {
    const afterScheme = trimmed.slice(7);
    let isUncHost = false;
    let body = afterScheme;

    if (afterScheme.startsWith("/")) {
      isUncHost = false;
      body = afterScheme;
    } else if (/^localhost\//i.test(afterScheme)) {
      isUncHost = false;
      body = afterScheme.slice(9);
    } else if (/^localhost$/i.test(afterScheme)) {
      isUncHost = false;
      body = "/";
    } else { isUncHost = true; body = afterScheme; }

    const decoded = safePercentDecode(body).replace(/\\/g, "/");
    if (isUncHost) {
      candidate = `//${decoded.replace(/^\/+/, "")}`;
    } else {
      const withoutLeading = decoded.replace(/^\/+/, "");
      if (/^[A-Za-z]:/.test(withoutLeading)) { candidate = withoutLeading; } else { candidate = decoded; }
    }
  }

  return normalizeWorkingPath(candidate);
}

/**
 * Strict exact canonical path-key comparison between a workspace root and an Antigravity
 * project path. Parent/child directories (e.g. `coding_space` vs `coding_space/lokiro`)
 * never false-match by prefix.
 */
export function antigravityProjectPathMatches(workspaceRoot: string, candidatePath: string): boolean { const left = workingPathKey(normalizeAntigravityProjectPath(workspaceRoot)); const right = workingPathKey(normalizeAntigravityProjectPath(candidatePath)); return Boolean(left) && left === right; }

export const ANTIGRAVITY_STANDALONE_PROJECT_ID = "outside-of-project";
export const CODEX_PROJECT_ID_PREFIX = "codex:";

export function isStandaloneAntigravityProjectId(raw?: string | null): boolean { const trimmed = (raw ?? "").trim().toLowerCase(); return trimmed === ANTIGRAVITY_STANDALONE_PROJECT_ID || trimmed === "standalone"; }

export function isCodexProjectId(raw?: string | null): boolean {
  const trimmed = (raw ?? "").trim().toLowerCase();
  return trimmed.length > CODEX_PROJECT_ID_PREFIX.length && trimmed.startsWith(CODEX_PROJECT_ID_PREFIX);
}

export function getDiscoveredProjectProvider(proj: Pick<AntigravityProjectInfo, "id" | "provider">): "antigravity" | "codex" {
  const p = (proj.provider ?? "").trim().toLowerCase();
  if (p === "codex" || isCodexProjectId(proj.id)) return "codex";
  return "antigravity";
}

export interface DerivedWorkspaceAntigravityBinding {
  status: WorkspaceProjectBindingStatus;
  normalizedRootPath: string;
  boundProjectId: string | null;
  boundProject: AntigravityProjectInfo | null;
  matchedProject: AntigravityProjectInfo | null;
  matchedProjects: AntigravityProjectInfo[];
  hostProjectId: string | null;
  hostWorkspaceRoot: string | null;
  labelZh: string;
  labelEn: string;
  warningZh: string | null;
  warningEn: string | null;
}

/**
 * Purely derives a workspace's Antigravity/Codex Project binding status, matched project(s),
 * and bilingual guidance messages from workspace metadata + discovered projects + host session.
 */
export function deriveWorkspaceAntigravityBinding(
  workspace: Pick<Workspace, "name" | "root_path" | "antigravity_project_id">,
  projects: readonly AntigravityProjectInfo[], hostProjectId?: string | null,
  hostWorkspaceRoot?: string | null
): DerivedWorkspaceAntigravityBinding {
  const cleanHostPid = hostProjectId?.trim() || null;
  const cleanHostRoot = hostWorkspaceRoot?.trim() ? normalizeAntigravityProjectPath(hostWorkspaceRoot) : null;
  const rawNormRoot = normalizeAntigravityProjectPath(workspace.root_path);
  // Treat legacy relative `.` workspace root as matching the host server working directory when known.
  const effectiveNormRoot = rawNormRoot === "." && cleanHostRoot ? cleanHostRoot : rawNormRoot;

  const wsKey = workingPathKey(effectiveNormRoot);
  const hostKey = cleanHostRoot ? workingPathKey(cleanHostRoot) : "";
  const boundPid = workspace.antigravity_project_id?.trim() || null;

  const matchedAntigravityProjects = wsKey
    ? projects.filter(
        (proj) =>
          getDiscoveredProjectProvider(proj) === "antigravity" &&
          proj.workspace_paths.some((candidate) => antigravityProjectPathMatches(effectiveNormRoot, candidate))
      )
    : [];
  const matchedCodexProjects = wsKey
    ? projects.filter(
        (proj) =>
          getDiscoveredProjectProvider(proj) === "codex" &&
          !proj.remote_host &&
          proj.workspace_paths.some((candidate) => antigravityProjectPathMatches(effectiveNormRoot, candidate))
      )
    : [];
  const matchedProjects = [...matchedAntigravityProjects, ...matchedCodexProjects];
  const matchedProject = matchedProjects[0] ?? null;

  const boundProject = boundPid ? projects.find((proj) => proj.id === boundPid) ?? null : null;

  const isHostSame = Boolean(hostKey && wsKey && hostKey === wsKey);
  const isCrossHost = Boolean(hostKey && wsKey && hostKey !== wsKey);

  let status: WorkspaceProjectBindingStatus;
  let labelZh: string;
  let labelEn: string;
  let warningZh: string | null = null;
  let warningEn: string | null = null;

  if (boundPid) {
    if (isStandaloneAntigravityProjectId(boundPid)) {
      status = "bound";
      labelZh = "独立工作区会话 (outside-of-project)";
      labelEn = "Standalone (outside-of-project)";
    } else if (isCodexProjectId(boundPid)) {
      const boundPathConflicts = Boolean(
        boundProject &&
          !boundProject.remote_host &&
          boundProject.workspace_paths.length > 0 &&
          !boundProject.workspace_paths.some((candidate) => antigravityProjectPathMatches(effectiveNormRoot, candidate))
      );
      if (boundPathConflicts) {
        status = "mismatch";
        labelZh = "项目路径失配";
        labelEn = "Project Mismatch";
        const suggestZh = matchedProject ? `检测到路径匹配的对话项目「${matchedProject.name}」(${matchedProject.id})，可一键同步。` : "请重新绑定与该路径对应的对话项目 ID（或使用独立工作区会话 `outside-of-project`）。";
        const suggestEn = matchedProject ? `Found matching project "${matchedProject.name}" (${matchedProject.id}) — click Sync to bind it.` : "Rebind to the matching project ID or switch to standalone (`outside-of-project`) mode.";
        warningZh = `工作区「${workspace.name}」(${effectiveNormRoot}) 当前绑定的 Codex 项目 ${boundPid} 与其目录不对应。${suggestZh}`;
        warningEn = `Workspace "${workspace.name}" (${effectiveNormRoot}) is bound to Codex project ${boundPid}, which targets a different path. ${suggestEn}`;
      } else {
        status = "bound";
        const displayName = boundProject?.name ?? boundPid.slice(CODEX_PROJECT_ID_PREFIX.length);
        labelZh = `已绑定 Codex: ${displayName}`;
        labelEn = `Bound (Codex): ${displayName}`;
      }
    } else {
      const boundPathConflicts = Boolean(
        boundProject &&
          boundProject.workspace_paths.length > 0 &&
          !boundProject.workspace_paths.some((candidate) => antigravityProjectPathMatches(effectiveNormRoot, candidate))
      );
      const boundToWrongHost = Boolean(isCrossHost && cleanHostPid && cleanHostPid === boundPid && matchedProject?.id !== boundPid);

      if (boundPathConflicts || boundToWrongHost) {
        status = "mismatch";
        labelZh = "项目路径失配";
        labelEn = "Project Mismatch";
        const suggestZh = matchedProject ? `检测到路径匹配的对话项目「${matchedProject.name}」(${matchedProject.id})，可一键同步。` : "请重新绑定与该路径对应的对话项目 ID（或使用独立工作区会话 `outside-of-project`）。";
        const suggestEn = matchedProject ? `Found matching project "${matchedProject.name}" (${matchedProject.id}) — click Sync to bind it.` : "Rebind to the matching project ID or switch to standalone (`outside-of-project`) mode.";
        warningZh = `工作区「${workspace.name}」(${effectiveNormRoot}) 当前绑定的项目 ${boundPid} 与其目录不对应。${suggestZh}`;
        warningEn = `Workspace "${workspace.name}" (${effectiveNormRoot}) is bound to project ${boundPid}, which targets a different path. ${suggestEn}`;
      } else {
        status = "bound";
        const displayName = boundProject?.name ?? boundPid;
        labelZh = `已绑定 ${displayName}`;
        labelEn = `Bound: ${displayName}`;
      }
    }
  } else if (isHostSame) {
    if (cleanHostPid) { status = "host_matched"; labelZh = "宿主会话一致"; labelEn = "Host Matched"; } else { status = "unbound"; labelZh = "未绑定项目"; labelEn = "Unbound"; }
  } else if (isCrossHost) {
    if (cleanHostPid) {
      status = "mismatch";
      labelZh = "与宿主项目不匹配";
      labelEn = "Host Mismatch";
      const suggestZh = matchedProject ? `已发现同路径项目「${matchedProject.name}」(${matchedProject.id})，点击一键同步即可绑定。` : "运行任务时将自动使用独立工作区会话 (`outside-of-project`)，也可在 Antigravity / Codex 中打开该目录或点击一键同步/绑定。";
      const suggestEn = matchedProject ? `Matched project "${matchedProject.name}" (${matchedProject.id}) is ready — click Sync to bind it.`
        : "Lokiro runs custom directories in standalone (`outside-of-project`) mode automatically, or click Sync/Bind to save standalone or an explicit project ID.";
      warningZh = `工作区「${workspace.name}」(${effectiveNormRoot}) 与当前宿主会话 (${cleanHostRoot ?? "host"} / ${cleanHostPid}) 路径不同且尚未绑定。${suggestZh}`;
      warningEn = `Workspace "${workspace.name}" (${effectiveNormRoot}) differs from host session (${cleanHostRoot ?? "host"} / ${cleanHostPid}) and is unbound. ${suggestEn}`;
    } else {
      status = "unbound";
      labelZh = "未绑定项目";
      labelEn = "Unbound";
      warningZh = `工作区「${workspace.name}」(${effectiveNormRoot}) 与宿主目录不同且尚未绑定 Antigravity / Codex 对话项目。`;
      warningEn = `Workspace "${workspace.name}" (${effectiveNormRoot}) differs from host directory and has no bound Antigravity / Codex project.`;
    }
  } else { status = "unbound"; labelZh = "未绑定项目"; labelEn = "Unbound"; }

  return { status, normalizedRootPath: effectiveNormRoot, boundProjectId: boundPid, boundProject, matchedProject, matchedProjects, hostProjectId: cleanHostPid, hostWorkspaceRoot: cleanHostRoot, labelZh, labelEn, warningZh, warningEn };
}
