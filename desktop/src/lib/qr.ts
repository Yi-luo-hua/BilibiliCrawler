/**
 * Normalizes a QR login image payload from the backend into a browser-safe
 * `<img src>` URL. Supports PNG data URLs (`data:image/png;base64,...`),
 * SVG data URLs (`data:image/svg+xml;base64,...` or UTF-8), and raw `<svg>`
 * markup while rejecting unsafe schemes.
 */
export function normalizeQrImageSrc(image: unknown): string {
  if (typeof image !== "string") return "";
  const trimmed = image.trim();
  if (!trimmed) return "";

  const base64Prefixes = [
    "data:image/png;base64,",
    "data:image/svg+xml;base64,",
    "data:image/jpeg;base64,",
    "data:image/webp;base64,",
  ];
  for (const prefix of base64Prefixes) {
    if (trimmed.startsWith(prefix)) {
      return trimmed.slice(prefix.length).trim() ? trimmed : "";
    }
  }

  if (trimmed.startsWith("data:image/svg+xml")) {
    const comma = trimmed.indexOf(",");
    if (comma === -1) return "";
    const payload = trimmed.slice(comma + 1);
    if (!payload) return "";
    if (payload.includes("<svg")) {
      return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(payload)}`;
    }
    return trimmed;
  }

  if (trimmed.startsWith("<svg")) {
    return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(trimmed)}`;
  }

  return "";
}
