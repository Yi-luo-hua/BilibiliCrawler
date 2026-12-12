import assert from "node:assert/strict";
import test from "node:test";

import {
  DOUYIN_UNSUPPORTED_CHART_KEYS,
  buildAnalysisChartAssets,
  canCombineAnalysisSources,
  getAnalysisChartOptionsForSource,
  getAutoAnalysisSource,
  getUnsupportedChartKeys,
  hasAnalysisChart,
  normalizeAnalysisChartKeys,
  resolveAnalysisPlatform,
  resultModuleKeys,
} from "../src/lib/analysisCharts.ts";
import {
  detectCommentPlatform,
  getAnalysisReportFilename,
  getCommentCsvFilename,
  platformLabel,
  resolveEffectivePlatform,
} from "../src/lib/platform.ts";
import type { AnalysisResult } from "../src/types.ts";

test("detectCommentPlatform detects Douyin URLs and share text before Bilibili patterns", () => {
  assert.equal(
    detectCommentPlatform(
      "https://www.douyin.com/video/7401234567890123456?from=av123&tag=BV1xx411c7mD",
    ),
    "douyin",
  );
  assert.equal(
    detectCommentPlatform("https://www.douyin.com/note/7401234567890123456"),
    "douyin",
  );
  assert.equal(
    detectCommentPlatform(
      "https://www.douyin.com/discover?modal_id=7401234567890123456&av=123",
    ),
    "douyin",
  );
  assert.equal(
    detectCommentPlatform("https://m.douyin.com/share/video/7401234567890123456"),
    "douyin",
  );
  assert.equal(
    detectCommentPlatform("https://iesdouyin.com/share/video/7401234567890123456"),
    "douyin",
  );
  assert.equal(
    detectCommentPlatform(
      "https://www.iesdouyin.com/share/video/7401234567890123456",
    ),
    "douyin",
  );
  assert.equal(
    detectCommentPlatform(
      "0.28 复制打开抖音，看看【测试av123的作品】 https://v.douyin.com/iRNBxyz/ 09/12",
    ),
    "douyin",
  );
  assert.equal(detectCommentPlatform("v.douyin.com/iRNBxyz/"), "douyin");
  assert.equal(
    detectCommentPlatform("www.douyin.com/video/7401234567890123456?a=av123"),
    "douyin",
  );
});

test("detectCommentPlatform rejects lookalike domains and detects Bilibili inputs", () => {
  assert.equal(
    detectCommentPlatform("https://notdouyin.com/video/7401234567890123456"),
    null,
  );
  assert.equal(
    detectCommentPlatform(
      "https://www.douyin.com.evil.com/video/7401234567890123456",
    ),
    null,
  );
  assert.equal(
    detectCommentPlatform(
      "https://evil.com/?next=https://www.douyin.com/video/123",
    ),
    null,
  );

  assert.equal(detectCommentPlatform("BV1xx411c7mD"), "bilibili");
  assert.equal(
    detectCommentPlatform("https://www.bilibili.com/video/BV1xx411c7mD?p=1"),
    "bilibili",
  );
  assert.equal(detectCommentPlatform("av170001"), "bilibili");
  assert.equal(detectCommentPlatform("cv12345"), "bilibili");
  assert.equal(
    detectCommentPlatform("https://www.bilibili.com/read/cv12345"),
    "bilibili",
  );
  assert.equal(
    detectCommentPlatform("https://t.bilibili.com/900000000000000000"),
    "bilibili",
  );
  assert.equal(
    detectCommentPlatform("https://bilibili.com/opus/123456"),
    "bilibili",
  );
  assert.equal(detectCommentPlatform("https://b23.tv/abc123"), "bilibili");

  assert.equal(detectCommentPlatform(""), null);
  assert.equal(detectCommentPlatform("   "), null);
  assert.equal(detectCommentPlatform("7401234567890123456"), null);
});

