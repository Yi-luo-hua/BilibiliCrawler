import chinaMap from "@svg-maps/china";
import taiwanMainMap from "@svg-maps/taiwan.main";
import type {
  AnalysisChartKey,
  AnalysisModuleKey,
  AnalysisResult,
  AnalysisSource,
  ChartAsset,
  ChartDatum,
  CustomAnalysisModule,
  CustomAnalysisModuleId,
  Platform,
  ThemeMode,
  WordCloudTheme,
} from "../types";

export interface ChinaMapLocation {
  id: string;
  name: string;
  path?: string;
  paths?: string[];
  transform?: string;
}

export const analysisChartOptions: Array<{ key: AnalysisChartKey; label: string; description: string }> = [
  { key: "sentiment_distribution", label: "情绪分布", description: "环图标注各情绪数量" },
  { key: "topic_ranking", label: "主题排行", description: "长主题横向排行" },
  { key: "time_trend", label: "时间趋势", description: "评论量与点赞趋势" },
  { key: "level_distribution", label: "等级分布", description: "用户等级人数分布" },
  { key: "region_map", label: "地域分布", description: "中国地图与海外数据" },
  { key: "word_cloud", label: "词云图", description: "高频词权重展示" },
  { key: "deep_analysis", label: "舆论深入剖析", description: "社会学、心理学、哲学视角" }
];

export const DEFAULT_ANALYSIS_CHART_KEYS = analysisChartOptions.map((item) => item.key);
export const DYNAMICS_UNSUPPORTED_CHART_KEYS: AnalysisChartKey[] = ["time_trend", "level_distribution", "region_map", "deep_analysis"];
export const DOUYIN_UNSUPPORTED_CHART_KEYS = ["level_distribution"] as const;
export const DEFAULT_WORD_CLOUD_THEME: WordCloudTheme = "auto";

export function normalizeWordCloudTheme(value: unknown): WordCloudTheme {
  if (typeof value !== "string") return DEFAULT_WORD_CLOUD_THEME;
  const normalized = value.trim().toLowerCase();
  if (normalized === "auto" || normalized === "light" || normalized === "dark") {
    return normalized;
  }
  return DEFAULT_WORD_CLOUD_THEME;
}

export function resolveWordCloudTheme(
  wordCloudTheme: unknown,
  uiTheme: ThemeMode,
): ThemeMode {
  const normalized = normalizeWordCloudTheme(wordCloudTheme);
  if (normalized === "light" || normalized === "dark") {
    return normalized;
  }
  return uiTheme === "dark" ? "dark" : "light";
}

const chartTitleByKey = Object.fromEntries(analysisChartOptions.map((item) => [item.key, item.label])) as Record<AnalysisChartKey, string>;

const fileNameByKey: Record<Exclude<AnalysisChartKey, "deep_analysis">, string> = {
  sentiment_distribution: "sentiment-distribution.svg",
  topic_ranking: "topic-ranking.svg",
  time_trend: "time-trend.svg",
  level_distribution: "level-distribution.svg",
  region_map: "region-map.svg",
  word_cloud: "word-cloud.svg"
};

export const CHINA_REGION_ID_BY_NAME: Record<string, string> = {
  安徽: "anhui",
  北京: "beijing",
  重庆: "chongqing",
  福建: "fujian",
  甘肃: "gansu",
  广东: "guangdong",
  广西: "guangxi-zhuang",
  贵州: "guizhou",
  海南: "hainan",
  河北: "hebei",
  黑龙江: "heilongjiang",
  河南: "henan",
  香港: "hong-kong",
  湖北: "hubei",
  湖南: "hunan",
  江苏: "jiangsu",
  江西: "jiangxi",
  吉林: "jilin",
  辽宁: "liaoning",
  澳门: "macau",
  内蒙古: "nei-mongol",
  宁夏: "ningxia-hui",
  青海: "quinghai",
  陕西: "shaanxi",
  山东: "shandong",
  上海: "shanghai",
  山西: "shanxi",
  四川: "sichuan",
  台湾: "taiwan",
  天津: "tianjin",
  新疆: "xinjiang-uygur",
  西藏: "xizang",
  云南: "yunnan",
  浙江: "zhejiang"
};

const baseChinaMapLocations = chinaMap.locations as ChinaMapLocation[];
const taiwanMapLocation: ChinaMapLocation = {
  id: "taiwan",
  name: "台湾",
  paths: (taiwanMainMap.locations as Array<{ path: string }>).map((location) => location.path),
  transform: "translate(598 444) scale(0.086) translate(-312 -322)"
};
const supplementalChinaMapLocations = baseChinaMapLocations.some((location) => location.id === taiwanMapLocation.id) ? [] : [taiwanMapLocation];

export const chinaMapLocations = [...baseChinaMapLocations, ...supplementalChinaMapLocations];
export const chinaMapViewBox = chinaMap.viewBox;

const palette = ["#1e73d6", "#fb7299", "#29bf73", "#f5a524", "#7c6ff6", "#16a3a8", "#ef4b5d", "#8b5cf6"];
const axis = "#7b8798";
const text = "#1f2937";
const muted = "#65748b";
const grid = "#d7dee8";
const panel = "#ffffff";
const pale = "#e8eef7";

export function canCombineAnalysisSources(
  hasComments: boolean,
  hasDynamics: boolean,
  commentsPlatform: Platform = "bilibili",
): boolean {
  return hasComments && hasDynamics && commentsPlatform === "bilibili";
}

