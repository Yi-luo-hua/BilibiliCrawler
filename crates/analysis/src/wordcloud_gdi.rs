//! Native Windows GDI + integral-image high-DPI PNG word cloud renderer.
//!
//! Faithfully implements two built-in presets:
//! - [`WordCloudTheme::Light`]: `SimHei` (400), `UniformFill`, `prefer_horizontal = 0.72`,
//!   `#FFFFFF` background, CARTO Prism 11-color palette, seed `42`.
//! - [`WordCloudTheme::Dark`]: `DengXian` (700), `CenterSpiral`, `prefer_horizontal = 1.0`,
//!   `#111827` background, Dark Neon 10-color palette, seed `777`.

/// Visual preset for native GDI PNG word cloud rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WordCloudTheme {
    /// 亮色经典：`SimHei` (400), `UniformFill`, `prefer_horizontal = 0.72`, `#FFFFFF`, CARTO Prism.
    #[default]
    Light,
    /// 暗色全横排：`DengXian` (700), `CenterSpiral`, `prefer_horizontal = 1.0`, `#111827`, Dark Neon.
    Dark,
}

impl WordCloudTheme {
    /// Resolve effective theme from explicit `word_cloud_theme` (`"light"` | `"dark"` | `"auto"`)
    /// and fallback desktop `ui_theme` (`"light"` | `"dark"`).
    pub fn resolve(word_cloud_theme: Option<&str>, ui_theme: Option<&str>) -> Self {
        match word_cloud_theme
            .map(|value| value.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("light") => Self::Light,
            Some("dark") => Self::Dark,
            _ => {
                if ui_theme
                    .map(|value| value.trim().eq_ignore_ascii_case("dark"))
                    .unwrap_or(false)
                {
                    Self::Dark
                } else {
                    Self::Light
                }
            }
        }
    }

    /// Canonical lowercase preset name (`"light"` or `"dark"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::collections::{BTreeMap, HashMap};
    use std::f32::consts::TAU;
    use std::ffi::c_void;
    use std::ptr::null_mut;

    use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
    use base64::Engine as _;

    use super::WordCloudTheme;
    use crate::types::ChartDatum;
    use crate::word_segment::clean_word_token;

    pub const LOGICAL_WIDTH: usize = 800;
    pub const LOGICAL_HEIGHT: usize = 440;
    pub const RENDER_SCALE: usize = 2;
    pub const OUTPUT_WIDTH: u32 = (LOGICAL_WIDTH * RENDER_SCALE) as u32;
    pub const OUTPUT_HEIGHT: u32 = (LOGICAL_HEIGHT * RENDER_SCALE) as u32;

    const CANVAS_PAD: usize = 6;
    const WORD_MARGIN: usize = 2;
    const ALPHA_THRESHOLD: u8 = 16;
    const MAX_WORDS: usize = 80;

    const GGO_GRAY8_BITMAP: u32 = 6;
    const GDI_ERROR: u32 = 0xFFFF_FFFF;
    const DEFAULT_CHARSET: u32 = 1;
    const OUT_TT_PRECIS: u32 = 4;
    const CLIP_DEFAULT_PRECIS: u32 = 0;
    const ANTIALIASED_QUALITY: u32 = 4;

    #[allow(clippy::upper_case_acronyms)]
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct POINT {
        x: i32,
        y: i32,
    }

    #[allow(clippy::upper_case_acronyms)]
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct GLYPHMETRICS {
        gm_black_box_x: u32,
        gm_black_box_y: u32,
        gm_pt_glyph_origin: POINT,
        gm_cell_inc_x: i16,
        gm_cell_inc_y: i16,
    }

    #[allow(clippy::upper_case_acronyms)]
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct FIXED {
        fract: u16,
        value: i16,
    }

    #[allow(clippy::upper_case_acronyms)]
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MAT2 {
        e_m11: FIXED,
        e_m12: FIXED,
        e_m21: FIXED,
        e_m22: FIXED,
    }

    const IDENTITY_MAT2: MAT2 = MAT2 {
        e_m11: FIXED { fract: 0, value: 1 },
        e_m12: FIXED { fract: 0, value: 0 },
        e_m21: FIXED { fract: 0, value: 0 },
        e_m22: FIXED { fract: 0, value: 1 },
    };

