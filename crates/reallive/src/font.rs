//! Glyph rasterisation for text windows, text objects and `grpTextout`.
//!
//! A [`FontSet`] holds a primary face and fallbacks: a character missing
//! from the primary face (a hanzi in a Chinese translation, a hangul
//! syllable, ...) is drawn from the first fallback that has it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use ab_glyph::{Font, FontArc, FontRef, FontVec, PxScale, ScaleFont, VariableFont, point};

const MAX_BUNDLED_FONT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_BUNDLED_FONTS: usize = 4;

fn face_supports_sc(font: &impl Font) -> bool {
    game_fs::font_supports_sc(|ch| font.glyph_id(ch).0 != 0)
}

/// One glyph as an 8-bit coverage map relative to the pen position on the
/// baseline.
#[derive(Debug, Clone, PartialEq)]
pub struct Glyph {
    pub width: usize,
    pub height: usize,
    pub left: i32,
    pub top: i32,
    pub coverage: Vec<u8>,
    /// Horizontal advance in pixels.
    pub advance: f32,
}

pub struct FontSet {
    faces: Vec<FontArc>,
    cache: HashMap<(char, u32, bool), Option<Rc<Glyph>>>,
}

impl std::fmt::Debug for FontSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FontSet({} faces)", self.faces.len())
    }
}

/// Fonts tried in order; the first that loads becomes primary and the
/// others are fallbacks.
#[cfg(not(target_arch = "wasm32"))]
const CANDIDATES: &[&str] = &[
    // macOS
    "/System/Library/Fonts/ヒラギノ角ゴシック W4.ttc",
    "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
    "/System/Library/Fonts/Hiragino Sans GB.ttc",
    "/System/Library/Fonts/PingFang.ttc",
    "/System/Library/Fonts/AppleSDGothicNeo.ttc",
    "/System/Library/Fonts/Supplemental/Osaka.ttf",
    "/Library/Fonts/Arial Unicode.ttf",
    // Windows
    r"C:\Windows\Fonts\msgothic.ttc",
    r"C:\Windows\Fonts\YuGothM.ttc",
    r"C:\Windows\Fonts\meiryo.ttc",
    r"C:\Windows\Fonts\msyh.ttc",
    r"C:\Windows\Fonts\mingliub.ttc",
    r"C:\Windows\Fonts\malgun.ttf",
    // Linux / BSD
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/OTF/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/fonts-japanese-gothic.ttf",
    "/usr/share/fonts/truetype/takao-gothic/TakaoGothic.ttf",
    "/usr/share/fonts/ipa-gothic/ipag.ttf",
    "/usr/share/fonts/wenquanyi/wqy-microhei/wqy-microhei.ttc",
    "romfs:/font.ttf",
];

fn load_faces_static(bytes: &'static [u8], prefer_sc: bool) -> Vec<FontArc> {
    if bytes.starts_with(b"ttcf") {
        let faces: Vec<FontRef<'static>> = (0..16)
            .filter_map(|index| FontRef::try_from_slice_and_index(bytes, index).ok())
            .collect();
        let preferred = if prefer_sc {
            faces
                .iter()
                .position(face_supports_sc)
                .or_else(|| faces.iter().position(|face| face.glyph_id('あ').0 != 0))
                .unwrap_or(0)
        } else {
            faces
                .iter()
                .position(|face| face.glyph_id('あ').0 != 0)
                .unwrap_or(0)
        };
        faces
            .into_iter()
            .nth(preferred)
            .map(|mut face| {
                let _ = face.set_variation(b"wght", 400.0);
                FontArc::new(face)
            })
            .into_iter()
            .collect()
    } else {
        FontRef::try_from_slice(bytes)
            .ok()
            .map(|mut face| {
                let _ = face.set_variation(b"wght", 400.0);
                FontArc::new(face)
            })
            .into_iter()
            .collect()
    }
}