export function resolveAnalysisPlatform(
  source: AnalysisSource | null,
  commentsPlatform: Platform = "bilibili",
): Platform {
  return source === "comments" ? commentsPlatform : "bilibili";
}

export function getAutoAnalysisSource(
  hasComments: boolean,
  hasDynamics: boolean,
  latestSource?: AnalysisSource | null,
  commentsPlatform: Platform = "bilibili",
): AnalysisSource | null {
  const canCombine = canCombineAnalysisSources(hasComments, hasDynamics, commentsPlatform);
  if (latestSource === "comments" && hasComments) return "comments";
  if (latestSource === "dynamics" && hasDynamics) return "dynamics";
  if (latestSource === "all" && (hasComments || hasDynamics)) {
    if (canCombine) return "all";
    return hasComments ? "comments" : "dynamics";
  }
  if (canCombine) return "all";
  if (hasComments) return "comments";
  if (hasDynamics) return "dynamics";
  return null;
}

export function analysisSourceLabel(source: AnalysisSource | null, platform?: Platform) {
  if (source === "comments") {
    return platform ? `${platform === "douyin" ? "抖音" : "B 站"}评论数据` : "评论数据";
  }
  if (source === "dynamics") return "动态数据";
  if (source === "all") return "评论 + 动态";
  return "等待爬取数据";
}

export function getUnsupportedChartKeys(
  source: AnalysisSource | null,
  platform: Platform = "bilibili",
): AnalysisChartKey[] {
  const unsupported = new Set<AnalysisChartKey>();
  if (source === "dynamics") {
    for (const key of DYNAMICS_UNSUPPORTED_CHART_KEYS) unsupported.add(key);
  }
  if (platform === "douyin") {
    for (const key of DOUYIN_UNSUPPORTED_CHART_KEYS) unsupported.add(key);
  }
  return Array.from(unsupported);
}

export function getAnalysisChartOptionsForSource(
  source: AnalysisSource | null,
  platform: Platform = "bilibili",
) {
  const unsupported = new Set(getUnsupportedChartKeys(source, platform));
  if (!unsupported.size) return analysisChartOptions;
  return analysisChartOptions.filter((item) => !unsupported.has(item.key));
}

export const CUSTOM_MODULE_ID_PATTERN = /^custom_[0-9a-f]{6}$/;
export const CUSTOM_MODULE_TITLE_LIMIT = 24;
export const CUSTOM_MODULE_PROMPT_LIMIT = 500;
export const CUSTOM_MODULE_SAVED_LIMIT = 8;
export const CUSTOM_MODULE_ACTIVE_LIMIT = 3;

export function isCustomModuleKey(key: AnalysisModuleKey): key is CustomAnalysisModuleId {
  return CUSTOM_MODULE_ID_PATTERN.test(key);
}

export const CUSTOM_MODULE_ID_ATTEMPTS = 64;

/** Source of the three random bytes behind an id. Injectable so the exhausted
 * branch can be covered deterministically. */
export type RandomBytes = (length: number) => Uint8Array;

const cryptoRandomBytes: RandomBytes = (length) => crypto.getRandomValues(new Uint8Array(length));

/** Six hex digits is only 24 bits, so a fresh id is checked against the ones
 * already saved: a collision would make the editor treat a new module as an
 * edit and overwrite the existing one without saying so.
 *
 * Returns null when no free id turned up, rather than handing back a colliding
 * one - that would reintroduce the very overwrite this guards against. With at
 * most CUSTOM_MODULE_SAVED_LIMIT ids in a 16.7M space the caller should never
 * see null, so it is surfaced as a refusal instead of being papered over. */
export function newCustomModuleId(
  existing: readonly string[] = [],
  randomBytes: RandomBytes = cryptoRandomBytes,
): CustomAnalysisModuleId | null {
  const taken = new Set(existing);
  for (let attempt = 0; attempt < CUSTOM_MODULE_ID_ATTEMPTS; attempt += 1) {
    const candidate = randomCustomModuleId(randomBytes);
    if (!taken.has(candidate)) return candidate;
  }
  return null;
}

function randomCustomModuleId(randomBytes: RandomBytes): CustomAnalysisModuleId {
  const bytes = randomBytes(3);
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  return `custom_${hex}`;
}

/** Truncate by Unicode code point, matching the Rust and Python limits.
 * `String.prototype.slice` counts UTF-16 units, so an emoji would cost two
 * and could be cut into a lone surrogate. */
export function truncateByCodePoint(value: string, limit: number): string {
  const points = Array.from(value);
  return points.length <= limit ? value : points.slice(0, limit).join("");
}

/** Drop entries that cannot round-trip. A malformed id would orphan its
 * results, and an empty title or prompt has nothing to run. */
export function normalizeCustomModules(value: unknown): CustomAnalysisModule[] {
  if (!Array.isArray(value)) return [];
  const modules: CustomAnalysisModule[] = [];
  const seen = new Set<string>();
  for (const item of value) {
    if (!item || typeof item !== "object") continue;
    const raw = item as Partial<CustomAnalysisModule>;
    const id = String(raw.id ?? "").trim().toLowerCase();
    if (!CUSTOM_MODULE_ID_PATTERN.test(id) || seen.has(id)) continue;
    const title = truncateByCodePoint(String(raw.title ?? "").trim(), CUSTOM_MODULE_TITLE_LIMIT);
    const prompt = truncateByCodePoint(String(raw.prompt ?? "").trim(), CUSTOM_MODULE_PROMPT_LIMIT);
    if (!title || !prompt) continue;
    seen.add(id);
    modules.push({ id: id as CustomAnalysisModuleId, title, prompt });
    if (modules.length >= CUSTOM_MODULE_SAVED_LIMIT) break;
  }
  return modules;
}