    #[link(name = "gdi32")]
    extern "system" {
        fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
        fn DeleteDC(hdc: *mut c_void) -> i32;
        fn CreateFontW(
            c_height: i32,
            c_width: i32,
            c_escapement: i32,
            c_orientation: i32,
            c_weight: i32,
            b_italic: u32,
            b_underline: u32,
            b_strike_out: u32,
            i_char_set: u32,
            i_out_precision: u32,
            i_clip_precision: u32,
            i_quality: u32,
            i_pitch_and_family: u32,
            psz_face_name: *const u16,
        ) -> *mut c_void;
        fn SelectObject(hdc: *mut c_void, h: *mut c_void) -> *mut c_void;
        fn DeleteObject(ho: *mut c_void) -> i32;
        fn GetGlyphOutlineW(
            hdc: *mut c_void,
            u_char: u32,
            fu_format: u32,
            lpgm: *mut GLYPHMETRICS,
            cj_buffer: u32,
            pv_buffer: *mut u8,
            lpmat2: *const MAT2,
        ) -> u32;
    }

    struct GdiFont {
        hdc: *mut c_void,
        initial_font: *mut c_void,
        face_utf16: Vec<u16>,
        weight: i32,
        cache: HashMap<i32, *mut c_void>,
        glyph_buf: Vec<u8>,
    }

    impl GdiFont {
        fn new(face_name: &str, weight: i32) -> Result<Self, String> {
            let hdc = unsafe { CreateCompatibleDC(null_mut()) };
            if hdc.is_null() {
                return Err(format!("CreateCompatibleDC failed for font {face_name}"));
            }
            let mut face_utf16: Vec<u16> = face_name.encode_utf16().collect();
            face_utf16.push(0);
            Ok(Self {
                hdc,
                initial_font: null_mut(),
                face_utf16,
                weight,
                cache: HashMap::new(),
                glyph_buf: Vec::with_capacity(4096),
            })
        }

        fn select_size(&mut self, font_size: f32) -> Result<(), String> {
            let px = font_size.round().max(1.0) as i32;
            let hfont = if let Some(&existing) = self.cache.get(&px) {
                existing
            } else {
                let created = unsafe {
                    CreateFontW(
                        -px,
                        0,
                        0,
                        0,
                        self.weight,
                        0,
                        0,
                        0,
                        DEFAULT_CHARSET,
                        OUT_TT_PRECIS,
                        CLIP_DEFAULT_PRECIS,
                        ANTIALIASED_QUALITY,
                        0,
                        self.face_utf16.as_ptr(),
                    )
                };
                if created.is_null() {
                    return Err(format!("CreateFontW failed at size {px}"));
                }
                self.cache.insert(px, created);
                created
            };

            let prev = unsafe { SelectObject(self.hdc, hfont) };
            if self.initial_font.is_null() && !prev.is_null() {
                self.initial_font = prev;
            }
            Ok(())
        }
    }

    impl Drop for GdiFont {
        fn drop(&mut self) {
            unsafe {
                if !self.initial_font.is_null() {
                    SelectObject(self.hdc, self.initial_font);
                }
                for &hfont in self.cache.values() {
                    DeleteObject(hfont);
                }
                if !self.hdc.is_null() {
                    DeleteDC(self.hdc);
                }
            }
        }
    }

    #[derive(Clone, Copy)]
    enum LayoutMode {
        UniformFill,
        CenterSpiral,
    }

    #[derive(Clone, Copy)]
    struct Rgb(u8, u8, u8);

    impl Rgb {
        const fn from_hex(hex: u32) -> Self {
            Self(
                ((hex >> 16) & 0xFF) as u8,
                ((hex >> 8) & 0xFF) as u8,
                (hex & 0xFF) as u8,
            )
        }
    }

    const CARTO_PRISM: &[Rgb] = &[
        Rgb::from_hex(0x5F4690),
        Rgb::from_hex(0x1D6996),
        Rgb::from_hex(0x38A6A5),
        Rgb::from_hex(0x0F8554),
        Rgb::from_hex(0x73AF48),
        Rgb::from_hex(0xEDAD08),
        Rgb::from_hex(0xE17C05),
        Rgb::from_hex(0xCC503E),
        Rgb::from_hex(0x94346E),
        Rgb::from_hex(0x6F4070),
        Rgb::from_hex(0x994E95),
    ];

