//! Deterministic pure-Rust headless SVG word cloud generator.
//!
//! Uses the exact CARTO Prism 11-color palette and 800x440 dimensions from
//! `analysis_processor.py` with zero matplotlib/Pillow/font-cache dependencies.

use std::collections::HashMap;
use std::fmt::Write as _;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;

use crate::types::ChartDatum;
use crate::word_segment::clean_word_token;

pub const WORD_CLOUD_LIMIT: usize = 80;
pub const WORD_CLOUD_WIDTH: u32 = 800;
pub const WORD_CLOUD_HEIGHT: u32 = 440;

/// Exact CARTO Prism 11-color palette shared with desktop and Python preview.
pub const CARTO_PRISM_PALETTE: [&str; 11] = [
    "#5F4690", "#1D6996", "#38A6A5", "#0F8554", "#73AF48", "#EDAD08", "#E17C05", "#CC503E",
    "#94346E", "#6F4070", "#994E95",
];

/// Configuration for deterministic SVG word cloud generation.
#[derive(Debug, Clone)]
pub struct WordCloudOptions {
    pub width: u32,
    pub height: u32,
    pub max_words: usize,
    pub min_font_size: f64,
    pub max_font_size: f64,
    pub margin: f64,
    pub prefer_horizontal: f64,
    pub relative_scaling: f64,
    pub layout_seed: u64,
    pub color_seed: u64,
    pub background_color: String,
}

impl Default for WordCloudOptions {
    fn default() -> Self {
        Self {
            width: WORD_CLOUD_WIDTH,
            height: WORD_CLOUD_HEIGHT,
            max_words: WORD_CLOUD_LIMIT,
            min_font_size: 13.0,
            max_font_size: 54.0,
            margin: 3.0,
            prefer_horizontal: 0.72,
            relative_scaling: 0.55,
            layout_seed: 42,
            color_seed: 0,
            background_color: "#ffffff".to_string(),
        }
    }
}

