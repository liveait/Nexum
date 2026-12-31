/**
 * Aggregate Dock-icon download progress (MOTRIX_REVIEW item 15, Wave 7).
 *
 * Pure so the rule is unit-testable: the ring shows one number for all active
 * downloads, and clears whenever there is nothing meaningful to show.
 */

/** The slice of a task the aggregation reads. */
export interface DockProgressTask {
  state: string;
  downloaded_bytes: number;
  total_bytes: number | null;
}

/**
 * Rounded mean percent (0–100) of the active downloads, or `null` when the Dock
 * ring should be cleared: the setting is off, nothing is downloading, or no
 * active download reports a usable total size (an indeterminate ring would be
 * noise, so the indicator stays away instead).
 */
export function aggregateDockProgress(
  enabled: boolean,
  tasks: readonly DockProgressTask[],
): number | null {
  if (!enabled) return null;
  const percents: number[] = [];
  for (const task of tasks) {
    if (task.state !== "Downloading") continue;
    const percent = taskPercent(task);
    if (percent !== null) percents.push(percent);
  }
  if (percents.length === 0) return null;
  const mean = percents.reduce((sum, value) => sum + value, 0) / percents.length;
  return Math.round(mean);
}

/** Clamped 0–100 percent for one task, or null when the size is unknown. */
function taskPercent(task: DockProgressTask): number | null {
  const { downloaded_bytes: downloaded, total_bytes: total } = task;
  if (total === null || !Number.isFinite(total) || total <= 0) return null;
  if (!Number.isFinite(downloaded)) return null;
  // Anomalous negative counts clamp to 0% rather than hiding the ring.
  return Math.min(100, Math.max(0, (downloaded / total) * 100));
}
