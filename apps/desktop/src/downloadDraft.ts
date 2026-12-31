export type DownloadProtocol = "http" | "ftp";
export type FtpAuthenticationMode = "anonymous" | "password";
export type FtpPathMode = "login_relative" | "absolute";

export type FtpCreateValidationError =
  | "FTP preview is unavailable on this Server."
  | "Enter an FTP username."
  | "Enter an FTP password."
  | "FTP passwords require a verified TLS Server connection.";

interface FtpCreateValidationInput {
  taskAlreadyCreated: boolean;
  previewAvailable: boolean;
  authentication: FtpAuthenticationMode;
  username: string;
  password: string;
  verifiedTls: boolean;
}

export function ftpCreateValidationError(input: FtpCreateValidationInput): FtpCreateValidationError | null {
  if (input.taskAlreadyCreated) return null;
  if (!input.previewAvailable) return "FTP preview is unavailable on this Server.";
  if (input.authentication === "password" && !input.username.trim()) return "Enter an FTP username.";
  if (input.authentication === "password" && !input.password) return "Enter an FTP password.";
  if (input.authentication === "password" && !input.verifiedTls) return "FTP passwords require a verified TLS Server connection.";
  return null;
}

/** Suggest a filename from the URL path. Response headers may name it differently. */
export function suggestedFileName(source: string, protocol: DownloadProtocol = "http"): string {
  if (protocol === "ftp" ? !isFtpSource(source) : !isHttpSource(source)) return "";
  try {
    const url = new URL(source.trim());
    if (protocol === "ftp" ? url.protocol !== "ftp:" : url.protocol !== "http:" && url.protocol !== "https:") return "";
    if (url.pathname.endsWith("/")) return "";
    const segments = url.pathname.split("/").filter(Boolean);
    const encoded = segments[segments.length - 1];
    if (!encoded) return "";
    const name = decodeURIComponent(encoded);
    return isValidFileName(name) ? name : "";
  } catch {
    return "";
  }
}

export function isHttpSource(source: string): boolean {
  if (hasHardLineBreak(source)) return false;
  const value = source.trim();
  // The Server resolver requires an explicit authority separator. URL alone
  // accepts shorthand such as "https:example.com", which task.create rejects.
  if (!/^https?:\/\//i.test(value)) return false;
  const authority = value.slice(value.indexOf("://") + 3).split(/[/?#]/, 1)[0];
  if (!authority || authority.startsWith(":")) return false;
  try {
    const url = new URL(value);
    return (url.protocol === "http:" || url.protocol === "https:") && Boolean(url.hostname);
  } catch {
    return false;
  }
}

export function isFtpSource(source: string): boolean {
  if (hasHardLineBreak(source)) return false;
  const value = source.trim();
  if (!/^ftp:\/\//i.test(value) || value.includes("\\") || value.includes("?") || value.includes("#")) return false;
  try {
    const authority = value.slice(value.indexOf("://") + 3).split("/", 1)[0];
    if (authority.includes("@")) return false;
    const url = new URL(value);
    if (url.protocol !== "ftp:" || !url.hostname || url.username || url.password || !url.pathname || url.pathname.endsWith("/")) return false;
    const segments = url.pathname.split("/").filter(Boolean);
    if (segments.length === 0) return false;
    const decoded = segments.map((segment) => decodeURIComponent(segment));
    return decoded.every((segment) => segment !== "." && segment !== ".." && !segment.includes("/") && !segment.includes("\\") && !segment.split("").some((character) => /[\u0000-\u001f\u007f]/.test(character)));
  } catch {
    return false;
  }
}

export function isValidFileName(name: string): boolean {
  return Boolean(name.trim())
    && name.trim() === name
    && name !== "."
    && name !== ".."
    && !/[\\/\u0000-\u001f\u007f\u202a-\u202e\u2066-\u2069]/.test(name);
}

/** Soft wrapping is visual only; one task still accepts exactly one URL. */
export function hasHardLineBreak(source: string): boolean {
  return /[\r\n]/.test(source);
}

export interface SourceLine {
  /** Raw textarea line index (0-based, blank lines included); keys per-line progress and created-task records so they survive retry submits. */
  index: number;
  /** Trimmed, non-empty URL text. */
  url: string;
}

/** Splits the source textarea into non-empty trimmed lines, keeping raw line indices. */
export function parseSourceLines(source: string): SourceLine[] {
  return source
    .split(/\r?\n/)
    .map((url, index) => ({ index, url: url.trim() }))
    .filter((line) => line.url.length > 0);
}

function splitFileNameStem(name: string): { stem: string; extension: string } {
  const dot = name.lastIndexOf(".");
  // A leading dot starts a hidden file's name, a trailing dot is not an extension.
  if (dot <= 0 || dot === name.length - 1) return { stem: name, extension: "" };
  return { stem: name.slice(0, dot), extension: name.slice(dot) };
}

/** Sequential name for a link: its own suggested stem (or "download") with the 1-based position before the extension. */
export function numberedFileName(name: string, position: number): string {
  const { stem, extension } = splitFileNameStem(name);
  return `${stem || "download"}-${position}${extension}`;
}

/**
 * Effective filename per parsed line. An explicit per-line override always wins
 * (keyed by URL, so inserting or deleting a line never migrates the name onto a
 * different URL; it survives numbering and partial failures); with numbering on,
 * lines without an override get `{stem}-{position}`; otherwise the URL suggestion,
 * which may be empty and then needs manual input.
 */
export function batchFileNames(
  lines: SourceLine[],
  overrides: Record<string, string>,
  numbering: boolean,
): string[] {
  return lines.map((line, position) => {
    const override = overrides[line.url];
    if (override !== undefined && override.length > 0) return override;
    const suggested = suggestedFileName(line.url);
    return numbering ? numberedFileName(suggested || "download", position + 1) : suggested;
  });
}
