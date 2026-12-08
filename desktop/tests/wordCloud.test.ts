import assert from "node:assert/strict";
import test from "node:test";
import {
  DEFAULT_WORD_CLOUD_THEME,
  WORD_CLOUD_PALETTE,
  boxesOverlap,
  layoutWordCloud,
  normalizeWordCloudData,
  normalizeWordCloudTheme,
  resolveWordCloudTheme,
  wordCloudSvg,
} from "../src/lib/analysisCharts.ts";
import type { ChartDatum, UIConfig } from "../src/types.ts";

const SAMPLE_WORDS: ChartDatum[] = Array.from({ length: 80 }, (_, index) => {
  const stems = [
    "制作精良",
    "节奏",
    "配乐",
    "高燃",
    "情感共鸣",
    "画风",
    "Bilibili",
    "二创",
    "剧情反转",
    "泪目🎬",
    "性价比",
    "售后体验",
    "细节拉满",
    "观点碰撞",
    "热度",
    "期待更新",
  ];
  const label = index < stems.length ? stems[index] : `${stems[index % stems.length]}${index}`;
  return { name: label, value: Math.max(2, Math.round(240 / Math.pow(index + 1, 0.75))) };
});

test("word cloud layout is deterministic and order-independent", () => {
  const first = layoutWordCloud(SAMPLE_WORDS);
  const second = layoutWordCloud([...SAMPLE_WORDS].reverse());
  assert.deepEqual(first, second);
  assert.ok(first.words.length >= 60, `expected at least 60 placed words, got ${first.words.length}`);
});

test("word cloud places words strictly inside bounds with zero bounding-box collisions", () => {
  const padding = 20;
  const wordsWithLongPhrase: ChartDatum[] = [
    { name: "对产品质量与售后服务及性价比的深度讨论", value: 300 },
    ...SAMPLE_WORDS,
  ];
  const layout = layoutWordCloud(wordsWithLongPhrase, {
    width: 1120,
    height: 608,
    padding,
  });

  assert.ok(layout.words.length > 0);
  for (const word of layout.words) {
    assert.ok(Number.isFinite(word.x) && Number.isFinite(word.y));
    assert.ok(word.box.x1 >= padding - 1e-6, `${word.text} x1=${word.box.x1} < ${padding}`);
    assert.ok(word.box.x2 <= layout.width - padding + 1e-6, `${word.text} x2=${word.box.x2} > ${layout.width - padding}`);
    assert.ok(word.box.y1 >= padding - 1e-6, `${word.text} y1=${word.box.y1} < ${padding}`);
    assert.ok(word.box.y2 <= layout.height - padding + 1e-6, `${word.text} y2=${word.box.y2} > ${layout.height - padding}`);
  }

  for (let i = 0; i < layout.words.length; i += 1) {
    for (let j = i + 1; j < layout.words.length; j += 1) {
      assert.equal(
        boxesOverlap(layout.words[i].box, layout.words[j].box),
        false,
        `collision between "${layout.words[i].text}" and "${layout.words[j].text}"`,
      );
    }
  }
});

test("word cloud uses the exact CARTO Prism 11-color palette and scales font sizes by frequency", () => {
  const palette = new Set<string>(WORD_CLOUD_PALETTE);
  assert.equal(palette.size, 11);

  const layout = layoutWordCloud(SAMPLE_WORDS);
  for (let i = 0; i < layout.words.length; i += 1) {
    assert.ok(palette.has(layout.words[i].color), `unexpected color ${layout.words[i].color}`);
    if (i > 0) {
      assert.notEqual(layout.words[i].color, layout.words[i - 1].color);
    }
  }

  const top = layout.words[0];
  const tail = layout.words[layout.words.length - 1];
  assert.ok(top.fontSize > tail.fontSize, `expected top (${top.fontSize}) > tail (${tail.fontSize})`);
  assert.equal(top.rotate, 0);
});

test("word cloud merges duplicate entries, filters invalid items, and handles single-word/empty input", () => {
  const normalized = normalizeWordCloudData([
    { name: " 精彩 ", value: 10 },
    { name: "精彩", count: 5 },
    { name: "忽略零值", value: 0 },
    { name: "忽略负值", value: -3 },
    { name: "   ", value: 8 },
    { name: "热度", value: 15 },
  ]);
  assert.deepEqual(normalized, [
    { name: "热度", value: 15 },
    { name: "精彩", value: 15 },
  ]);

  const single = layoutWordCloud([{ name: "唯一高频词", value: 42 }]);
  assert.equal(single.words.length, 1);
  assert.equal(single.words[0].share, 1);
  assert.ok(Number.isFinite(single.words[0].x) && Number.isFinite(single.words[0].y));

  const empty = layoutWordCloud([]);
  assert.equal(empty.words.length, 0);
  assert.equal(empty.totalValue, 0);
});

test("wordCloudSvg escapes XML special characters and preserves frequency titles", () => {
  const svg = wordCloudSvg("词云图", [
    { name: 'A&B <script>"x"</script>', value: 77 },
    { name: "评论热词", value: 33 },
  ]);
  assert.ok(svg.startsWith("<svg "));
  assert.ok(svg.endsWith("</svg>"));
  assert.ok(svg.includes("A&amp;B &lt;script&gt;&quot;x&quot;&lt;/script&gt;"));
  assert.ok(!svg.includes("<script>"));
  assert.ok(svg.includes("<title>评论热词：33 次</title>"));
});

test("word_cloud_theme normalization defaults legacy or unknown values to auto", () => {
  assert.equal(DEFAULT_WORD_CLOUD_THEME, "auto");

  const legacyConfig: Partial<UIConfig> = { theme: "dark" };
  assert.equal(normalizeWordCloudTheme(legacyConfig.word_cloud_theme), "auto");

  for (const unknown of [undefined, null, "", "   ", "sepia", "classic", 42, {}, []]) {
    assert.equal(normalizeWordCloudTheme(unknown), "auto", `unexpected result for ${String(unknown)}`);
  }

  assert.equal(normalizeWordCloudTheme("auto"), "auto");
  assert.equal(normalizeWordCloudTheme("light"), "light");
  assert.equal(normalizeWordCloudTheme("dark"), "dark");
  assert.equal(normalizeWordCloudTheme(" LIGHT "), "light");
  assert.equal(normalizeWordCloudTheme("Dark"), "dark");
});

test("resolveWordCloudTheme follows UI theme when auto and respects explicit light/dark overrides", () => {
  assert.equal(resolveWordCloudTheme("auto", "light"), "light");
  assert.equal(resolveWordCloudTheme("auto", "dark"), "dark");

  // Legacy missing or unknown values normalize to auto and follow the UI theme.
  assert.equal(resolveWordCloudTheme(undefined, "light"), "light");
  assert.equal(resolveWordCloudTheme(undefined, "dark"), "dark");
  assert.equal(resolveWordCloudTheme("unknown", "dark"), "dark");

  // Explicit themes override UI theme.
  assert.equal(resolveWordCloudTheme("light", "light"), "light");
  assert.equal(resolveWordCloudTheme("light", "dark"), "light");
  assert.equal(resolveWordCloudTheme("dark", "light"), "dark");
  assert.equal(resolveWordCloudTheme("dark", "dark"), "dark");
});
