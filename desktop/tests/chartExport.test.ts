import assert from "node:assert/strict";
import test from "node:test";
import { buildAnalysisChartAssets, wrapChartLabel } from "../src/lib/analysisCharts.ts";
import type { AnalysisResult } from "../src/types.ts";

test("topic export separates long Unicode labels, bars and large values", async () => {
  const name = "对产品质量与售后服务的讨论😀<安全>";
  const result = {
    meta: { source: "comments", chart_keys: ["topic_ranking"] },
    topic_counts: [{ name, value: 123456789012345 }, { name: "价格", value: 1 }],
  } as AnalysisResult;
  const [asset] = await buildAnalysisChartAssets(result);
  const svg = asset.svg!;
  const labels = [...svg.matchAll(/<tspan[^>]*>(.*?)<\/tspan>/g)].map((match) => match[1]).join("");
  assert.ok(labels.includes(name.replace("<", "&lt;").replace(">", "&gt;")));
  assert.ok(svg.includes("&lt;安全&gt;"));
  const bar = svg.match(/<rect x="([\d.]+)" y="[\d.]+" width="([\d.]+)" height="22"/)!;
  const x = Number(bar[1]);
  // A conservative full-width glyph estimate, independent of the layout constants.
  assert.ok(28 + Math.max(...wrapChartLabel(name, 10).map((line) => Array.from(line).length)) * 14 + 16 <= x);
  assert.ok(x + Number(bar[2]) + 10 + String(result.topic_counts[0].value).length * 8 < 820);
});

test("wrapped topic labels preserve every Unicode character", () => {
  const text = "😀".repeat(12);
  assert.deepEqual(wrapChartLabel(text, 10), ["😀".repeat(10), "😀".repeat(2)]);
  assert.equal(wrapChartLabel(text, 10).join(""), text);
});

test("topic export includes all topics with enough space for wrapped labels", async () => {
  const topics = Array.from({ length: 20 }, (_, index) => ({ name: `主题${index}` + "完整主题名称".repeat(5), value: 20 - index }));
  const result = { meta: { source: "comments", chart_keys: ["topic_ranking"] }, topic_counts: topics } as AnalysisResult;
  const [asset] = await buildAnalysisChartAssets(result);
  const svg = asset.svg!;
  assert.equal([...svg.matchAll(/height="22" rx="8"/g)].length, topics.length);
  const lines = [...svg.matchAll(/<tspan x="28" y="([\d.]+)">/g)].map((match) => Number(match[1]));
  assert.ok(lines.every((y, index) => index === 0 || y - lines[index - 1] >= 18));
  assert.ok(!svg.includes("…"));
});

test("time trend export preserves every day and early peaks across months", async () => {
  const days = Array.from({ length: 40 }, (_, index) => ({
    name: new Date(Date.UTC(2026, 8, index + 1)).toISOString().slice(0, 10),
    count: index === 0 ? 1000 : index + 1,
    likes: index === 0 ? 500 : index,
  }));
  const result = { meta: { source: "comments", chart_keys: ["time_trend"] }, time_series: days } as AnalysisResult;
  const [asset] = await buildAnalysisChartAssets(result);
  const lines = [...asset.svg!.matchAll(/<polyline points="([^"]+)"/g)]
    .map((match) => match[1].split(" "));

  assert.equal(lines.length, 2);
  for (const points of lines) assert.equal(points.length, days.length);
  assert.equal(lines[0][0], "56,82");
  assert.equal(lines[1][0], "56,172");
  assert.ok(asset.svg!.includes(days[0].name));
});

test("word cloud export generates word-cloud.svg directly from word_counts when backend PNG is absent", async () => {
  const result = {
    meta: { source: "comments", chart_keys: ["word_cloud"] },
    word_counts: [
      { name: "画质", value: 120 },
      { name: "剧情<精彩>", value: 85 },
      { name: "配乐", value: 60 },
      { name: "节奏", value: 42 },
      { name: "Bilibili", value: 30 },
    ],
  } as AnalysisResult;
  const [asset] = await buildAnalysisChartAssets(result);
  assert.equal(asset.key, "word_cloud");
  assert.equal(asset.filename, "word-cloud.svg");
  assert.equal(asset.title, "词云图");
  assert.ok(asset.svg?.startsWith("<svg "));
  assert.ok(asset.svg!.includes("画质"));
  assert.ok(asset.svg!.includes("剧情&lt;精彩&gt;"));
  assert.ok(asset.svg!.includes("<title>画质：120 次</title>"));
});