export function normalizeAnalysisChartKeys(
  value: unknown,
  source?: AnalysisSource | null,
  customIds: readonly string[] = [],
  platform: Platform = "bilibili",
): AnalysisModuleKey[] {
  const builtin = getAnalysisChartOptionsForSource(source ?? null, platform).map((item) => item.key);
  // Custom modules are never part of the default selection: falling back to
  // "everything" must not silently start spending tokens on them.
  if (!Array.isArray(value)) return [...builtin];
  const valid = new Set<string>([...builtin, ...customIds]);
  const selected = value.filter((item): item is AnalysisModuleKey => typeof item === "string" && valid.has(item));
  return selected.length ? selected : [...builtin];
}

export function hasAnalysisChart(result: AnalysisResult, key: AnalysisChartKey) {
  const keys = resultModuleKeys(result);
  return keys.includes(key);
}

/** Module keys for a finished analysis, custom ids resolved from the snapshot
 * the run recorded rather than from current configuration. */
export function resultModuleKeys(result: AnalysisResult): AnalysisModuleKey[] {
  const snapshot = result.meta?.custom_modules ?? [];
  return normalizeAnalysisChartKeys(
    result.meta?.chart_keys,
    result.meta?.source,
    snapshot.map((item) => item.id),
    result.meta?.platform ?? "bilibili",
  );
}

/** Titles as they were when the analysis ran, so a renamed or deleted module
 * still labels its own historical result. */
export function resultCustomModules(result: AnalysisResult): Array<{ id: CustomAnalysisModuleId; title: string; text: string }> {
  const snapshot = result.meta?.custom_modules ?? [];
  const byId = new Map(snapshot.map((item) => [item.id, item.title]));
  return resultModuleKeys(result)
    .filter(isCustomModuleKey)
    .map((id) => ({ id, title: byId.get(id) ?? id, text: String(result.custom_results?.[id] ?? "").trim() }));
}

export async function buildAnalysisChartAssets(result: AnalysisResult): Promise<ChartAsset[]> {
  const keys = resultModuleKeys(result);
  const assets: ChartAsset[] = [];
  for (const key of keys) {
    // Text-shaped modules have no chart asset to export.
    if (key === "deep_analysis" || isCustomModuleKey(key)) continue;
    if (key === "word_cloud") {
      const imageDataUrl = result.word_cloud_image?.trim() || "";
      const imagePath = result.word_cloud_image_path?.trim() || "";
      const lowerPath = imagePath.toLowerCase();
      const isPngPath = lowerPath.endsWith(".png");
      const isSvgPath = lowerPath.endsWith(".svg");
      if (imageDataUrl.startsWith("data:image/png;base64,")) {
        assets.push({
          key,
          filename: "word-cloud.png",
          title: chartTitleByKey[key],
          data_url: imageDataUrl,
          mime_type: "image/png"
        });
      } else if (isPngPath) {
        assets.push({
          key,
          filename: "word-cloud.png",
          title: chartTitleByKey[key],
          file_path: imagePath,
          mime_type: "image/png"
        });
      } else {
        const inlineSvg = buildWordCloudInlineSvg(chartTitleByKey[key], result.word_counts, result.word_cloud_image);
        if (inlineSvg) {
          assets.push({
            key,
            filename: fileNameByKey[key],
            title: chartTitleByKey[key],
            svg: inlineSvg
          });
        } else if (isSvgPath) {
          assets.push({
            key,
            filename: fileNameByKey[key],
            title: chartTitleByKey[key],
            file_path: imagePath,
            mime_type: "image/svg+xml"
          });
        } else {
          assets.push({
            key,
            filename: fileNameByKey[key],
            title: chartTitleByKey[key],
            svg: emptySvg(chartTitleByKey[key])
          });
        }
      }
      continue;
    }
    const svg = await buildChartSvg(result, key);
    if (!svg) continue;
    assets.push({
      key,
      filename: fileNameByKey[key],
      title: chartTitleByKey[key],
      svg
    });
  }
  return assets;
}

export function getRegionValueByMapId(regionCounts: ChartDatum[], mapId: string) {
  const item = regionCounts.find((entry) => CHINA_REGION_ID_BY_NAME[entry.name] === mapId);
  return numberValue(item);
}

export function unmappedDomesticRegions(regionCounts: ChartDatum[]) {
  return regionCounts.filter((item) => !CHINA_REGION_ID_BY_NAME[item.name] && numberValue(item) > 0);
}

export function getMapLocationPaths(location: ChinaMapLocation) {
  if (location.paths?.length) return location.paths;
  return location.path ? [location.path] : [];
}

export function regionFill(value: number, totalValue: number) {
  if (!value || totalValue <= 0) return "#dfe8f3";
  const percent = (value / totalValue) * 100;
  const lightness =
    percent >= 30 ? 34 :
    percent >= 20 ? 40 :
    percent >= 10 ? 48 :
    percent >= 5 ? 56 :
    percent >= 2 ? 66 :
    percent >= 1 ? 76 :
    84;
  return `hsl(147 58% ${lightness}%)`;
}

export function regionStroke(_value: number, _maxValue: number) {
  return "rgba(255,255,255,0.72)";
}

export function regionStrokeWidth(_value: number, _maxValue: number) {
  return 0.8;
}