/// Deterministic SplitMix64 PRNG (zero external RNG dependencies).
struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    fn new(seed: u64) -> Self {
        Self {
            state: seed.wrapping_add(0x9E37_79B9_7F4A_7C15),
        }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_f64(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) / ((1u64 << 53) as f64)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Rect {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl Rect {
    fn intersects(&self, other: &Rect) -> bool {
        self.x0 < other.x1 && self.x1 > other.x0 && self.y0 < other.y1 && self.y1 > other.y0
    }
}

#[derive(Debug, Clone)]
struct PlacedWord {
    word: String,
    count: i64,
    cx: f64,
    cy: f64,
    font_size: f64,
    vertical: bool,
    color: &'static str,
}

fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn estimate_text_size(word: &str, font_size: f64) -> (f64, f64) {
    let mut width_units = 0.0_f64;
    for ch in word.chars() {
        let unit = if (ch as u32) >= 0x2E80 {
            1.02
        } else if ch.is_ascii_uppercase() {
            0.68
        } else if matches!(ch, 'i' | 'l' | '1' | '!' | '.' | ',' | ':' | ';' | '|' | '-') {
            0.40
        } else if ch.is_ascii_alphanumeric() {
            0.58
        } else {
            0.65
        };
        width_units += unit;
    }
    let width = (width_units * font_size).max(font_size * 0.8);
    let height = font_size * 1.15;
    (width, height)
}

fn collect_frequencies(word_counts: &[ChartDatum], max_words: usize) -> Vec<(String, i64)> {
    let mut freq: HashMap<String, i64> = HashMap::new();
    for item in word_counts {
        let value = item.value.or(item.count).unwrap_or(0);
        if value <= 0 {
            continue;
        }
        if let Some(clean) = clean_word_token(&item.name) {
            *freq.entry(clean).or_insert(0) += value;
        }
    }
    let mut items: Vec<(String, i64)> = freq.into_iter().collect();
    items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    if max_words > 0 && items.len() > max_words {
        items.truncate(max_words);
    }
    items
}

#[derive(Debug, Clone, Copy)]
struct CanvasBounds {
    width: f64,
    height: f64,
    margin: f64,
}

fn try_place(
    word: &str,
    font_size: f64,
    vertical: bool,
    canvas: CanvasBounds,
    placed_rects: &[Rect],
    start_angle: f64,
) -> Option<(f64, f64, Rect)> {
    let CanvasBounds {
        width,
        height,
        margin,
    } = canvas;
    let (raw_w, raw_h) = estimate_text_size(word, font_size);
    let (box_w, box_h) = if vertical {
        (raw_h, raw_w)
    } else {
        (raw_w, raw_h)
    };
    let padded_w = box_w + margin * 2.0;
    let padded_h = box_h + margin * 2.0;

    if padded_w > width - 8.0 || padded_h > height - 8.0 {
        return None;
    }

    let center_x = width * 0.5;
    let center_y = height * 0.5;
    let aspect = width / height.max(1.0);
    let max_radius = (width.hypot(height)) * 0.55;

    let mut t = 0.0_f64;
    for step in 0..700 {
        let radius = 2.4 * t;
        if radius > max_radius {
            break;
        }
        let angle = start_angle + t;
        let cx = center_x + radius * angle.cos() * aspect * 0.78;
        let cy = center_y + radius * angle.sin() * 0.78;

        let rect = Rect {
            x0: cx - padded_w * 0.5,
            y0: cy - padded_h * 0.5,
            x1: cx + padded_w * 0.5,
            y1: cy + padded_h * 0.5,
        };

        if rect.x0 >= 4.0
            && rect.y0 >= 4.0
            && rect.x1 <= width - 4.0
            && rect.y1 <= height - 4.0
            && !placed_rects.iter().any(|existing| rect.intersects(existing))
        {
            return Some((cx, cy, rect));
        }

        // Advance faster at larger radii for smooth, fast convergence.
        t += if step < 80 { 0.28 } else { 0.36 };
    }

    None
}

/// Generate a deterministic standalone SVG word cloud string.
///
/// Returns an empty string when there are no valid positive-frequency words.
pub fn render_word_cloud_svg_with_options(
    word_counts: &[ChartDatum],
    options: &WordCloudOptions,
) -> String {
    let items = collect_frequencies(word_counts, options.max_words);
    if items.is_empty() {
        return String::new();
    }

    let width = f64::from(options.width.max(64));
    let height = f64::from(options.height.max(64));
    let max_freq = items.first().map(|(_, v)| *v).unwrap_or(1) as f64;
    let min_freq = items.last().map(|(_, v)| *v).unwrap_or(1) as f64;
    let total = items.len();

    let mut layout_rng = DeterministicRng::new(options.layout_seed);
    let mut color_rng = DeterministicRng::new(options.color_seed);

    let mut placed_rects: Vec<Rect> = Vec::with_capacity(total);
    let mut placed_words: Vec<PlacedWord> = Vec::with_capacity(total);

    for (rank, (word, count)) in items.into_iter().enumerate() {
        let freq_norm = if (max_freq - min_freq).abs() < f64::EPSILON {
            1.0 - (rank as f64 / total.max(1) as f64) * 0.45
        } else {
            ((count as f64 - min_freq) / (max_freq - min_freq)).clamp(0.0, 1.0)
        };
        let rank_norm = 1.0 - (rank as f64 / total.max(1) as f64);
        let weight = options.relative_scaling * freq_norm + (1.0 - options.relative_scaling) * rank_norm;
        let mut font_size =
            options.min_font_size + weight * (options.max_font_size - options.min_font_size);

        // Cap font size so long tokens fit comfortably within the canvas width.
        let (est_w, _) = estimate_text_size(&word, font_size);
        let max_allowed_w = width * 0.82;
        if est_w > max_allowed_w {
            font_size = (font_size * (max_allowed_w / est_w)).max(options.min_font_size);
        }

        let prefer_vertical =
            rank >= 4 && word.chars().count() <= 6 && layout_rng.next_f64() > options.prefer_horizontal;
        let orientations = if prefer_vertical {
            [true, false]
        } else {
            [false, true]
        };
        let start_angle = layout_rng.next_f64() * std::f64::consts::TAU;
        let color = CARTO_PRISM_PALETTE[color_rng.next_usize(CARTO_PRISM_PALETTE.len())];

        let canvas = CanvasBounds {
            width,
            height,
            margin: options.margin,
        };
        let mut placed = None;
        let mut candidate_size = font_size;
        for _scale_try in 0..3 {
            for &vertical in &orientations {
                if let Some((cx, cy, rect)) = try_place(
                    &word,
                    candidate_size,
                    vertical,
                    canvas,
                    &placed_rects,
                    start_angle,
                ) {
                    placed = Some((cx, cy, rect, candidate_size, vertical));
                    break;
                }
            }
            if placed.is_some() {
                break;
            }
            candidate_size = (candidate_size * 0.84).max(options.min_font_size * 0.85);
        }

        if let Some((cx, cy, rect, final_size, vertical)) = placed {
            placed_rects.push(rect);
            placed_words.push(PlacedWord {
                word,
                count,
                cx,
                cy,
                font_size: final_size,
                vertical,
                color,
            });
        }
    }

    if placed_words.is_empty() {
        return String::new();
    }

    let bg = xml_escape(&options.background_color);
    let mut svg = String::with_capacity(placed_words.len() * 140 + 256);
    let _ = writeln!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {} {}\" width=\"{}\" height=\"{}\" role=\"img\" aria-label=\"词云图\">",
        options.width, options.height, options.width, options.height
    );
    let _ = writeln!(
        svg,
        "  <rect width=\"100%\" height=\"100%\" fill=\"{bg}\"/>"
    );
    let _ = writeln!(
        svg,
        "  <g font-family=\"&quot;Microsoft YaHei&quot;, &quot;PingFang SC&quot;, &quot;Noto Sans CJK SC&quot;, &quot;SimHei&quot;, sans-serif\" font-weight=\"600\" text-anchor=\"middle\" dominant-baseline=\"central\">"
    );

    for item in placed_words {
        let escaped_word = xml_escape(&item.word);
        let transform = if item.vertical {
            format!(" transform=\"rotate(-90 {:.1} {:.1})\"", item.cx, item.cy)
        } else {
            String::new()
        };
        let _ = writeln!(
            svg,
            "    <g><title>{escaped_word}：{}</title><text x=\"{:.1}\" y=\"{:.1}\" font-size=\"{:.1}\" fill=\"{}\"{transform}>{escaped_word}</text></g>",
            item.count, item.cx, item.cy, item.font_size, item.color
        );
    }

    svg.push_str("  </g>\n</svg>\n");
    svg
}

/// Generate a deterministic standalone SVG word cloud with default 800x440 CARTO Prism settings.
pub fn render_word_cloud_svg(word_counts: &[ChartDatum]) -> String {
    render_word_cloud_svg_with_options(word_counts, &WordCloudOptions::default())
}

/// Generate a `data:image/svg+xml;base64,...` data URL from `word_counts` (or empty string if none).
pub fn render_word_cloud_data_url(word_counts: &[ChartDatum]) -> String {
    let svg = render_word_cloud_svg(word_counts);
    if svg.is_empty() {
        return String::new();
    }
    format!(
        "data:image/svg+xml;base64,{}",
        BASE64_STANDARD.encode(svg.as_bytes())
    )
}