test("word cloud export prefers PNG assets (in-memory data URL first, then .png path) over SVG fallback", async () => {
  const pngDataUrl = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aN1sAAAAASUVORK5CYII=";
  const fromDataUrl = await buildAnalysisChartAssets({
    meta: { source: "comments", chart_keys: ["word_cloud"] },
    word_counts: [{ name: "测试", value: 10 }],
    word_cloud_image: pngDataUrl,
  } as AnalysisResult);
  assert.equal(fromDataUrl[0].filename, "word-cloud.png");
  assert.equal(fromDataUrl[0].data_url, pngDataUrl);
  assert.equal(fromDataUrl[0].mime_type, "image/png");
  assert.equal(fromDataUrl[0].svg, undefined);

  // When both freshly rerendered in-memory PNG data URL and an on-disk path
  // exist, data_url must win so exports always use the latest rerendered image.
  const fromBoth = await buildAnalysisChartAssets({
    meta: { source: "comments", chart_keys: ["word_cloud"] },
    word_counts: [{ name: "高燃", value: 88 }],
    word_cloud_image: pngDataUrl,
    word_cloud_image_path: "/tmp/word_cloud.png",
  } as AnalysisResult);
  assert.equal(fromBoth[0].filename, "word-cloud.png");
  assert.equal(fromBoth[0].data_url, pngDataUrl);
  assert.equal(fromBoth[0].file_path, undefined);
  assert.equal(fromBoth[0].svg, undefined);
  assert.equal(fromBoth[0].mime_type, "image/png");

  const fromPath = await buildAnalysisChartAssets({
    meta: { source: "comments", chart_keys: ["word_cloud"] },
    word_counts: [{ name: "测试", value: 10 }],
    word_cloud_image_path: "/tmp/word_cloud.PNG",
  } as AnalysisResult);
  assert.equal(fromPath[0].filename, "word-cloud.png");
  assert.equal(fromPath[0].file_path, "/tmp/word_cloud.PNG");
  assert.equal(fromPath[0].mime_type, "image/png");
  assert.equal(fromPath[0].svg, undefined);
});

test("word cloud export falls back to SVG data URL or empty SVG when word_counts is empty", async () => {
  const rawSvg = '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50"><text x="10" y="20">词云</text></svg>';
  const svgDataUrl = `data:image/svg+xml;base64,${Buffer.from(rawSvg, "utf8").toString("base64")}`;
  const fromSvgDataUrl = await buildAnalysisChartAssets({
    meta: { source: "comments", chart_keys: ["word_cloud"] },
    word_counts: [],
    word_cloud_image: svgDataUrl,
  } as AnalysisResult);
  assert.equal(fromSvgDataUrl[0].filename, "word-cloud.svg");
  assert.equal(fromSvgDataUrl[0].svg, rawSvg);

  const empty = await buildAnalysisChartAssets({
    meta: { source: "comments", chart_keys: ["word_cloud"] },
    word_counts: [],
  } as AnalysisResult);
  assert.equal(empty[0].filename, "word-cloud.svg");
  assert.ok(empty[0].svg?.includes("暂无可导出的图表数据"));
});

test("word cloud export emits inline SVG when word_cloud_image_path is an .svg file", async () => {
  const fromWordsAndSvgPath = await buildAnalysisChartAssets({
    meta: { source: "comments", chart_keys: ["word_cloud"] },
    word_counts: [{ name: "高能", value: 99 }],
    word_cloud_image_path: "/tmp/word_cloud.svg",
  } as AnalysisResult);
  assert.equal(fromWordsAndSvgPath[0].filename, "word-cloud.svg");
  assert.ok(fromWordsAndSvgPath[0].svg?.startsWith("<svg "));
  assert.ok(fromWordsAndSvgPath[0].svg?.includes("高能"));
  assert.equal(fromWordsAndSvgPath[0].file_path, undefined);

  const rawSvg = '<svg xmlns="http://www.w3.org/2000/svg" width="60" height="40"><text>备份</text></svg>';
  const fromDataUrlAndSvgPath = await buildAnalysisChartAssets({
    meta: { source: "comments", chart_keys: ["word_cloud"] },
    word_counts: [],
    word_cloud_image: `data:image/svg+xml;base64,${Buffer.from(rawSvg, "utf8").toString("base64")}`,
    word_cloud_image_path: "/tmp/word_cloud.svg",
  } as AnalysisResult);
  assert.equal(fromDataUrlAndSvgPath[0].filename, "word-cloud.svg");
  assert.equal(fromDataUrlAndSvgPath[0].svg, rawSvg);
  assert.equal(fromDataUrlAndSvgPath[0].file_path, undefined);

  const onlySvgPath = await buildAnalysisChartAssets({
    meta: { source: "comments", chart_keys: ["word_cloud"] },
    word_counts: [],
    word_cloud_image_path: "/tmp/word_cloud.svg",
  } as AnalysisResult);
  assert.equal(onlySvgPath[0].filename, "word-cloud.svg");
  assert.equal(onlySvgPath[0].file_path, "/tmp/word_cloud.svg");
  assert.equal(onlySvgPath[0].mime_type, "image/svg+xml");
});