async function buildChartSvg(result: AnalysisResult, key: Exclude<AnalysisChartKey, "deep_analysis" | "word_cloud">) {
  switch (key) {
    case "sentiment_distribution":
      return donutSvg("情绪分布", result.sentiment_counts);
    case "topic_ranking":
      return horizontalBarSvg("主题排行", result.topic_counts);
    case "time_trend":
      return lineSvg("时间趋势", result.time_series);
    case "level_distribution":
      return verticalBarSvg("等级分布", result.user_level_counts);
    case "region_map":
      return mapSvg("地域分布", result.region_counts, result.overseas_region_counts);
  }
}

function wrapSvg(title: string, width: number, height: number, content: string, subtitle?: string) {
  return [
    `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}" role="img" aria-label="${escapeXml(title)}">`,
    `<rect width="${width}" height="${height}" rx="18" fill="${panel}"/>`,
    `<text x="28" y="38" font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="22" font-weight="700" fill="${text}">${escapeXml(title)}</text>`,
    subtitle ? `<text x="28" y="62" font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="13" fill="${muted}">${escapeXml(subtitle)}</text>` : "",
    content,
    "</svg>"
  ].join("");
}

function donutSvg(title: string, data: ChartDatum[]) {
  const items = normalizeData(data).slice(0, 8);
  const total = sumValues(items);
  if (!items.length || total <= 0) return emptySvg(title);
  const cx = 160;
  const cy = 142;
  const radius = 76;
  const stroke = 34;
  const circumference = 2 * Math.PI * radius;
  let offset = 0;
  const slices = items
    .map((item, index) => {
      const value = numberValue(item);
      const length = (value / total) * circumference;
      const dash = `${length} ${circumference - length}`;
      const circle = `<circle cx="${cx}" cy="${cy}" r="${radius}" fill="none" stroke="${palette[index % palette.length]}" stroke-width="${stroke}" stroke-dasharray="${dash}" stroke-dashoffset="${-offset}" transform="rotate(-90 ${cx} ${cy})"/>`;
      offset += length;
      return circle;
    })
    .join("");
  const labels = items
    .map((item, index) => {
      const y = 92 + index * 34;
      const value = numberValue(item);
      const percent = `${((value / total) * 100).toFixed(1)}%`;
      return `<g><rect x="315" y="${y - 12}" width="13" height="13" rx="3" fill="${palette[index % palette.length]}"/><text x="338" y="${y}" font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="15" fill="${text}">${escapeXml(item.name)} ${value} (${percent})</text></g>`;
    })
    .join("");
  const content = `${slices}<circle cx="${cx}" cy="${cy}" r="52" fill="${panel}"/><text x="${cx}" y="${cy - 4}" text-anchor="middle" font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="20" font-weight="700" fill="${text}">${total}</text><text x="${cx}" y="${cy + 20}" text-anchor="middle" font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="13" fill="${muted}">总量</text>${labels}`;
  return wrapSvg(title, 620, 310, content);
}

function horizontalBarSvg(title: string, data: ChartDatum[]) {
  const items = normalizeData(data);
  if (!items.length) return emptySvg(title);
  const width = 820;
  // Wrap full labels within the existing label column.
  const labelWidth = 200;
  const max = Math.max(...items.map(numberValue), 1);
  const top = 80;
  const valueWidth = Math.max(56, ...items.map((item) => String(numberValue(item)).length * 8 + 20));
  const chartWidth = width - labelWidth - valueWidth - 28;
  let rowTop = top;
  const rows = items
    .map((item, index) => {
      const lines = wrapChartLabel(item.name, 10);
      const rowHeight = Math.max(36, lines.length * 18 + 12);
      const value = numberValue(item);
      const barWidth = (value / max) * chartWidth;
      const y = rowTop + (rowHeight - 22) / 2;
      const label = lines.map((line, lineIndex) =>
        `<tspan x="28" y="${rowTop + 17 + lineIndex * 18}">${escapeXml(line)}</tspan>`
      ).join("");
      rowTop += rowHeight;
      return [
        `<text font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="14" fill="${text}"><title>${escapeXml(item.name)}</title>${label}</text>`,
        `<rect x="${labelWidth}" y="${y}" width="${barWidth}" height="22" rx="8" fill="${palette[index % palette.length]}"/>`,
        `<text x="${labelWidth + barWidth + 10}" y="${y + 17}" font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="13" fill="${muted}">${value}</text>`
      ].join("");
    })
    .join("");
  return wrapSvg(title, width, Math.max(260, rowTop + 36), rows);
}

function verticalBarSvg(title: string, data: ChartDatum[]) {
  const items = normalizeData(data);
  if (!items.length) return emptySvg(title);
  const width = 740;
  const height = 330;
  const left = 54;
  const bottom = 260;
  const chartHeight = 170;
  const max = Math.max(...items.map(numberValue), 1);
  const band = (width - left - 42) / items.length;
  const gridLines = [0, 0.25, 0.5, 0.75, 1]
    .map((ratio) => {
      const y = bottom - ratio * chartHeight;
      return `<line x1="${left}" y1="${y}" x2="${width - 30}" y2="${y}" stroke="${grid}" stroke-dasharray="4 4"/><text x="18" y="${y + 4}" font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="11" fill="${muted}">${Math.round(max * ratio)}</text>`;
    })
    .join("");
  const bars = items
    .map((item, index) => {
      const value = numberValue(item);
      const barHeight = (value / max) * chartHeight;
      const x = left + index * band + band * 0.2;
      const y = bottom - barHeight;
      const barWidth = band * 0.6;
      return `<rect x="${x}" y="${y}" width="${barWidth}" height="${barHeight}" rx="8" fill="#29bf73"/><text x="${x + barWidth / 2}" y="${bottom + 24}" text-anchor="middle" font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="13" fill="${text}">${escapeXml(item.name)}</text><text x="${x + barWidth / 2}" y="${y - 8}" text-anchor="middle" font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="12" fill="${muted}">${value}</text>`;
    })
    .join("");
  return wrapSvg(title, width, height, gridLines + bars);
}