    const DARK_NEON: &[Rgb] = &[
        Rgb::from_hex(0x60A5FA),
        Rgb::from_hex(0x34D399),
        Rgb::from_hex(0xF472B6),
        Rgb::from_hex(0xFBBF24),
        Rgb::from_hex(0xA78BFA),
        Rgb::from_hex(0x2DD4BF),
        Rgb::from_hex(0xFB7185),
        Rgb::from_hex(0x38BDF8),
        Rgb::from_hex(0xA3E635),
        Rgb::from_hex(0xFB923C),
    ];

    struct ThemePreset {
        face_name: &'static str,
        weight: i32,
        layout: LayoutMode,
        prefer_horizontal: f32,
        background: Rgb,
        palette: &'static [Rgb],
        seed: u64,
    }

    fn preset_for_theme(theme: WordCloudTheme) -> ThemePreset {
        match theme {
            WordCloudTheme::Light => ThemePreset {
                face_name: "SimHei",
                weight: 400,
                layout: LayoutMode::UniformFill,
                prefer_horizontal: 0.72,
                background: Rgb::from_hex(0xFFFFFF),
                palette: CARTO_PRISM,
                seed: 42,
            },
            WordCloudTheme::Dark => ThemePreset {
                face_name: "DengXian",
                weight: 700,
                layout: LayoutMode::CenterSpiral,
                prefer_horizontal: 1.0,
                background: Rgb::from_hex(0x111827),
                palette: DARK_NEON,
                seed: 777,
            },
        }
    }

    struct SplitMix64 {
        state: u64,
    }

    impl SplitMix64 {
        fn new(seed: u64) -> Self {
            Self { state: seed }
        }

        fn next_u64(&mut self) -> u64 {
            self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn next_f32(&mut self) -> f32 {
            ((self.next_u64() >> 40) as f32) / ((1u32 << 24) as f32)
        }

        fn gen_range(&mut self, upper: usize) -> usize {
            if upper <= 1 {
                return 0;
            }
            (self.next_u64() % (upper as u64)) as usize
        }
    }

    struct GlyphMask {
        width: usize,
        height: usize,
        alpha: Vec<u8>,
    }

    fn rasterize_word(
        font: &mut GdiFont,
        text: &str,
        font_size: f32,
        vertical: bool,
    ) -> Result<GlyphMask, String> {
        struct PlacedChar {
            gx: i32,
            gy: i32,
            w: usize,
            h: usize,
            stride: usize,
            bitmap: Vec<u8>,
        }

        font.select_size(font_size)?;

        let mut chars = Vec::new();
        let mut pen_x: i32 = 0;

        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;

        for ch in text.chars() {
            let mut gm = GLYPHMETRICS::default();
            let bytes_needed = unsafe {
                GetGlyphOutlineW(
                    font.hdc,
                    ch as u32,
                    GGO_GRAY8_BITMAP,
                    &mut gm,
                    0,
                    null_mut(),
                    &IDENTITY_MAT2,
                )
            };
            if bytes_needed == GDI_ERROR {
                continue;
            }
            if bytes_needed > 0 && gm.gm_black_box_x > 0 && gm.gm_black_box_y > 0 {
                let needed = bytes_needed as usize;
                font.glyph_buf.resize(needed, 0);
                let mut gm2 = GLYPHMETRICS::default();
                let got = unsafe {
                    GetGlyphOutlineW(
                        font.hdc,
                        ch as u32,
                        GGO_GRAY8_BITMAP,
                        &mut gm2,
                        bytes_needed,
                        font.glyph_buf.as_mut_ptr(),
                        &IDENTITY_MAT2,
                    )
                };
                if got != GDI_ERROR && got > 0 {
                    let w = gm2.gm_black_box_x as usize;
                    let h = gm2.gm_black_box_y as usize;
                    let stride = (w + 3) & !3;
                    if stride * h <= got as usize {
                        let gx = pen_x + gm2.gm_pt_glyph_origin.x;
                        let gy = -gm2.gm_pt_glyph_origin.y;
                        let cx2 = gx + w as i32;
                        let cy2 = gy + h as i32;
                        min_x = min_x.min(gx);
                        min_y = min_y.min(gy);
                        max_x = max_x.max(cx2);
                        max_y = max_y.max(cy2);
                        chars.push(PlacedChar {
                            gx,
                            gy,
                            w,
                            h,
                            stride,
                            bitmap: font.glyph_buf[..got as usize].to_vec(),
                        });
                    }
                }
            }
            pen_x += gm.gm_cell_inc_x as i32;
        }

        if chars.is_empty() || min_x >= max_x || min_y >= max_y {
            return Ok(GlyphMask {
                width: 0,
                height: 0,
                alpha: Vec::new(),
            });
        }

        let w = (max_x - min_x) as usize;
        let h = (max_y - min_y) as usize;
        let mut alpha = vec![0u8; w * h];

        for c in chars {
            let ox = (c.gx - min_x) as usize;
            let oy = (c.gy - min_y) as usize;
            for row in 0..c.h {
                let dst_row = (oy + row) * w + ox;
                let src_row = row * c.stride;
                for col in 0..c.w {
                    let g64 = c.bitmap[src_row + col];
                    let a = ((g64 as u16 * 255 + 32) / 64).min(255) as u8;
                    let dst = &mut alpha[dst_row + col];
                    if a > *dst {
                        *dst = a;
                    }
                }
            }
        }

        if !vertical {
            return Ok(GlyphMask {
                width: w,
                height: h,
                alpha,
            });
        }

        // 90° counter-clockwise rotation: reading bottom-to-top, upright.
        let new_w = h;
        let new_h = w;
        let mut rotated = vec![0u8; new_w * new_h];
        for y in 0..h {
            let row_off = y * w;
            for x in 0..w {
                let nx = y;
                let ny = w - 1 - x;
                rotated[ny * new_w + nx] = alpha[row_off + x];
            }
        }

        Ok(GlyphMask {
            width: new_w,
            height: new_h,
            alpha: rotated,
        })
    }

