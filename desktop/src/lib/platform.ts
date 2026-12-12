import type { Platform, PlatformSelection } from "../types";

const DOUYIN_HOSTS = new Set([
  "www.douyin.com",
  "m.douyin.com",
  "v.douyin.com",
  "iesdouyin.com",
  "www.iesdouyin.com",
]);

const BILIBILI_EXACT_HOSTS = new Set(["bilibili.com", "b23.tv"]);

const HTTP_URL_REGEX = /https?:\/\/[A-Za-z0-9._~:/?#[\]@!$&'()*+,;=%-]+/gi;
const BARE_DOUYIN_HOST_REGEX =
  /(?:^|[\s，。；：、（）【】"'<>])(www\.douyin\.com|m\.douyin\.com|v\.douyin\.com|www\.iesdouyin\.com|iesdouyin\.com)(?=[/?#:\s，。；：、（）【】"'<>]|$)/i;
const BARE_BILIBILI_HOST_REGEX =
  /(?:^|[\s，。；：、（）【】"'<>])(?:(?:www\.|m\.|t\.|space\.)?bilibili\.com|b23\.tv)(?=[/?#:\s，。；：、（）【】"'<>]|$)/i;
const BILIBILI_BVID_REGEX = /(?:^|[^A-Za-z0-9])bv[A-Za-z0-9]{10}(?=$|[^A-Za-z0-9])/i;
const BILIBILI_AVID_REGEX = /(?:^|[^A-Za-z0-9])av\d+(?=$|[^A-Za-z0-9])/i;
const BILIBILI_CVID_REGEX = /(?:^|[^A-Za-z0-9])cv\d+(?=$|[^A-Za-z0-9])/i;

function extractUrlHostnames(input: string): string[] {
  const hostnames: string[] = [];
  for (const match of input.matchAll(HTTP_URL_REGEX)) {
    const candidate = match[0].replace(/[),.;!?]+$/, "");
    try {
      const parsed = new URL(candidate);
      hostnames.push(parsed.hostname.toLowerCase());
    } catch {
      // Ignore malformed URL fragments and continue checking other candidates.
    }
  }
  return hostnames;
}

function isBilibiliHost(hostname: string): boolean {
  return BILIBILI_EXACT_HOSTS.has(hostname) || hostname.endsWith(".bilibili.com");
}

/**
 * Detect target comment platform from user input or share text.
 * Douyin hosts are checked before scanning for Bilibili BV/av tokens so
 * Douyin URLs containing `av123` in query parameters never route to Bilibili.
 */
export function detectCommentPlatform(input: string): Platform | null {
  const trimmed = input.trim();
  if (!trimmed) return null;

  const urlHostnames = extractUrlHostnames(trimmed);
  if (urlHostnames.some((host) => DOUYIN_HOSTS.has(host))) {
    return "douyin";
  }
  if (!urlHostnames.length && BARE_DOUYIN_HOST_REGEX.test(trimmed)) {
    return "douyin";
  }

  if (urlHostnames.some(isBilibiliHost)) {
    return "bilibili";
  }
  if (!urlHostnames.length && BARE_BILIBILI_HOST_REGEX.test(trimmed)) {
    return "bilibili";
  }
  if (
    BILIBILI_BVID_REGEX.test(trimmed) ||
    BILIBILI_AVID_REGEX.test(trimmed) ||
    BILIBILI_CVID_REGEX.test(trimmed)
  ) {
    return "bilibili";
  }

  return null;
}

export function resolveEffectivePlatform(
  selection: PlatformSelection,
  input: string,
): Platform {
  if (selection !== "auto") return selection;
  return detectCommentPlatform(input) ?? "bilibili";
}

export function platformLabel(platform: Platform): string {
  return platform === "douyin" ? "抖音" : "B 站";
}

export function getCommentCsvFilename(platform: Platform): string {
  return platform === "douyin" ? "douyin_comments.csv" : "bilibili_comments.csv";
}

export function getAnalysisReportFilename(platform: Platform): string {
  return platform === "douyin"
    ? "douyin_analysis_report.md"
    : "bilibili_analysis_report.md";
}