function lineSvg(title: string, data: ChartDatum[]) {
  const items = normalizeData(data);
  if (!items.length) return emptySvg(title);
  const width = 820;
  const height = 340;
  const left = 56;
  const top = 82;
  const chartWidth = 710;
  const chartHeight = 180;
  const max = Math.max(...items.map((item) => Math.max(numberValue({ value: item.count }), numberValue({ value: item.likes }))), 1);
  const step = items.length <= 1 ? chartWidth : chartWidth / (items.length - 1);
  const point = (item: ChartDatum, index: number, field: "count" | "likes") => {
    const raw = field === "count" ? item.count : item.likes;
    const value = typeof raw === "number" ? raw : 0;
    const x = left + index * step;
    const y = top + chartHeight - (value / max) * chartHeight;
    return `${x},${y}`;
  };
  const grids = [0, 0.25, 0.5, 0.75, 1]
    .map((ratio) => {
      const y = top + chartHeight - ratio * chartHeight;
      return `<line x1="${left}" y1="${y}" x2="${left + chartWidth}" y2="${y}" stroke="${grid}" stroke-dasharray="4 4"/>`;
    })
    .join("");
  const labels = items
    .map((item, index) => {
      if (index % Math.max(1, Math.ceil(items.length / 7)) !== 0) return "";
      const x = left + index * step;
      return `<text x="${x}" y="${top + chartHeight + 28}" text-anchor="middle" font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="12" fill="${muted}">${escapeXml(item.name)}</text>`;
    })
    .join("");
  const countLine = `<polyline points="${items.map((item, index) => point(item, index, "count")).join(" ")}" fill="none" stroke="#1e73d6" stroke-width="4" stroke-linecap="round" stroke-linejoin="round"/>`;
  const likeLine = `<polyline points="${items.map((item, index) => point(item, index, "likes")).join(" ")}" fill="none" stroke="#fb7299" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"/>`;
  const legend = `<circle cx="620" cy="38" r="6" fill="#1e73d6"/><text x="634" y="43" font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="13" fill="${text}">数量</text><circle cx="695" cy="38" r="6" fill="#fb7299"/><text x="709" y="43" font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="13" fill="${text}">点赞</text>`;
  return wrapSvg(title, width, height, grids + countLine + likeLine + labels + legend);
}

function mapSvg(title: string, regionCounts: ChartDatum[], overseasCounts: ChartDatum[]) {
  const regionTotal = sumValues(regionCounts) + sumValues(overseasCounts);
  const maxPercent = regionTotal > 0 ? Math.max(...regionCounts.map((item) => (numberValue(item) / regionTotal) * 100), 0) : 0;
  const paths = chinaMapLocations
    .map((location) => {
      const value = getRegionValueByMapId(regionCounts, location.id);
      const locationPaths = getMapLocationPaths(location);
      const transform = location.transform ? ` transform="${location.transform}"` : "";
      const mainPaths = locationPaths
        .map(
          (path) =>
            `<path d="${path}"${transform} fill="${regionFill(value, regionTotal)}" stroke="${regionStroke(value, regionTotal)}" stroke-width="${regionStrokeWidth(value, regionTotal)}"><title>${escapeXml(location.name)} ${value}</title></path>`,
        )
        .join("");
      return mainPaths;
    })
    .join("");
  const overseas = [...unmappedDomesticRegions(regionCounts), ...normalizeData(overseasCounts)].slice(0, 8);
  const overseasList =
    overseas.length > 0
      ? overseas
          .map((item, index) => `<text x="575" y="${106 + index * 24}" font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="13" fill="${text}">${escapeXml(item.name)}：${numberValue(item)}</text>`)
          .join("")
      : `<text x="575" y="106" font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="13" fill="${muted}">暂无海外或未上图地区</text>`;
  const legend = [1, 5, 10, 20, 30]
    .map((percent, index) => `<rect x="${60 + index * 44}" y="488" width="34" height="14" rx="4" fill="${regionFill(regionTotal * percent / 100, regionTotal)}"/><text x="${60 + index * 44}" y="515" font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="10" fill="${muted}">${percent}%</text>`)
    .join("");
  const map = `<g transform="translate(35 68) scale(0.66)">${paths}</g>`;
  const content = `${map}<text x="575" y="76" font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="15" font-weight="700" fill="${text}">海外 / 未上图</text>${overseasList}${legend}<text x="60" y="540" font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="12" fill="${muted}">颜色按占总人数百分比分档，地区标值仍为人数，总人数 ${regionTotal}，最高占比 ${formatNumber(maxPercent)}%</text>`;
  return wrapSvg(title, 820, 550, content);
}

function emptySvg(title: string) {
  return wrapSvg(title, 620, 220, `<text x="28" y="112" font-family="Arial, 'Microsoft YaHei', sans-serif" font-size="15" fill="${muted}">暂无可导出的图表数据</text>`);
}

/** CARTO Prism 11-color palette, matching the original wordcloud styling. */
export const WORD_CLOUD_PALETTE = [
  "#5F4690",
  "#1D6996",
  "#38A6A5",
  "#0F8554",
  "#73AF48",
  "#EDAD08",
  "#E17C05",
  "#CC503E",
  "#94346E",
  "#6F4070",
  "#994E95",
] as const;

