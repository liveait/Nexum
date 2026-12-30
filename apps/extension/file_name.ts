// Bare file-name helpers for the extension (ADR 0009 decision 6). The Server
// owns the download directory: the extension only submits a bare name and the
// Server resolves it inside its managed default directory. These checks mirror
// the Desktop client and are UX only — the Server re-validates every name.

/** Stable fallback when the URL carries no usable file name. */
export const FALLBACK_FILE_NAME = "download";

/** Mirrors the Desktop `isValidFileName` rules plus the Server's 255-byte cap. */
export function isSafeFileName(name: string): boolean {
  return (
    Boolean(name.trim()) &&
    name.trim() === name &&
    name !== "." &&
    name !== ".." &&
    new TextEncoder().encode(name).length <= 255 &&
    !/[\\/\u0000-\u001f\u007f\u202a-\u202e\u2066-\u2069]/.test(name)
  );
}

/**
 * Suggest a file name from the URL's last path segment, mirroring the Desktop
 * suggestion. Collision naming (`name (1).ext`) is the Server's job.
 */
export function suggestFileName(source: string): string {
  try {
    // Mirror the Desktop `isHttpSource` gate: the Server resolver requires an
    // explicit authority separator, so shorthand like "https:example.com"
    // falls back instead of naming a source task.create would reject. Hard
    // line breaks disqualify the source the same way.
    const value = source.trim();
    if (/[\r\n]/.test(source) || !/^https?:\/\//i.test(value)) {
      return FALLBACK_FILE_NAME;
    }
    const url = new URL(value);
    if (!url.hostname) return FALLBACK_FILE_NAME;
    if (url.pathname.endsWith("/")) return FALLBACK_FILE_NAME;
    const segments = url.pathname.split("/").filter(Boolean);
    const encoded = segments[segments.length - 1];
    if (!encoded) return FALLBACK_FILE_NAME;
    const name = decodeURIComponent(encoded);
    return isSafeFileName(name) ? name : FALLBACK_FILE_NAME;
  } catch {
    return FALLBACK_FILE_NAME;
  }
}