    struct OccupancyGrid {
        width: usize,
        height: usize,
        occ: Vec<u8>,
        sat: Vec<u32>,
    }

    impl OccupancyGrid {
        fn new(width: usize, height: usize) -> Self {
            Self {
                width,
                height,
                occ: vec![0u8; width * height],
                sat: vec![0u32; (width + 1) * (height + 1)],
            }
        }

        fn rebuild_sat(&mut self) {
            let stride = self.width + 1;
            self.sat[..stride].fill(0);
            for y in 0..self.height {
                let mut row_sum = 0u32;
                let occ_row = &self.occ[y * self.width..(y + 1) * self.width];
                let prev_start = y * stride;
                let cur_start = (y + 1) * stride;
                self.sat[cur_start] = 0;
                for (x, &cell) in occ_row.iter().enumerate() {
                    row_sum += cell as u32;
                    self.sat[cur_start + x + 1] = self.sat[prev_start + x + 1] + row_sum;
                }
            }
        }

        #[inline]
        fn is_free(&self, x: usize, y: usize, bw: usize, bh: usize) -> bool {
            let x2 = x + bw;
            let y2 = y + bh;
            if x2 > self.width || y2 > self.height {
                return false;
            }
            let stride = self.width + 1;
            let sum = self.sat[y2 * stride + x2] + self.sat[y * stride + x]
                - self.sat[y * stride + x2]
                - self.sat[y2 * stride + x];
            sum == 0
        }