export const WORD_CLOUD_FONT_FAMILY =
  "'Microsoft YaHei', 'PingFang SC', 'Hiragino Sans GB', 'Noto Sans CJK SC', 'Segoe UI', Arial, sans-serif";

export const WORD_CLOUD_DEFAULT_WIDTH = 1120;
export const WORD_CLOUD_DEFAULT_HEIGHT = 608;

export interface WordCloudEntry {
  name: string;
  value: number;
}

export interface WordCloudBox {
  x1: number;
  y1: number;
  x2: number;
  y2: number;
}

export interface PlacedWord {
  text: string;
  value: number;
  rank: number;
  share: number;
  fontSize: number;
  fontWeight: number;
  color: string;
  x: number;
  y: number;
  rotate: 0 | -90;
  box: WordCloudBox;
}

export interface WordCloudLayoutOptions {
  width?: number;
  height?: number;
  padding?: number;
  maxWords?: number;
  minFontSize?: number;
  maxFontSize?: number;
  seed?: number;
  colorSeed?: number;
  preferHorizontal?: number;
}

export interface WordCloudLayout {
  width: number;
  height: number;
  totalValue: number;
  totalWords: number;
  words: PlacedWord[];
}

export function normalizeWordCloudData(
  data: readonly ChartDatum[] | undefined,
  maxWords = 100,
): WordCloudEntry[] {
  if (!Array.isArray(data) || maxWords <= 0) return [];
  const merged = new Map<string, number>();
  for (const item of data) {
    if (!item) continue;
    const name = String(item.name ?? "").trim();
    const value = numberValue(item);
    if (!name || value <= 0) continue;
    merged.set(name, (merged.get(name) ?? 0) + value);
  }
  return Array.from(merged.entries(), ([name, value]) => ({ name, value }))
    .sort((a, b) => {
      if (b.value !== a.value) return b.value - a.value;
      if (a.name < b.name) return -1;
      if (a.name > b.name) return 1;
      return 0;
    })
    .slice(0, maxWords);
}

/** Deterministic PRNG (Mulberry32) so identical word frequencies always
 * produce identical coordinates and colors across renders and exports. */
