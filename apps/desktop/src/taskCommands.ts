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