fn load_faces(bytes: Vec<u8>, prefer_sc: bool) -> Vec<FontArc> {
    if !bytes.starts_with(b"ttcf") {
        return FontVec::try_from_vec(bytes)
            .ok()
            .map(|mut face| {
                let _ = face.set_variation(b"wght", 400.0);
                FontArc::new(face)
            })
            .into_iter()
            .collect();
    }
    // Collections: prefer an SC-capable face when font_priority is active,
    // else the first face that has kana, else the first face.
    let faces: Vec<FontVec> = (0..16)
        .filter_map(|index| FontVec::try_from_vec_and_index(bytes.clone(), index).ok())
        .collect();
    let preferred = if prefer_sc {
        faces
            .iter()
            .position(face_supports_sc)
            .or_else(|| faces.iter().position(|face| face.glyph_id('あ').0 != 0))
            .unwrap_or(0)
    } else {
        faces
            .iter()
            .position(|face| face.glyph_id('あ').0 != 0)
            .unwrap_or(0)
    };
    faces
        .into_iter()
        .nth(preferred)
        .map(|mut face| {
            let _ = face.set_variation(b"wght", 400.0);
            FontArc::new(face)
        })
        .into_iter()
        .collect()
}

fn is_font_file_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".ttf") || lower.ends_with(".otf") || lower.ends_with(".ttc")
}

fn discover_bundled_font_paths(root: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![root.to_path_buf()];
    if let Ok(entries) = game_fs::read_dir(root) {
        let mut subdirs: Vec<PathBuf> = entries
            .flatten()
            .filter(|entry| {
                if !entry.is_dir() {
                    return false;
                }
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                name == "fonts" || name == "font"
            })
            .map(|entry| entry.path())
            .collect();
        subdirs.sort_by_key(|p| p.to_string_lossy().to_ascii_lowercase());
        dirs.extend(subdirs);
    }
    let mut paths = Vec::new();
    for dir in dirs {
        let Ok(entries) = game_fs::read_dir(&dir) else {
            continue;
        };
        let mut dir_fonts: Vec<PathBuf> = entries
            .flatten()
            .filter(|entry| {
                entry.is_file() && is_font_file_name(&entry.file_name().to_string_lossy())
            })
            .map(|entry| entry.path())
            .collect();
        dir_fonts.sort_by_key(|p| p.to_string_lossy().to_ascii_lowercase());
        paths.extend(dir_fonts);
    }
    paths.truncate(MAX_BUNDLED_FONTS);
    paths
}

impl FontSet {
    pub fn empty() -> Self {
        Self {
            faces: Vec::new(),
            cache: HashMap::new(),
        }
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self {
            faces: load_faces(bytes, false),
            cache: HashMap::new(),
        }
    }

    /// Loads explicit host/overlay fonts first, then any bundled `.ttf`/`.otf`/`.ttc`
    /// fonts in the game root (or `font/`/`fonts/`), followed by embedded static and
    /// system CJK fallback fonts. When `font_priority` is enabled (via `RTXTTHK1`),
    /// game-bundled and overlay fonts that natively cover all 24 canonical SC probe
    /// characters are preserved as primary (with embedded/host CJK kept as fallback),
    /// while non-SC or subsetted fonts are demoted behind the CJK fallback font.
    pub fn load_for_game(root: &Path) -> Self {
        Self::load_for_game_with_priority(root, game_fs::text_hook_font_priority())
    }

    pub fn load_for_game_with_priority(root: &Path, font_priority: bool) -> Self {
        let host_fonts = game_fs::host_fonts();
        let default_fonts: Vec<_> = game_fs::default_host_font().into_iter().collect();
        let static_fonts = game_fs::static_host_fonts();
        Self::load_with_sources(
            root,
            font_priority,
            &host_fonts,
            &default_fonts,
            &static_fonts,
            true,
        )
    }