        /// Dilate actual ink pixels by `margin` using a fast 2-pass separable box filter,
        /// then stamp into `occ`. White cavities inside large glyphs remain open.
        fn stamp_ink(&mut self, px: usize, py: usize, mask: &GlyphMask, margin: usize) {
            if mask.width == 0 || mask.height == 0 {
                return;
            }
            let x0 = px.saturating_sub(margin);
            let y0 = py.saturating_sub(margin);
            let x1 = (px + mask.width + margin).min(self.width);
            let y1 = (py + mask.height + margin).min(self.height);
            let region_w = x1 - x0;

            let mut horiz = vec![0u8; region_w * mask.height];
            for ly in 0..mask.height {
                let src_row = &mask.alpha[ly * mask.width..(ly + 1) * mask.width];
                let dst_row = &mut horiz[ly * region_w..(ly + 1) * region_w];
                for (lx, &a) in src_row.iter().enumerate() {
                    if a > ALPHA_THRESHOLD {
                        let gx = px + lx;
                        let lo = gx.saturating_sub(margin).max(x0) - x0;
                        let hi = (gx + margin + 1).min(x1) - x0;
                        dst_row[lo..hi].fill(1);
                    }
                }
            }

            for ly in 0..mask.height {
                let gy = py + ly;
                let row_src = &horiz[ly * region_w..(ly + 1) * region_w];
                let y_lo = gy.saturating_sub(margin).max(y0);
                let y_hi = (gy + margin + 1).min(y1);
                for yy in y_lo..y_hi {
                    let occ_row = &mut self.occ[yy * self.width + x0..yy * self.width + x1];
                    for (rx, &val) in row_src.iter().enumerate() {
                        if val != 0 {
                            occ_row[rx] = 1;
                        }
                    }
                }
            }
        }
    }

    struct PlacedWord<'a> {
        text: &'a str,
        x: usize,
        y: usize,
        layout_w: usize,
        layout_h: usize,
        font_size: f32,
        vertical: bool,
        color: Rgb,
    }

    fn find_slot_uniform(
        grid: &OccupancyGrid,
        bw: usize,
        bh: usize,
        prng: &mut SplitMix64,
        candidates: &mut Vec<(usize, usize)>,
    ) -> Option<(usize, usize)> {
        if bw + 2 * CANVAS_PAD > grid.width || bh + 2 * CANVAS_PAD > grid.height {
            return None;
        }
        candidates.clear();
        let max_x = grid.width - CANVAS_PAD - bw;
        let max_y = grid.height - CANVAS_PAD - bh;
        let mut y = CANVAS_PAD;
        while y <= max_y {
            let mut x = CANVAS_PAD;
            while x <= max_x {
                if grid.is_free(x, y, bw, bh) {
                    candidates.push((x, y));
                }
                x += 2;
            }
            y += 2;
        }
        if candidates.is_empty() {
            return None;
        }
        let idx = prng.gen_range(candidates.len());
        Some(candidates[idx])
    }

    fn find_slot_spiral(
        grid: &OccupancyGrid,
        bw: usize,
        bh: usize,
        prng: &mut SplitMix64,
    ) -> Option<(usize, usize)> {
        if bw + 2 * CANVAS_PAD > grid.width || bh + 2 * CANVAS_PAD > grid.height {
            return None;
        }
        let min_x = CANVAS_PAD as isize;
        let min_y = CANVAS_PAD as isize;
        let max_x = (grid.width - CANVAS_PAD - bw) as isize;
        let max_y = (grid.height - CANVAS_PAD - bh) as isize;

        let cx = (grid.width as f32) * 0.5 - (bw as f32) * 0.5;
        let cy = (grid.height as f32) * 0.5 - (bh as f32) * 0.5;

        let cx_i = cx.round() as isize;
        let cy_i = cy.round() as isize;
        if cx_i >= min_x
            && cx_i <= max_x
            && cy_i >= min_y
            && cy_i <= max_y
            && grid.is_free(cx_i as usize, cy_i as usize, bw, bh)
        {
            return Some((cx_i as usize, cy_i as usize));
        }

        let aspect = (grid.width as f32) / (grid.height as f32);
        let theta0 = prng.next_f32() * TAU;
        let b = 1.25_f32;
        let ds = 2.5_f32;
        let max_ry = ((grid.height as f32) * 0.55) + (bh as f32) * 0.5;
        let max_t = max_ry / b;

        let mut t = 0.2_f32;
        let mut last_x = isize::MIN;
        let mut last_y = isize::MIN;

        while t <= max_t {
            let ry = b * t;
            let rx = ry * aspect;
            let angle = theta0 + t;
            let x = (cx + rx * angle.cos()).round() as isize;
            let y = (cy + ry * angle.sin()).round() as isize;

            if (x != last_x || y != last_y)
                && x >= min_x
                && x <= max_x
                && y >= min_y
                && y <= max_y
            {
                last_x = x;
                last_y = y;
                if grid.is_free(x as usize, y as usize, bw, bh) {
                    return Some((x as usize, y as usize));
                }
            }

            let approx_r = (rx + ry) * 0.5;
            let dt = (ds / approx_r.max(4.0)).clamp(0.015, 0.35);
            t += dt;
        }
        None
    }