test("resolveEffectivePlatform and filename/label helpers follow platform contracts", () => {
  assert.equal(
    resolveEffectivePlatform("auto", "https://v.douyin.com/iRNBxyz/"),
    "douyin",
  );
  assert.equal(resolveEffectivePlatform("auto", "BV1xx411c7mD"), "bilibili");
  assert.equal(resolveEffectivePlatform("auto", "unknown-text"), "bilibili");
  assert.equal(
    resolveEffectivePlatform("douyin", "7401234567890123456"),
    "douyin",
  );
  assert.equal(
    resolveEffectivePlatform("bilibili", "7401234567890123456"),
    "bilibili",
  );

  assert.equal(platformLabel("bilibili"), "B 站");
  assert.equal(platformLabel("douyin"), "抖音");
  assert.equal(getCommentCsvFilename("bilibili"), "bilibili_comments.csv");
  assert.equal(getCommentCsvFilename("douyin"), "douyin_comments.csv");
  assert.equal(
    getAnalysisReportFilename("bilibili"),
    "bilibili_analysis_report.md",
  );
  assert.equal(
    getAnalysisReportFilename("douyin"),
    "douyin_analysis_report.md",
  );
});

test("Douyin chart filtering excludes level_distribution before empty-selection fallback", async () => {
  assert.deepEqual(DOUYIN_UNSUPPORTED_CHART_KEYS, ["level_distribution"]);
  assert.deepEqual(getUnsupportedChartKeys("comments", "douyin"), [
    "level_distribution",
  ]);
  assert.deepEqual(getUnsupportedChartKeys("comments", "bilibili"), []);

  const douyinOptions = getAnalysisChartOptionsForSource("comments", "douyin");
  assert.ok(!douyinOptions.some((item) => item.key === "level_distribution"));
  assert.equal(douyinOptions.length, 6);

  const fallbackKeys = normalizeAnalysisChartKeys(
    ["level_distribution"],
    "comments",
    [],
    "douyin",
  );
  assert.ok(!fallbackKeys.includes("level_distribution"));
  assert.equal(fallbackKeys.length, 6);
  assert.ok(fallbackKeys.includes("sentiment_distribution"));

  assert.deepEqual(
    normalizeAnalysisChartKeys(
      ["sentiment_distribution", "level_distribution"],
      "comments",
      [],
      "douyin",
    ),
    ["sentiment_distribution"],
  );
  assert.deepEqual(
    normalizeAnalysisChartKeys(
      ["level_distribution", "custom_a1b2c3"],
      "comments",
      ["custom_a1b2c3"],
      "douyin",
    ),
    ["custom_a1b2c3"],
  );

  const douyinResult = {
    meta: {
      source: "comments",
      platform: "douyin",
      chart_keys: ["level_distribution", "sentiment_distribution"],
    },
    sentiment_counts: [{ name: "正面", value: 10 }],
    user_level_counts: [{ name: "LV0", value: 10 }],
  } as AnalysisResult;

  assert.deepEqual(resultModuleKeys(douyinResult), ["sentiment_distribution"]);
  assert.equal(hasAnalysisChart(douyinResult, "level_distribution"), false);
  assert.equal(hasAnalysisChart(douyinResult, "sentiment_distribution"), true);

  const assets = await buildAnalysisChartAssets(douyinResult);
  assert.deepEqual(
    assets.map((item) => item.key),
    ["sentiment_distribution"],
  );
});

test("mixed-platform guard never selects all when Douyin comments and Bilibili dynamics coexist", () => {
  assert.equal(canCombineAnalysisSources(true, true, "bilibili"), true);
  assert.equal(canCombineAnalysisSources(true, true, "douyin"), false);

  assert.equal(getAutoAnalysisSource(true, true, null, "bilibili"), "all");
  assert.equal(getAutoAnalysisSource(true, true, "all", "bilibili"), "all");

  assert.equal(getAutoAnalysisSource(true, true, null, "douyin"), "comments");
  assert.equal(getAutoAnalysisSource(true, true, "all", "douyin"), "comments");
  assert.equal(
    getAutoAnalysisSource(true, true, "dynamics", "douyin"),
    "dynamics",
  );
  assert.equal(
    getAutoAnalysisSource(true, true, "comments", "douyin"),
    "comments",
  );
  assert.equal(
    getAutoAnalysisSource(false, true, "all", "douyin"),
    "dynamics",
  );
  assert.equal(getAutoAnalysisSource(false, false, null, "douyin"), null);

  assert.equal(resolveAnalysisPlatform("comments", "douyin"), "douyin");
  assert.equal(resolveAnalysisPlatform("dynamics", "douyin"), "bilibili");
  assert.equal(resolveAnalysisPlatform("all", "bilibili"), "bilibili");
});