    fn load_with_sources(
        root: &Path,
        font_priority: bool,
        host_fonts: &[Arc<Vec<u8>>],
        default_fonts: &[Arc<Vec<u8>>],
        static_fonts: &[&'static [u8]],
        include_native_fallbacks: bool,
    ) -> Self {
        if !font_priority {
            let mut faces = Vec::new();
            for bytes in host_fonts {
                faces.extend(load_faces(bytes.as_ref().clone(), false));
            }
            if !root.as_os_str().is_empty() {
                for path in discover_bundled_font_paths(root) {
                    let Ok(len) = game_fs::file_len(&path) else {
                        continue;
                    };
                    if len == 0 || len > MAX_BUNDLED_FONT_BYTES {
                        continue;
                    }
                    if let Ok(bytes) = game_fs::read(&path) {
                        faces.extend(load_faces(bytes, false));
                    }
                }
            }
            for bytes in default_fonts {
                faces.extend(load_faces(bytes.as_ref().clone(), false));
            }
            for &bytes in static_fonts {
                faces.extend(load_faces_static(bytes, false));
            }
            if include_native_fallbacks {
                Self::append_native_fallbacks(&mut faces, false);
            }
            return Self {
                faces,
                cache: HashMap::new(),
            };
        }

        let mut sc_host = Vec::new();
        let mut non_sc_host = Vec::new();
        for bytes in host_fonts {
            for face in load_faces(bytes.as_ref().clone(), true) {
                if face_supports_sc(&face) {
                    sc_host.push(face);
                } else {
                    non_sc_host.push(face);
                }
            }
        }

        let mut sc_bundled = Vec::new();
        let mut non_sc_bundled = Vec::new();
        if !root.as_os_str().is_empty() {
            for path in discover_bundled_font_paths(root) {
                let Ok(len) = game_fs::file_len(&path) else {
                    continue;
                };
                if len == 0 || len > MAX_BUNDLED_FONT_BYTES {
                    continue;
                }
                if let Ok(bytes) = game_fs::read(&path) {
                    for face in load_faces(bytes, true) {
                        if face_supports_sc(&face) {
                            sc_bundled.push(face);
                        } else {
                            non_sc_bundled.push(face);
                        }
                    }
                }
            }
        }

        let mut static_cjk = Vec::new();
        for bytes in default_fonts {
            static_cjk.extend(load_faces(bytes.as_ref().clone(), true));
        }
        for &bytes in static_fonts {
            static_cjk.extend(load_faces_static(bytes, true));
        }

        let mut native_all = Vec::new();
        if include_native_fallbacks {
            Self::append_native_fallbacks(&mut native_all, true);
        }
        let (sc_native, non_sc_native): (Vec<_>, Vec<_>) =
            native_all.into_iter().partition(face_supports_sc);

        let mut faces = Vec::new();
        faces.extend(sc_host);
        faces.extend(sc_bundled);
        faces.extend(static_cjk);
        faces.extend(sc_native);
        faces.extend(non_sc_host);
        faces.extend(non_sc_bundled);
        faces.extend(non_sc_native);
        Self {
            faces,
            cache: HashMap::new(),
        }
    }

    /// Explicit host fonts followed by runtime/embedded default and system CJK fonts.
    pub fn load_system() -> Self {
        let host_fonts = game_fs::host_fonts();
        let default_fonts: Vec<_> = game_fs::default_host_font().into_iter().collect();
        let static_fonts = game_fs::static_host_fonts();
        Self::load_with_sources(
            Path::new(""),
            game_fs::text_hook_font_priority(),
            &host_fonts,
            &default_fonts,
            &static_fonts,
            true,
        )
    }

    fn append_native_fallbacks(faces: &mut Vec<FontArc>, prefer_sc: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(paths) = std::env::var_os("REALLIVE_FONT") {
                for path in std::env::split_paths(&paths) {
                    if let Ok(bytes) = game_fs::read(&path) {
                        faces.extend(load_faces(bytes, prefer_sc));
                    }
                }
            }
            let max_faces = if prefer_sc { 8 } else { 4 };
            for path in CANDIDATES.iter().chain(game_fs::ANDROID_CJK_FONTS) {
                if faces.len() >= max_faces {
                    break;
                }
                if let Ok(bytes) = game_fs::read(path) {
                    faces.extend(load_faces(bytes, prefer_sc));
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (faces, prefer_sc);
    }

    pub fn is_empty(&self) -> bool {
        self.faces.is_empty()
    }

    fn face_for(&self, character: char) -> Option<&FontArc> {
        self.faces
            .iter()
            .find(|face| face.glyph_id(character).0 != 0)
            .or_else(|| self.faces.first())
    }

    /// Rasterises `character` at `pixels` (the full-width cell size).
    pub fn glyph(&mut self, character: char, pixels: u32, bold: bool) -> Option<Rc<Glyph>> {
        let key = (character, pixels, bold);
        if let Some(cached) = self.cache.get(&key) {
            return cached.clone();
        }
        let rendered = self.rasterise(character, pixels, bold).map(Rc::new);
        if self.cache.len() > 8192 {
            self.cache.clear();
        }
        self.cache.insert(key, rendered.clone());
        rendered
    }

    fn rasterise(&self, character: char, pixels: u32, bold: bool) -> Option<Glyph> {
        let face = self.face_for(character)?;
        let scale = PxScale::from(pixels.max(1) as f32);
        let scaled = face.as_scaled(scale);
        let id = face.glyph_id(character);
        let advance = scaled.h_advance(id);
        // Place the baseline so that the em box spans the cell height.
        let glyph = id.with_scale_and_position(scale, point(0.0, 0.0));
        let Some(outline) = face.outline_glyph(glyph) else {
            return Some(Glyph {
                width: 0,
                height: 0,
                left: 0,
                top: 0,
                coverage: Vec::new(),
                advance,
            });
        };
        let bounds = outline.px_bounds();
        let extra = usize::from(bold);
        let width = bounds.width().ceil().max(0.0) as usize + extra;
        let height = bounds.height().ceil().max(0.0) as usize;
        let mut coverage = vec![0u8; width * height];
        outline.draw(|x, y, value| {
            let (x, y) = (x as usize, y as usize);
            if x < width && y < height {
                coverage[y * width + x] = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        });
        if bold {
            // Synthetic emboldening: widen strokes by one pixel.
            for row in coverage.chunks_mut(width) {
                for x in (1..width).rev() {
                    row[x] = row[x].max(row[x - 1]);
                }
            }
        }
        Some(Glyph {
            width,
            height,
            left: bounds.min.x.floor() as i32,
            top: bounds.min.y.floor() as i32,
            coverage,
            advance,
        })
    }

    /// Distance from the top of a `pixels`-high cell to the baseline.
    pub fn ascent(&self, pixels: u32) -> f32 {
        match self.faces.first() {
            Some(face) => {
                let scaled = face.as_scaled(PxScale::from(pixels.max(1) as f32));
                let (ascent, descent) = (scaled.ascent(), -scaled.descent());
                // Fit ascent + descent into the cell.
                pixels as f32 * ascent / (ascent + descent).max(1.0)
            }
            None => pixels as f32 * 0.88,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_bundled_fonts_in_root_and_fonts_subdir_deterministically() {
        let dir = std::env::temp_dir().join(format!("reallive-fonts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Fonts")).unwrap();
        std::fs::write(dir.join("MSGothic_WenQuanYi_cnjp_1.ttf"), b"fake-ttf").unwrap();
        std::fs::write(dir.join("Gameexe.ini"), b"#CAPTION=\"x\"").unwrap();
        std::fs::write(dir.join("Fonts/fallback.otf"), b"fake-otf").unwrap();

        let found = discover_bundled_font_paths(&dir);
        let names: Vec<String> = found
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        assert_eq!(names, vec!["MSGothic_WenQuanYi_cnjp_1.ttf", "fallback.otf"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn build_synthetic_ttf(chars: &str, advance_width: u16) -> Vec<u8> {
        let unique: Vec<u32> = chars
            .chars()
            .map(u32::from)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();

        let mut cmap = Vec::new();
        for value in [0u16, 1, 3, 10] {
            cmap.extend_from_slice(&value.to_be_bytes());
        }
        cmap.extend_from_slice(&12u32.to_be_bytes());
        let sub_len = 16u32 + (unique.len() as u32) * 12;
        cmap.extend_from_slice(&12u16.to_be_bytes());
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&sub_len.to_be_bytes());
        cmap.extend_from_slice(&0u32.to_be_bytes());
        cmap.extend_from_slice(&(unique.len() as u32).to_be_bytes());
        for cp in unique {
            cmap.extend_from_slice(&cp.to_be_bytes());
            cmap.extend_from_slice(&cp.to_be_bytes());
            cmap.extend_from_slice(&1u32.to_be_bytes());
        }

        let mut glyf = Vec::new();
        glyf.extend_from_slice(&1i16.to_be_bytes());
        for bound in [100i16, 100, 700, 700] {
            glyf.extend_from_slice(&bound.to_be_bytes());
        }
        glyf.extend_from_slice(&3u16.to_be_bytes());
        glyf.extend_from_slice(&0u16.to_be_bytes());
        glyf.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]);
        for dx in [100i16, 600, 0, -600] {
            glyf.extend_from_slice(&dx.to_be_bytes());
        }
        for dy in [100i16, 0, 600, 0] {
            glyf.extend_from_slice(&dy.to_be_bytes());
        }

        let mut head = vec![0u8; 54];
        head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        head[36..38].copy_from_slice(&100i16.to_be_bytes());
        head[38..40].copy_from_slice(&100i16.to_be_bytes());
        head[40..42].copy_from_slice(&700i16.to_be_bytes());
        head[42..44].copy_from_slice(&700i16.to_be_bytes());

        let mut hhea = vec![0u8; 36];
        hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        hhea[4..6].copy_from_slice(&880i16.to_be_bytes());
        hhea[6..8].copy_from_slice(&(-120i16).to_be_bytes());
        hhea[10..12].copy_from_slice(&advance_width.to_be_bytes());
        hhea[34..36].copy_from_slice(&2u16.to_be_bytes());

        let mut hmtx = Vec::with_capacity(8);
        hmtx.extend_from_slice(&advance_width.to_be_bytes());
        hmtx.extend_from_slice(&0i16.to_be_bytes());
        hmtx.extend_from_slice(&advance_width.to_be_bytes());
        hmtx.extend_from_slice(&100i16.to_be_bytes());

        let mut loca = Vec::with_capacity(6);
        for offset in [0u16, 0, (glyf.len() / 2) as u16] {
            loca.extend_from_slice(&offset.to_be_bytes());
        }

        let mut maxp = vec![0u8; 32];
        maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        maxp[4..6].copy_from_slice(&2u16.to_be_bytes());
        maxp[6..8].copy_from_slice(&4u16.to_be_bytes());
        maxp[8..10].copy_from_slice(&1u16.to_be_bytes());

        let mut post = vec![0u8; 32];
        post[0..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());

        let tables: [(&[u8; 4], Vec<u8>); 8] = [
            (b"cmap", cmap),
            (b"glyf", glyf),
            (b"head", head),
            (b"hhea", hhea),
            (b"hmtx", hmtx),
            (b"loca", loca),
            (b"maxp", maxp),
            (b"post", post),
        ];
        let mut out = Vec::new();
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
        out.extend_from_slice(&128u16.to_be_bytes());
        out.extend_from_slice(&3u16.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        let mut offset = 12usize + tables.len() * 16;
        for (tag, data) in &tables {
            out.extend_from_slice(*tag);
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&(offset as u32).to_be_bytes());
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            offset += (data.len() + 3) & !3;
        }
        for (_, data) in &tables {
            out.extend_from_slice(data);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
        out
    }

    #[test]
    fn font_priority_probes_sc_coverage_and_rasterizes_anomaly_strings() {
        const ANOMALY_STRINGS: &[&str] = &[
            "鲷鱼烧",
            "邋遢",
            "「…欢迎光临星象馆」",
            "『你从以前起就有一位未婚妻。』",
            "【Retrom外置简中】",
        ];

        let assert_anomaly_rasterizes = |fonts: &mut FontSet| {
            for text in ANOMALY_STRINGS {
                for ch in text.chars() {
                    let face = fonts.face_for(ch).expect("face");
                    assert_ne!(
                        face.glyph_id(ch).0,
                        0,
                        "tofu/zero glyph for {ch:?} (U+{:04X}) in {text:?}",
                        ch as u32
                    );
                    let glyph = fonts
                        .glyph(ch, 24, false)
                        .unwrap_or_else(|| panic!("no glyph for {ch:?} in {text:?}"));
                    assert!(
                        glyph.width > 0
                            && glyph.height > 0
                            && glyph.coverage.iter().any(|&v| v > 0),
                        "empty rasterization for {ch:?} in {text:?}"
                    );
                }
            }
        };

        let probe_str: String = game_fs::SC_COVERAGE_PROBE.iter().collect();
        let all_anomaly: String = ANOMALY_STRINGS.concat();
        let host_cjk_bytes: &'static [u8] = Box::leak(
            build_synthetic_ttf(&format!("Aあ日本語{probe_str}{all_anomaly}"), 1000)
                .into_boxed_slice(),
        );
        // Full-SC game font covers all 24 probe chars + partial anomaly text;
        // missing chars (e.g. 「…欢迎光临星象馆」) must resolve via embedded CJK fallback.
        let full_sc_bytes =
            build_synthetic_ttf(&format!("A{probe_str}鱼烧『你从以前起就有一位未婚妻。』"), 920);
        // Subsetted SC font: covers common SC chars + 鱼烧, missing 鲷/邋/遢.
        let subset_str: String = game_fs::SC_COVERAGE_PROBE
            .iter()
            .copied()
            .filter(|&ch| ch != '鲷' && ch != '邋' && ch != '遢')
            .collect();
        let subset_sc_bytes = build_synthetic_ttf(&format!("Aあ{subset_str}鱼烧"), 860);
        let jp_only_bytes = build_synthetic_ttf("Aあ日本語漢字", 800);

        let primary_advance = |fonts: &FontSet, ch: char| {
            let primary = fonts.faces.first().expect("primary face");
            primary.h_advance_unscaled(primary.glyph_id(ch))
        };

        let base = std::env::temp_dir().join(format!("reallive-sc-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        // (a) Full-SC bundled game font preserved as primary under font_priority=true,
        // with embedded/host CJK kept as fallback.
        let dir_full = base.join("full");
        std::fs::create_dir_all(&dir_full).unwrap();
        std::fs::write(dir_full.join("full_sc.ttf"), &full_sc_bytes).unwrap();
        let mut fonts_full =
            FontSet::load_with_sources(&dir_full, true, &[], &[], &[host_cjk_bytes], false);
        assert_eq!(primary_advance(&fonts_full, '鲷'), 920.0);
        assert_eq!(fonts_full.faces.len(), 2);
        assert_anomaly_rasterizes(&mut fonts_full);

        // (b) Subsetted SC game font (missing 鲷/邋/遢) rejected -> switches to host CJK fallback.
        let dir_subset = base.join("subset");
        std::fs::create_dir_all(&dir_subset).unwrap();
        std::fs::write(dir_subset.join("subset_sc.ttf"), &subset_sc_bytes).unwrap();
        let mut fonts_subset =
            FontSet::load_with_sources(&dir_subset, true, &[], &[], &[host_cjk_bytes], false);
        assert_eq!(primary_advance(&fonts_subset, '鲷'), 1000.0);
        assert_anomaly_rasterizes(&mut fonts_subset);

        // (c) Non-SC (JP-only) game font rejected -> switches to host CJK fallback.
        let dir_jp = base.join("jp");
        std::fs::create_dir_all(&dir_jp).unwrap();
        std::fs::write(dir_jp.join("jp_only.ttf"), &jp_only_bytes).unwrap();
        let mut fonts_jp =
            FontSet::load_with_sources(&dir_jp, true, &[], &[], &[host_cjk_bytes], false);
        assert_eq!(primary_advance(&fonts_jp, '鲷'), 1000.0);
        assert_anomaly_rasterizes(&mut fonts_jp);

        // (d) Overlay font in host_fonts(): full-SC overlay preserved; subsetted overlay demoted.
        let mut fonts_overlay_full = FontSet::load_with_sources(
            Path::new(""),
            true,
            &[Arc::new(full_sc_bytes.clone())],
            &[],
            &[host_cjk_bytes],
            false,
        );
        assert_eq!(primary_advance(&fonts_overlay_full, '鲷'), 920.0);
        assert_anomaly_rasterizes(&mut fonts_overlay_full);

        let mut fonts_overlay_subset = FontSet::load_with_sources(
            Path::new(""),
            true,
            &[Arc::new(subset_sc_bytes.clone())],
            &[],
            &[host_cjk_bytes],
            false,
        );
        assert_eq!(primary_advance(&fonts_overlay_subset, '鲷'), 1000.0);
        assert_anomaly_rasterizes(&mut fonts_overlay_subset);

        // (e) Runtime host default font (wasm32 path with no embedded static_fonts):
        // under font_priority=false, bundled game font stays primary while host default
        // provides fallback; under font_priority=true, subsetted/JP game fonts yield to
        // host default while full-SC bundled fonts stay primary.
        let runtime_default = vec![Arc::new(host_cjk_bytes.to_vec())];
        let mut fonts_wasm_default_only =
            FontSet::load_with_sources(Path::new(""), false, &[], &runtime_default, &[], false);
        assert_eq!(primary_advance(&fonts_wasm_default_only, '鲷'), 1000.0);
        assert_anomaly_rasterizes(&mut fonts_wasm_default_only);

        let fonts_wasm_bundled_normal =
            FontSet::load_with_sources(&dir_jp, false, &[], &runtime_default, &[], false);
        assert_eq!(primary_advance(&fonts_wasm_bundled_normal, 'あ'), 800.0);
        assert_eq!(fonts_wasm_bundled_normal.faces.len(), 2);

        let mut fonts_wasm_subset_priority =
            FontSet::load_with_sources(&dir_subset, true, &[], &runtime_default, &[], false);
        assert_eq!(primary_advance(&fonts_wasm_subset_priority, '鲷'), 1000.0);
        assert_anomaly_rasterizes(&mut fonts_wasm_subset_priority);

        let mut fonts_wasm_full_priority =
            FontSet::load_with_sources(&dir_full, true, &[], &runtime_default, &[], false);
        assert_eq!(primary_advance(&fonts_wasm_full_priority, '鲷'), 920.0);
        assert_anomaly_rasterizes(&mut fonts_wasm_full_priority);

        let _ = std::fs::remove_dir_all(&base);
    }
}