    fn collect_words(word_counts: &[ChartDatum]) -> Vec<(String, f32)> {
        let mut aggregated: BTreeMap<String, (String, i64)> = BTreeMap::new();
        for item in word_counts {
            let value = item.value.or(item.count).unwrap_or(0);
            if value <= 0 {
                continue;
            }
            if let Some(clean_key) = clean_word_token(&item.name) {
                let display = item.name.trim();
                aggregated
                    .entry(clean_key)
                    .and_modify(|(_, count)| *count = count.saturating_add(value))
                    .or_insert_with(|| (display.to_string(), value));
            }
        }
        let mut sorted: Vec<(String, String, i64)> = aggregated
            .into_iter()
            .map(|(key, (display, count))| (key, display, count))
            .collect();
        sorted.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        sorted.truncate(MAX_WORDS);
        sorted
            .into_iter()
            .map(|(_, display, count)| (display, count as f32))
            .collect()
    }

    /// Render a deterministic 1600×880 high-DPI RGB PNG word cloud in memory using Windows GDI.
    ///
    /// Returns `Ok(Vec::new())` when `word_counts` contains no valid positive-frequency tokens.
    pub fn render_word_cloud_png_bytes(
        word_counts: &[ChartDatum],
        theme: WordCloudTheme,
    ) -> Result<Vec<u8>, String> {
        let sorted = collect_words(word_counts);
        if sorted.is_empty() {
            return Ok(Vec::new());
        }

        let spec = preset_for_theme(theme);
        let mut font = GdiFont::new(spec.face_name, spec.weight)?;
        let mut prng = SplitMix64::new(spec.seed);
        let mut grid = OccupancyGrid::new(LOGICAL_WIDTH, LOGICAL_HEIGHT);
        let mut candidates = Vec::with_capacity(65536);
        let mut placed = Vec::with_capacity(sorted.len());

        let relative_scaling = 0.55_f32;
        let min_font_size = 8.0_f32;
        let font_step = 2.0_f32;
        let mut last_freq = sorted.first().map(|(_, v)| *v).unwrap_or(1.0);
        let first_len = sorted
            .first()
            .map(|(w, _)| w.chars().count().max(2))
            .unwrap_or(2) as f32;
        let mut last_font_size =
            (170.0_f32.min((LOGICAL_WIDTH as f32 * 0.72) / first_len)).clamp(64.0, 168.0);

        for (idx, (word, freq)) in sorted.iter().enumerate() {
            let freq = *freq;
            let start_size = if idx == 0 {
                last_font_size
            } else {
                let ratio = (freq / last_freq.max(1e-6)).min(1.0);
                ((relative_scaling * ratio + (1.0 - relative_scaling)) * last_font_size)
                    .clamp(min_font_size, 168.0)
            };

            let prefer_v =
                spec.prefer_horizontal < 1.0 && prng.next_f32() >= spec.prefer_horizontal;
            let orientations: &[bool] = if spec.prefer_horizontal >= 1.0 {
                &[false]
            } else if prefer_v {
                &[true, false]
            } else {
                &[false, true]
            };

            let mut current_size = start_size.round();
            let mut found = None;

            'search: while current_size >= min_font_size {
                for &vertical in orientations {
                    let mask = rasterize_word(&mut font, word, current_size, vertical)?;
                    if mask.width == 0 || mask.height == 0 {
                        continue;
                    }
                    let slot = match spec.layout {
                        LayoutMode::UniformFill => find_slot_uniform(
                            &grid,
                            mask.width,
                            mask.height,
                            &mut prng,
                            &mut candidates,
                        ),
                        LayoutMode::CenterSpiral => {
                            find_slot_spiral(&grid, mask.width, mask.height, &mut prng)
                        }
                    };
                    if let Some((px, py)) = slot {
                        found = Some((px, py, current_size, vertical, mask));
                        break 'search;
                    }
                }
                current_size -= font_step;
            }

            if let Some((px, py, chosen_size, vertical, mask)) = found {
                grid.stamp_ink(px, py, &mask, WORD_MARGIN);
                grid.rebuild_sat();

                let color = spec.palette[prng.gen_range(spec.palette.len())];
                placed.push(PlacedWord {
                    text: word.as_str(),
                    x: px,
                    y: py,
                    layout_w: mask.width,
                    layout_h: mask.height,
                    font_size: chosen_size,
                    vertical,
                    color,
                });
                last_freq = freq;
                last_font_size = chosen_size;
            }
        }