function createWordCloudRng(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** Conservative glyph advance in em units, tuned for mixed CJK + Latin + emoji
 * so bounding boxes never visually collide across platforms or SVG viewers. */
export function estimateTextEmWidth(text: string): number {
  let em = 0;
  for (const char of text) {
    const code = char.codePointAt(0) ?? 0;
    if (code === 0x20 || code === 0x09) {
      em += 0.34;
    } else if (code > 0xffff || (code >= 0x2600 && code <= 0x27bf)) {
      em += 1.15;
    } else if (isWideGlyph(code)) {
      em += 1.04;
    } else if (
      code === 0x69 ||
      code === 0x6c ||
      code === 0x49 ||
      code === 0x31 ||
      code === 0x7c ||
      code === 0x21 ||
      code === 0x2e ||
      code === 0x2c ||
      code === 0x3b ||
      code === 0x3a ||
      code === 0x27 ||
      code === 0x28 ||
      code === 0x29 ||
      code === 0x5b ||
      code === 0x5d
    ) {
      em += 0.38;
    } else if (
      code === 0x4d ||
      code === 0x57 ||
      code === 0x6d ||
      code === 0x77 ||
      code === 0x40 ||
      code === 0x25
    ) {
      em += 0.88;
    } else if (code >= 0x41 && code <= 0x5a) {
      em += 0.72;
    } else {
      em += 0.62;
    }
  }
  return Math.max(em, 0.75);
}

function isWideGlyph(code: number): boolean {
  return (
    (code >= 0x2e80 && code <= 0x303f) ||
    (code >= 0x3040 && code <= 0x33ff) ||
    (code >= 0x3400 && code <= 0x4dbf) ||
    (code >= 0x4e00 && code <= 0x9fff) ||
    (code >= 0xac00 && code <= 0xd7af) ||
    (code >= 0xf900 && code <= 0xfaff) ||
    (code >= 0xfe30 && code <= 0xfe6f) ||
    (code >= 0xff00 && code <= 0xff60) ||
    (code >= 0xffe0 && code <= 0xffe6)
  );
}

export function estimateWordBox(
  text: string,
  fontSize: number,
  fontWeight: number,
  rotate: 0 | -90,
): { width: number; height: number } {
  const weightScale = fontWeight >= 700 ? 1.06 : 1.02;
  const padX = Math.max(4, fontSize * 0.12);
  const padY = Math.max(3, fontSize * 0.1);
  const horizontalWidth = estimateTextEmWidth(text) * fontSize * weightScale + padX * 2;
  const horizontalHeight = fontSize * 1.18 + padY * 2;
  if (rotate === -90) {
    return { width: horizontalHeight, height: horizontalWidth };
  }
  return { width: horizontalWidth, height: horizontalHeight };
}

export function boxesOverlap(a: WordCloudBox, b: WordCloudBox): boolean {
  return !(a.x2 <= b.x1 || a.x1 >= b.x2 || a.y2 <= b.y1 || a.y1 >= b.y2);
}

export function layoutWordCloud(
  data: readonly ChartDatum[] | undefined,
  options: WordCloudLayoutOptions = {},
): WordCloudLayout {
  const width = Math.max(240, Math.round(options.width ?? WORD_CLOUD_DEFAULT_WIDTH));
  const height = Math.max(160, Math.round(options.height ?? WORD_CLOUD_DEFAULT_HEIGHT));
  const padding = Math.max(8, Math.round(options.padding ?? Math.min(width, height) * 0.035));
  const maxWords = Math.max(1, options.maxWords ?? 100);
  const preferHorizontal = options.preferHorizontal ?? 0.78;

  const entries = normalizeWordCloudData(data, maxWords);
  const totalValue = entries.reduce((sum, item) => sum + item.value, 0);
  if (!entries.length) {
    return { width, height, totalValue: 0, totalWords: 0, words: [] };
  }

  const innerWidth = width - padding * 2;
  const innerHeight = height - padding * 2;
  const scaleFactor = Math.min(width / WORD_CLOUD_DEFAULT_WIDTH, height / WORD_CLOUD_DEFAULT_HEIGHT);
  const minFont = Math.max(11, Math.round(options.minFontSize ?? 15 * scaleFactor));
  const maxFont = Math.max(
    minFont + 12,
    Math.round(options.maxFontSize ?? Math.min(84 * scaleFactor, innerHeight * 0.18)),
  );

  const layoutRng = createWordCloudRng(options.seed ?? 42);
  const colorRng = createWordCloudRng(options.colorSeed ?? 0);

  const minVal = entries[entries.length - 1].value;
  const maxVal = entries[0].value;
  const sqrtMin = Math.sqrt(minVal);
  const sqrtMax = Math.sqrt(maxVal);
  const sqrtSpan = sqrtMax - sqrtMin;

  const cx = width / 2;
  const cy = height / 2;
  const aspect = innerWidth / Math.max(1, innerHeight);
  const maxRadius = Math.hypot(innerWidth / (2 * aspect), innerHeight / 2) + 24;

  const placed: PlacedWord[] = [];
  let prevColorIndex = -1;

  for (let index = 0; index < entries.length; index += 1) {
    const entry = entries[index];
    const rankNorm = entries.length === 1 ? 0.85 : 1 - index / (entries.length - 1);
    const freqNorm = sqrtSpan > 0 ? (Math.sqrt(entry.value) - sqrtMin) / sqrtSpan : rankNorm;
    const weight = 0.62 * freqNorm + 0.38 * rankNorm;

    const rawFontSize = Math.round(minFont + weight * (maxFont - minFont));
    const fontWeight = weight >= 0.55 ? 700 : weight >= 0.25 ? 600 : 500;
    const emWidth = estimateTextEmWidth(entry.name);

    const maxFittingHorizontal = Math.floor(
      (innerWidth * 0.86) / (emWidth * (fontWeight >= 700 ? 1.06 : 1.02) + 0.24),
    );
    const fontSize = Math.max(minFont, Math.min(rawFontSize, maxFittingHorizontal));

    const canRotate = index >= 3 && emWidth <= 6.2;
    const primaryRotate: 0 | -90 = canRotate && layoutRng() > preferHorizontal ? -90 : 0;
    const orientations: Array<0 | -90> = primaryRotate === -90 ? [-90, 0] : [0];

    const angleOffset = layoutRng() * Math.PI * 2;
    const jitterX = index === 0 ? 0 : (layoutRng() - 0.5) * innerWidth * 0.08;
    const jitterY = index === 0 ? 0 : (layoutRng() - 0.5) * innerHeight * 0.08;

    let placement: { x: number; y: number; rotate: 0 | -90; box: WordCloudBox; fontSize: number } | null = null;

    for (let shrinkAttempt = 0; shrinkAttempt < 4 && !placement; shrinkAttempt += 1) {
      const candidateFont = shrinkAttempt === 0
        ? fontSize
        : Math.max(10, Math.round(fontSize * Math.pow(0.84, shrinkAttempt)));

      for (const rotate of orientations) {
        const dims = estimateWordBox(entry.name, candidateFont, fontWeight, rotate);
        if (dims.width > innerWidth || dims.height > innerHeight) continue;

        const found = findWordCloudSpiralPosition(
          cx + jitterX,
          cy + jitterY,
          dims.width,
          dims.height,
          angleOffset,
          aspect,
          maxRadius,
          padding,
          width - padding,
          padding,
          height - padding,
          placed,
        );
        if (found) {
          placement = {
            x: found.x,
            y: found.y,
            rotate,
            box: found.box,
            fontSize: candidateFont,
          };
          break;
        }
      }
    }

    if (placement) {
      let colorIndex = Math.floor(colorRng() * WORD_CLOUD_PALETTE.length);
      if (colorIndex === prevColorIndex) {
        colorIndex = (colorIndex + 1 + Math.floor(colorRng() * (WORD_CLOUD_PALETTE.length - 1))) % WORD_CLOUD_PALETTE.length;
      }
      prevColorIndex = colorIndex;
      placed.push({
        text: entry.name,
        value: entry.value,
        rank: index + 1,
        share: totalValue > 0 ? entry.value / totalValue : 0,
        fontSize: placement.fontSize,
        fontWeight,
        color: WORD_CLOUD_PALETTE[colorIndex],
        x: roundCoord(placement.x),
        y: roundCoord(placement.y),
        rotate: placement.rotate,
        box: placement.box,
      });
    }
  }

  centerPlacedWords(placed, width, height, padding);

  return {
    width,
    height,
    totalValue,
    totalWords: entries.length,
    words: placed,
  };
}

function findWordCloudSpiralPosition(
  startX: number,
  startY: number,
  boxWidth: number,
  boxHeight: number,
  angleOffset: number,
  aspect: number,
  maxRadius: number,
  minX: number,
  maxX: number,
  minY: number,
  maxY: number,
  placed: readonly PlacedWord[],
): { x: number; y: number; box: WordCloudBox } | null {
  const halfW = boxWidth / 2;
  const halfH = boxHeight / 2;
  const radialStep = 2.6;
  const thetaStep = 0.24;
  const maxSteps = 1400;

  for (let step = 0; step < maxSteps; step += 1) {
    const theta = step * thetaStep;
    const radius = radialStep * theta;
    if (radius > maxRadius) break;
    const angle = angleOffset + theta;
    const x = startX + aspect * radius * Math.cos(angle);
    const y = startY + radius * Math.sin(angle);
    const x1 = x - halfW;
    const x2 = x + halfW;
    const y1 = y - halfH;
    const y2 = y + halfH;
    if (x1 < minX || x2 > maxX || y1 < minY || y2 > maxY) continue;

    const candidate: WordCloudBox = { x1, y1, x2, y2 };
    let collides = false;
    for (let i = 0; i < placed.length; i += 1) {
      if (boxesOverlap(candidate, placed[i].box)) {
        collides = true;
        break;
      }
    }
    if (!collides) {
      return { x, y, box: candidate };
    }
  }
  return null;
}

function centerPlacedWords(
  words: PlacedWord[],
  width: number,
  height: number,
  padding: number,
): void {
  if (!words.length) return;
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const word of words) {
    if (word.box.x1 < minX) minX = word.box.x1;
    if (word.box.y1 < minY) minY = word.box.y1;
    if (word.box.x2 > maxX) maxX = word.box.x2;
    if (word.box.y2 > maxY) maxY = word.box.y2;
  }
  const desiredDx = width / 2 - (minX + maxX) / 2;
  const desiredDy = height / 2 - (minY + maxY) / 2;
  const dx = Math.max(padding - minX, Math.min(width - padding - maxX, desiredDx));
  const dy = Math.max(padding - minY, Math.min(height - padding - maxY, desiredDy));
  if (Math.abs(dx) < 0.5 && Math.abs(dy) < 0.5) return;

  for (const word of words) {
    word.x = roundCoord(word.x + dx);
    word.y = roundCoord(word.y + dy);
    word.box = {
      x1: word.box.x1 + dx,
      y1: word.box.y1 + dy,
      x2: word.box.x2 + dx,
      y2: word.box.y2 + dy,
    };
  }
}

