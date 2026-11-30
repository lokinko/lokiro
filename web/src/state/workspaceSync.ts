import type { AuditEvent } from "../types";

export const DEFAULT_MAX_CACHED_AUDIT_EVENTS = 500;

/**
 * Merges incoming audit events for `workspaceId` with existing cached events for the same
 * workspace, deduplicating by `seq`, sorting chronologically, and keeping the latest tail window.
 * Events from other workspaces are always filtered out so workspace switches never cross-contaminate.
 */
export function mergeWorkspaceAuditEvents(
  existing: AuditEvent[],
  incoming: AuditEvent[],
  workspaceId: string,
  maxCached = DEFAULT_MAX_CACHED_AUDIT_EVENTS
): AuditEvent[] {
  const bySeq = new Map<number, AuditEvent>();
  for (const ev of existing) {
    if (ev.workspace_id === workspaceId) {
      bySeq.set(ev.seq, ev);
    }
  }
  for (const ev of incoming) {
    if (ev.workspace_id === workspaceId) {
      bySeq.set(ev.seq, ev);
    }
  }
  const sorted = Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
  return sorted.length > maxCached ? sorted.slice(sorted.length - maxCached) : sorted;
}

/**
 * Coordinates workspace switches, in-flight HTTP hydration generations, and monotonic audit
 * sequence tracking so stale callbacks from a previous workspace can never poison the load
 * generation, roll back `lastSeq`, or overwrite the newly selected workspace.
 */
export class WorkspaceSwitchCoordinator {
  activeWorkspaceId = "";
  hydratedWorkspaceId = "";
  switchGen = 0;
  loadGen = 0;
  lastSeq = 0;

  beginSwitch(wsId: string): { switchGen: number } {
    this.switchGen += 1;
    this.loadGen += 1;
    this.activeWorkspaceId = wsId;
    this.hydratedWorkspaceId = "";
    this.lastSeq = 0;
    return { switchGen: this.switchGen };
  }

  /**
   * Begins a workspace hydration load ONLY if `wsId` is still the active workspace.
   * Returns `null` without advancing `loadGen` when called for an already-abandoned workspace,
   * preventing a stale background action from invalidating the new workspace's in-flight load.
   */
  beginLoad(wsId: string): { loadGen: number; switchGen: number } | null {
    if (!wsId || this.activeWorkspaceId !== wsId) {
      return null;
    }
    this.loadGen += 1;
    return { loadGen: this.loadGen, switchGen: this.switchGen };
  }

  isLoadCurrent(wsId: string, loadGen: number, switchGen: number): boolean {
    return (
      this.activeWorkspaceId === wsId &&
      this.loadGen === loadGen &&
      this.switchGen === switchGen
    );
  }

  isWorkspaceCurrent(wsId: string, switchGen: number): boolean {
    return this.activeWorkspaceId === wsId && this.switchGen === switchGen;
  }

  /**
   * Records hydrated audit tail seq monotonically and marks `wsId` hydrated so the WebSocket
   * may connect using the returned `afterSeq` (never replaying from 0 on populated workspaces).
   */
  completeHydration(
    wsId: string,
    loadGen: number,
    switchGen: number,
    hydratedTailSeq: number
  ): { applied: boolean; afterSeq: number } {
    if (!this.isLoadCurrent(wsId, loadGen, switchGen)) {
      return { applied: false, afterSeq: this.lastSeq };
    }
    if (hydratedTailSeq > this.lastSeq) {
      this.lastSeq = hydratedTailSeq;
    }
    this.hydratedWorkspaceId = wsId;
    return { applied: true, afterSeq: this.lastSeq };
  }

  /**
   * Accepts an incoming live WS audit event only if it belongs to the currently active workspace.
   */
  acceptLiveEvent(ev: Pick<AuditEvent, "workspace_id" | "seq">): boolean {
    if (!this.activeWorkspaceId || ev.workspace_id !== this.activeWorkspaceId) {
      return false;
    }
    if (ev.seq > this.lastSeq) {
      this.lastSeq = ev.seq;
    }
    return true;
  }
}