        if placed.is_empty() {
            return Ok(Vec::new());
        }

        let out_w = LOGICAL_WIDTH * RENDER_SCALE;
        let out_h = LOGICAL_HEIGHT * RENDER_SCALE;
        let mut rgb = vec![0u8; out_w * out_h * 3];
        for pixel in rgb.chunks_exact_mut(3) {
            pixel[0] = spec.background.0;
            pixel[1] = spec.background.1;
            pixel[2] = spec.background.2;
        }

        for item in &placed {
            let mask = rasterize_word(
                &mut font,
                item.text,
                item.font_size * (RENDER_SCALE as f32),
                item.vertical,
            )?;
            if mask.width == 0 || mask.height == 0 {
                continue;
            }
            let target_x = (item.x * RENDER_SCALE) as isize;
            let target_y = (item.y * RENDER_SCALE) as isize;
            let box_w = (item.layout_w * RENDER_SCALE) as isize;
            let box_h = (item.layout_h * RENDER_SCALE) as isize;

            let ox = (target_x + (box_w - mask.width as isize) / 2).max(0) as usize;
            let oy = (target_y + (box_h - mask.height as isize) / 2).max(0) as usize;

            for my in 0..mask.height {
                let cy = oy + my;
                if cy >= out_h {
                    break;
                }
                let mask_row = my * mask.width;
                let rgb_row = cy * out_w * 3;
                for mx in 0..mask.width {
                    let cx = ox + mx;
                    if cx >= out_w {
                        break;
                    }
                    let a = mask.alpha[mask_row + mx] as u16;
                    if a == 0 {
                        continue;
                    }
                    let idx = rgb_row + cx * 3;
                    if a == 255 {
                        rgb[idx] = item.color.0;
                        rgb[idx + 1] = item.color.1;
                        rgb[idx + 2] = item.color.2;
                    } else {
                        let inv = 255 - a;
                        rgb[idx] =
                            ((item.color.0 as u16 * a + rgb[idx] as u16 * inv + 127) / 255) as u8;
                        rgb[idx + 1] = ((item.color.1 as u16 * a
                            + rgb[idx + 1] as u16 * inv
                            + 127)
                            / 255) as u8;
                        rgb[idx + 2] = ((item.color.2 as u16 * a
                            + rgb[idx + 2] as u16 * inv
                            + 127)
                            / 255) as u8;
                    }
                }
            }
        }

        let mut png_bytes = Vec::with_capacity(out_w * out_h / 4);
        {
            let mut encoder = png::Encoder::new(&mut png_bytes, out_w as u32, out_h as u32);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_compression(png::Compression::Default);
            let mut png_writer = encoder
                .write_header()
                .map_err(|err| format!("PNG header encode failed: {err}"))?;
            png_writer
                .write_image_data(&rgb)
                .map_err(|err| format!("PNG image encode failed: {err}"))?;
            png_writer
                .finish()
                .map_err(|err| format!("PNG finish failed: {err}"))?;
        }

        Ok(png_bytes)
    }

    /// Render a deterministic `data:image/png;base64,...` data URL using Windows GDI.
    ///
    /// Returns `Ok(String::new())` when `word_counts` contains no valid positive-frequency tokens.
    pub fn render_word_cloud_png_data_url(
        word_counts: &[ChartDatum],
        theme: WordCloudTheme,
    ) -> Result<String, String> {
        let bytes = render_word_cloud_png_bytes(word_counts, theme)?;
        if bytes.is_empty() {
            return Ok(String::new());
        }
        Ok(format!(
            "data:image/png;base64,{}",
            BASE64_STANDARD.encode(bytes)
        ))
    }
}

#[cfg(windows)]
pub use imp::{
    render_word_cloud_png_bytes, render_word_cloud_png_data_url, LOGICAL_HEIGHT, LOGICAL_WIDTH,
    OUTPUT_HEIGHT, OUTPUT_WIDTH, RENDER_SCALE,
};