export function renderWordCloudSvgNodes(layout: WordCloudLayout): string {
  return layout.words
    .map((word) => {
      const transform = word.rotate !== 0 ? ` transform="rotate(${word.rotate} ${word.x} ${word.y})"` : "";
      const title = `${word.text}：${word.value} 次`;
      return `<text x="${word.x}" y="${word.y}"${transform} text-anchor="middle" dominant-baseline="central" font-family="${escapeXml(WORD_CLOUD_FONT_FAMILY)}" font-size="${word.fontSize}" font-weight="${word.fontWeight}" fill="${word.color}"><title>${escapeXml(title)}</title>${escapeXml(word.text)}</text>`;
    })
    .join("");
}

export function wordCloudSvg(title: string, data: readonly ChartDatum[] | undefined): string {
  const layout = layoutWordCloud(data, { width: 872, height: 450, padding: 14 });
  if (!layout.words.length) return emptySvg(title);
  const content = `<g transform="translate(24 68)">${renderWordCloudSvgNodes(layout)}</g>`;
  return wrapSvg(title, 920, 540, content, `共 ${layout.totalWords} 个高频词`);
}

function buildWordCloudInlineSvg(
  title: string,
  wordCounts: readonly ChartDatum[] | undefined,
  legacyImage?: string,
): string {
  const normalized = normalizeWordCloudData(wordCounts);
  if (normalized.length > 0) {
    return wordCloudSvg(title, wordCounts);
  }
  return decodeSvgDataUrl(legacyImage);
}

function decodeSvgDataUrl(value: string | undefined): string {
  if (!value || !value.startsWith("data:image/svg+xml")) return "";
  const comma = value.indexOf(",");
  if (comma === -1) return "";
  const header = value.slice(0, comma).toLowerCase();
  const body = value.slice(comma + 1);
  if (!body) return "";
  try {
    let svg = "";
    if (header.includes(";base64")) {
      const binary = atob(body);
      const bytes = Uint8Array.from(binary, (char) => char.charCodeAt(0));
      svg = new TextDecoder("utf-8").decode(bytes);
    } else {
      svg = decodeURIComponent(body);
    }
    return svg.trimStart().startsWith("<svg") ? svg : "";
  } catch {
    return "";
  }
}

function roundCoord(value: number) {
  return Math.round(value * 10) / 10;
}

function normalizeData(data: ChartDatum[] | undefined) {
  return (Array.isArray(data) ? data : []).filter((item) => item && item.name && numberValue(item) > 0);
}

function sumValues(items: ChartDatum[]) {
  return items.reduce((total, item) => total + numberValue(item), 0);
}

function numberValue(item: Partial<ChartDatum> | undefined) {
  const value = item?.value ?? item?.count ?? 0;
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

export function wrapChartLabel(value: unknown, lineLength: number): string[] {
  const chars = Array.from(String(value ?? ""));
  const lines: string[] = [];
  for (let index = 0; index < chars.length; index += lineLength) {
    lines.push(chars.slice(index, index + lineLength).join(""));
  }
  return lines;
}

function formatNumber(value: number) {
  return Number(value.toFixed(2));
}

function escapeXml(value: unknown) {
  return String(value ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}
