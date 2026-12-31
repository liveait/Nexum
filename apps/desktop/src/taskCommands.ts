type Invoke = <T>(command: string, args: Record<string, unknown>) => Promise<T>;

export type TaskCommand = "task_queue" | "task_pause" | "task_resume" | "task_remove";

export interface CreatedDownload {
  id: string;
  destination?: string;
}

interface AddDownloadOptions {
  created?: CreatedDownload | null;
  isCurrent?: () => boolean;
  onCreated?: (download: CreatedDownload) => void;
}

export interface FtpDownloadRequest {
  sourceUrl: string;
  filename: string;
  directory: string;
  pathMode: "login_relative" | "absolute";
  username?: string;
  password?: string;
}

export type AddDownloadResult =
  | { id: string; destination?: string; queued: true }
  | { id: string; destination?: string; queued: false; error: unknown };

export function invokeTaskCommand(invoke: Invoke, command: TaskCommand, taskId: string): Promise<boolean> {
  return invoke<boolean>(command, { taskId });
}

/** The backend chooses the connection, task ID and collision-safe destination. */
export async function addDownload(invoke: Invoke, source: string, filename: string, directory: string, options: AddDownloadOptions = {}): Promise<AddDownloadResult> {
  return queueCreatedDownload(invoke, () => invoke<CreatedDownload>("task_create", { source, filename, directory }), options);
}

export async function addFtpDownload(invoke: Invoke, request: FtpDownloadRequest, options: AddDownloadOptions = {}): Promise<AddDownloadResult> {
  return queueCreatedDownload(invoke, () => invoke<CreatedDownload>("task_create_ftp", { ...request }), options);
}

export interface BatchDownloadRequest {
  /** Stable caller-side key (e.g. the raw source-line index) tying a created task to its line across retries. */
  key: string;
  source: string;
  filename: string;
  directory: string;
}

export interface BatchDownloadResult {
  key: string;
  source: string;
  filename: string;
  /** The line's created task when one exists, so a failed queue step stays retryable without recreating. */
  created: CreatedDownload | null;
  queued: boolean;
  error?: unknown;
}

export interface BatchDownloadOptions {
  isCurrent?: () => boolean;
  /** Previously created tasks per key; a line with an entry only queues, never recreates. */
  created?: Record<string, CreatedDownload>;
  onCreated?: (key: string, created: CreatedDownload) => void;
}

/**
 * Creates and queues each request independently, in order. A line that fails
 * never blocks the others; a created-but-unqueued line keeps its task in
 * `options.created` (reported through `onCreated`) so a retry only queues it.
 * Stops attempting further lines once `isCurrent` turns false.
 */
export async function addDownloads(
  invoke: Invoke,
  requests: BatchDownloadRequest[],
  options: BatchDownloadOptions = {},
): Promise<BatchDownloadResult[]> {
  const results: BatchDownloadResult[] = [];
  for (const request of requests) {
    if (options.isCurrent && !options.isCurrent()) break;
    const created = options.created?.[request.key] ?? null;
    try {
      const result = await addDownload(invoke, request.source, request.filename, request.directory, {
        created,
        isCurrent: options.isCurrent,
        onCreated: (value) => { options.onCreated?.(request.key, value); },
      });
      results.push({
        key: request.key,
        source: request.source,
        filename: request.filename,
        created: { id: result.id, destination: result.destination },
        queued: result.queued,
        error: result.queued ? undefined : result.error,
      });
    } catch (error) {
      results.push({ key: request.key, source: request.source, filename: request.filename, created, queued: false, error });
    }
  }
  return results;
}

async function queueCreatedDownload(invoke: Invoke, create: () => Promise<CreatedDownload>, options: AddDownloadOptions): Promise<AddDownloadResult> {
  const ensureCurrent = () => {
    if (options.isCurrent && !options.isCurrent()) throw new Error("The download connection changed. Reopen Add Download to continue.");
  };
  ensureCurrent();
  const created = options.created ?? await create();
  if (!created || typeof created.id !== "string" || !created.id) throw new Error("The download could not be created. Try again.");
  ensureCurrent();
  options.onCreated?.(created);
  const { id, destination } = created;
  try {
    ensureCurrent();
    if (!await invokeTaskCommand(invoke, "task_queue", id)) throw new Error("Server did not queue the task. Try again.");
    return { id, destination, queued: true };
  } catch (error) {
    return { id, destination, queued: false, error };
  }
}
