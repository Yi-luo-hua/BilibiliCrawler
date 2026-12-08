import assert from "node:assert/strict";
import test from "node:test";
import { normalizeQrImageSrc } from "../src/lib/qr.ts";

test("normalizeQrImageSrc accepts PNG and SVG data URLs as well as raw SVG markup", () => {
  const png = "data:image/png;base64,iVBORw0KGgo=";
  assert.equal(normalizeQrImageSrc(png), png);

  const svgBase64 = "data:image/svg+xml;base64,PHN2Zy8+";
  assert.equal(normalizeQrImageSrc(svgBase64), svgBase64);

  const svgEncoded = "data:image/svg+xml;charset=utf-8,%3Csvg%2F%3E";
  assert.equal(normalizeQrImageSrc(svgEncoded), svgEncoded);

  const svgUtf8Raw = 'data:image/svg+xml;utf8,<svg xmlns="http://www.w3.org/2000/svg"><rect fill="#000"/></svg>';
  const normalizedUtf8 = normalizeQrImageSrc(svgUtf8Raw);
  assert.ok(normalizedUtf8.startsWith("data:image/svg+xml;charset=utf-8,"));
  assert.ok(!normalizedUtf8.includes("#"));

  const rawSvg = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 21 21"></svg>';
  const normalizedRaw = normalizeQrImageSrc(rawSvg);
  assert.ok(normalizedRaw.startsWith("data:image/svg+xml;charset=utf-8,"));
  assert.equal(decodeURIComponent(normalizedRaw.split(",")[1]), rawSvg);
});

test("normalizeQrImageSrc rejects empty or unsafe values", () => {
  for (const invalid of [
    "",
    "   ",
    null,
    undefined,
    123,
    "data:image/png;base64,",
    "data:image/svg+xml;base64,",
    "data:image/svg+xml;base64,   ",
    "data:image/svg+xml;utf8,",
    "javascript:alert(1)",
    "https://example.com/qr.png",
    "data:text/html,<script>",
  ]) {
    assert.equal(normalizeQrImageSrc(invalid), "");
  }
});
