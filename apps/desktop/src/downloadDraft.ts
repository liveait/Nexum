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
