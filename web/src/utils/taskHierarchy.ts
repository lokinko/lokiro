export interface HierarchyTaskRef {
  id: string;
  parent_task_id?: string | null;
}

export interface HierarchyEdgeRef {
  from_task_id: string;
  to_task_id: string;
}

/**
 * Computes the deterministic, cycle-safe cascade deletion set starting from `rootTaskId`.
 *
 * Mirrors `collect_cascade_delete_task_ids` in `crates/lokiro-store/src/repo.rs`:
 * starting from `deleteSet = new Set([rootTaskId])`, repeatedly adds any task `t` where:
 * - `t.parent_task_id` is in `deleteSet`, OR
 * - `!t.parent_task_id` and `t` has at least one non-self-loop incoming edge
 *   `from_task_id -> t.id` and every non-self-loop incoming parent is in `deleteSet`.
 */
export function collectCascadeDeleteTaskIds(
  rootTaskId: string,
  tasks: ReadonlyArray<HierarchyTaskRef>,
  edges: ReadonlyArray<HierarchyEdgeRef>
): string[] {
  const incomingParents = new Map<string, Set<string>>();
  for (const edge of edges) {
    if (edge.from_task_id === edge.to_task_id) continue;
    let parents = incomingParents.get(edge.to_task_id);
    if (!parents) {
      parents = new Set<string>();
      incomingParents.set(edge.to_task_id, parents);
    }
    parents.add(edge.from_task_id);
  }

  const deleteSet = new Set<string>([rootTaskId]);
  const ordered: string[] = [rootTaskId];

  let changed = true;
  while (changed) {
    changed = false;
    for (const task of tasks) {
      if (deleteSet.has(task.id)) continue;
      let shouldDelete = false;
      if (task.parent_task_id) {
        shouldDelete = deleteSet.has(task.parent_task_id);
      } else {
        const parents = incomingParents.get(task.id);
        if (parents && parents.size > 0) {
          shouldDelete = true;
          for (const parentId of parents) {
            if (!deleteSet.has(parentId)) {
              shouldDelete = false;
              break;
            }
          }
        }
      }
      if (shouldDelete) {
        deleteSet.add(task.id);
        ordered.push(task.id);
        changed = true;
      }
    }
  }

  return ordered;
}

/**
 * Returns the number of descendant tasks that would be cascade-deleted along with `rootTaskId`.
 */
export function countCascadeDescendants(
  rootTaskId: string,
  tasks: ReadonlyArray<HierarchyTaskRef>,
  edges: ReadonlyArray<HierarchyEdgeRef>
): number {
  return Math.max(0, collectCascadeDeleteTaskIds(rootTaskId, tasks, edges).length - 1);
}
