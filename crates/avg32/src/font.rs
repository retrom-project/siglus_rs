//! Text rasterisation for AVG32 message windows, choices and buffer text.
//!
//! The original engine asked the OS to draw Shift-JIS text in the configured
//! system font.  Here a TrueType/OpenType face is rasterised with
//! `ab_glyph`; `NVL_SYSTEM` titles instead use the bitmap font shipped as
//! `FN.DAT` (24x24, 4 bits per pixel, JIS-indexed).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use ab_glyph::{Font, FontArc, FontRef, FontVec, PxScale, VariableFont, point};
use encoding_rs::SHIFT_JIS;

const MAX_BUNDLED_FONT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_BUNDLED_FONTS: usize = 4;

fn face_supports_sc(font: &impl Font) -> bool {
    game_fs::font_supports_sc(|ch| font.glyph_id(ch).0 != 0)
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

fn load_face_static(bytes: &'static [u8], prefer_sc: bool) -> Option<FontArc> {
    let count = if bytes.starts_with(b"ttcf") { 16 } else { 1 };
    let faces: Vec<FontRef<'static>> = (0..count)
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
            .position(|face| face.glyph_id('あ').0 != 0 || face_supports_sc(face))
            .unwrap_or(0)
    };
    faces.into_iter().nth(preferred).map(|mut face| {
        let _ = face.set_variation(b"wght", 400.0);
        FontArc::from(face)
    })
}

fn load_default_face_bytes(bytes: &[u8], prefer_sc: bool) -> Option<FontArc> {
    if !bytes.starts_with(b"ttcf") {
        let mut face = FontVec::try_from_vec(bytes.to_vec()).ok()?;
        let _ = face.set_variation(b"wght", 400.0);
        return Some(FontArc::from(face));
    }
    let faces: Vec<FontVec> = (0..16)
        .filter_map(|index| FontVec::try_from_vec_and_index(bytes.to_vec(), index).ok())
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
            .position(|face| face.glyph_id('あ').0 != 0 || face_supports_sc(face))
            .unwrap_or(0)
    };
    faces.into_iter().nth(preferred).map(|mut face| {
        let _ = face.set_variation(b"wght", 400.0);
        FontArc::from(face)
    })
}

fn load_face_bytes(bytes: Vec<u8>, prefer_sc: bool, require_cjk_or_kana: bool) -> Option<FontArc> {
    let matches = |face: &FontVec| {
        !require_cjk_or_kana || face.glyph_id('あ').0 != 0 || face_supports_sc(face)
    };
    if !bytes.starts_with(b"ttcf") {
        let mut face = FontVec::try_from_vec(bytes).ok()?;
        if !matches(&face) {
            return None;
        }
        let _ = face.set_variation(b"wght", 400.0);
        return Some(FontArc::from(face));
    }
    let faces: Vec<FontVec> = (0..16)
        .filter_map(|index| FontVec::try_from_vec_and_index(bytes.clone(), index).ok())
        .collect();
    let preferred = if prefer_sc {
        faces
            .iter()
            .position(face_supports_sc)
            .or_else(|| faces.iter().position(matches))
    } else {
        faces.iter().position(matches)
    }?;
    faces.into_iter().nth(preferred).map(|mut face| {
        let _ = face.set_variation(b"wght", 400.0);
        FontArc::from(face)
    })
}

/// One rasterised glyph: an 8-bit coverage map positioned relative to the
/// pen position on the baseline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlyphBitmap {
    pub width: usize,
    pub height: usize,
    pub left: i32,
    pub top: i32,
    pub coverage: Vec<u8>,
}

/// Anything that can rasterise characters at a pixel size.
pub trait GlyphSource {
    fn glyph(&mut self, character: char, pixels: u32) -> Option<Rc<GlyphBitmap>>;
}

pub struct TrueTypeFont {
    faces: Vec<FontArc>,
    cache: HashMap<(char, u32), Option<Rc<GlyphBitmap>>>,
}

impl std::fmt::Debug for TrueTypeFont {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TrueTypeFont")
            .field("faces", &self.faces.len())
            .finish_non_exhaustive()
    }
}

impl TrueTypeFont {
    /// Loads a zero-copy face from a static slice (or collection).
    pub fn from_static_slice(bytes: &'static [u8]) -> Option<Self> {
        load_face_static(bytes, false).map(|font| Self {
            faces: vec![font],
            cache: HashMap::new(),
        })
    }

    /// Loads the first face of a font file or collection that contains
    /// Japanese kana or covers Simplified Chinese.
    pub fn from_bytes(bytes: Vec<u8>) -> Option<Self> {
        load_face_bytes(bytes, false, true).map(|font| Self {
            faces: vec![font],
            cache: HashMap::new(),
        })
    }

    /// Loads host/overlay fonts, game-bundled fonts in `root` (and `font/`/`fonts/`),
    /// embedded static CJK fonts, and system fallbacks. When `font_priority` is
    /// enabled (via `RTXTTHK1`), game-bundled/overlay fonts covering all 24
    /// canonical SC probe characters are preserved as primary (with embedded/host
    /// CJK kept as fallback), while non-SC or subsetted fonts are demoted behind
    /// the CJK fallback font.
    pub fn load_for_game(root: &Path) -> Option<Self> {
        Self::load_for_game_with_priority(root, game_fs::text_hook_font_priority())
    }

    pub fn load_for_game_with_priority(root: &Path, font_priority: bool) -> Option<Self> {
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

    /// A Japanese/CJK system font, preferring host-supplied fonts and `AVG32_FONT`.
    pub fn load_system() -> Option<Self> {
        Self::load_for_game_with_priority(Path::new(""), game_fs::text_hook_font_priority())
    }

    fn load_with_sources(
        root: &Path,
        font_priority: bool,
        host_fonts: &[Arc<Vec<u8>>],
        default_fonts: &[Arc<Vec<u8>>],
        static_fonts: &[&'static [u8]],
        include_native_fallbacks: bool,
    ) -> Option<Self> {
        let mut faces = Vec::new();
        if !font_priority {
            for bytes in host_fonts {
                if let Some(face) = load_face_bytes(bytes.as_ref().clone(), false, true) {
                    faces.push(face);
                }
            }
            if !root.as_os_str().is_empty() {
                for path in discover_bundled_font_paths(root) {
                    let Ok(len) = game_fs::file_len(&path) else {
                        continue;
                    };
                    if len == 0 || len > MAX_BUNDLED_FONT_BYTES {
                        continue;
                    }
                    if let Ok(bytes) = game_fs::read(&path)
                        && let Some(face) = load_face_bytes(bytes, false, true)
                    {
                        faces.push(face);
                    }
                }
            }
            for bytes in default_fonts {
                if let Some(face) = load_default_face_bytes(bytes.as_slice(), false) {
                    faces.push(face);
                }
            }
            for &bytes in static_fonts {
                if let Some(face) = load_face_static(bytes, false) {
                    faces.push(face);
                }
            }
            if include_native_fallbacks {
                Self::append_native_fallbacks(&mut faces, false);
            }
        } else {
            let mut sc_host = Vec::new();
            let mut non_sc_host = Vec::new();
            for bytes in host_fonts {
                if let Some(face) = load_face_bytes(bytes.as_ref().clone(), true, false) {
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
                    if let Ok(bytes) = game_fs::read(&path)
                        && let Some(face) = load_face_bytes(bytes, true, false)
                    {
                        if face_supports_sc(&face) {
                            sc_bundled.push(face);
                        } else {
                            non_sc_bundled.push(face);
                        }
                    }
                }
            }

            let mut static_cjk = Vec::new();
            for bytes in default_fonts {
                if let Some(face) = load_default_face_bytes(bytes.as_slice(), true) {
                    static_cjk.push(face);
                }
            }
            for &bytes in static_fonts {
                if let Some(face) = load_face_static(bytes, true) {
                    static_cjk.push(face);
                }
            }

            let mut native_all = Vec::new();
            if include_native_fallbacks {
                Self::append_native_fallbacks(&mut native_all, true);
            }
            let (sc_native, non_sc_native): (Vec<_>, Vec<_>) =
                native_all.into_iter().partition(face_supports_sc);

            faces.extend(sc_host);
            faces.extend(sc_bundled);
            faces.extend(static_cjk);
            faces.extend(sc_native);
            faces.extend(non_sc_host);
            faces.extend(non_sc_bundled);
            faces.extend(non_sc_native);
        }

        (!faces.is_empty()).then(|| Self {
            faces,
            cache: HashMap::new(),
        })
    }

    fn append_native_fallbacks(faces: &mut Vec<FontArc>, prefer_sc: bool) {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            if let Some(path) = std::env::var_os("AVG32_FONT")
                && let Some(face) = game_fs::read(path)
                    .ok()
                    .and_then(|bytes| load_face_bytes(bytes, prefer_sc, true))
            {
                faces.push(face);
            }
            const CANDIDATES: &[&str] = &[
                // macOS
                "/System/Library/Fonts/ヒラギノ角ゴシック W4.ttc",
                "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
                "/System/Library/Fonts/Supplemental/Osaka.ttf",
                "/Library/Fonts/Osaka.ttf",
                "/System/Library/Fonts/Hiragino Sans GB.ttc",
                "/Library/Fonts/Arial Unicode.ttf",
                // Windows
                r"C:\Windows\Fonts\msgothic.ttc",
                r"C:\Windows\Fonts\YuGothM.ttc",
                r"C:\Windows\Fonts\meiryo.ttc",
                r"C:\Windows\Fonts\msyh.ttc",
                // Linux / BSD
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/OTF/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/truetype/fonts-japanese-gothic.ttf",
                "/usr/share/fonts/truetype/takao-gothic/TakaoGothic.ttf",
                "/usr/share/fonts/ipa-gothic/ipag.ttf",
                "/usr/share/fonts/wenquanyi/wqy-microhei/wqy-microhei.ttc",
                // Nintendo Switch romfs
                "romfs:/font.ttf",
            ];
            let max_faces = if prefer_sc { 8 } else { 4 };
            for path in CANDIDATES.iter().chain(game_fs::ANDROID_CJK_FONTS) {
                if faces.len() >= max_faces {
                    break;
                }
                if let Some(face) = game_fs::read(path)
                    .ok()
                    .and_then(|bytes| load_face_bytes(bytes, prefer_sc, true))
                {
                    faces.push(face);
                }
            }
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let _ = (faces, prefer_sc);
    }

    fn face_for(&self, character: char) -> Option<&FontArc> {
        self.faces
            .iter()
            .find(|face| face.glyph_id(character).0 != 0)
            .or_else(|| self.faces.first())
    }
}

impl GlyphSource for TrueTypeFont {
    fn glyph(&mut self, character: char, pixels: u32) -> Option<Rc<GlyphBitmap>> {
        if let Some(cached) = self.cache.get(&(character, pixels)) {
            return cached.clone();
        }
        let face = self.face_for(character)?;
        let scale = PxScale::from(pixels.max(1) as f32);
        let glyph = face
            .glyph_id(character)
            .with_scale_and_position(scale, point(0.0, 0.0));
        let rendered = face.outline_glyph(glyph).map(|outline| {
            let bounds = outline.px_bounds();
            let width = bounds.width().ceil().max(0.0) as usize;
            let height = bounds.height().ceil().max(0.0) as usize;
            let mut coverage = vec![0u8; width * height];
            outline.draw(|x, y, value| {
                let (x, y) = (x as usize, y as usize);
                if x < width && y < height {
                    coverage[y * width + x] = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            });
            Rc::new(GlyphBitmap {
                width,
                height,
                left: bounds.min.x.floor() as i32,
                top: bounds.min.y.floor() as i32,
                coverage,
            })
        });
        self.cache.insert((character, pixels), rendered.clone());
        rendered
    }
}

/// `FN.DAT`: the `NVL_SYSTEM` bitmap font.
#[derive(Debug, Clone)]
pub struct NovelFont {
    data: Vec<u8>,
}

const NOVEL_FONT_BYTES: usize = 12 * 24;
const NOVEL_FONT_SIZE: usize = 2_544_768;

impl NovelFont {
    pub fn new(data: Vec<u8>) -> Self {
        Self { data }
    }

    /// Shift-JIS to JIS X 0208 row/cell code.
    fn sjis_to_jis(sjis: u16) -> Option<u16> {
        let mut low = i32::from(sjis & 0xff);
        let mut high = (i32::from(sjis) - 0x8100) & 0xff00;
        let mut base = 0x2100;
        if low > 0x7f {
            if low >= 0x9f {
                if low > 0xfc {
                    return None;
                }
                base += 0x100;
                low -= 0x5f;
            } else {
                low -= 1;
            }
        } else if low == 0x7f || low < 0x40 {
            return None;
        }
        low -= 0x1f;
        if high >= 0x1f00 {
            if !(0x5f00..=0x6e00).contains(&high) {
                return None;
            }
            high -= 0x5f00;
            base += 0x5f00 - 0x2100;
        }
        Some(((high << 1) + base + low) as u16)
    }

    /// The 12x24-byte (24x24 nibble) glyph for a Shift-JIS code.
    pub fn glyph(&self, sjis: u16) -> Option<&[u8]> {
        let jis = i32::from(Self::sjis_to_jis(sjis)?) - 0x2121;
        let (high, low) = (jis >> 8, jis & 0xff);
        let mut position = ((high * 0x5e + low) * NOVEL_FONT_BYTES as i32).max(0) as usize;
        if position > NOVEL_FONT_SIZE - NOVEL_FONT_BYTES
            || position + NOVEL_FONT_BYTES > self.data.len()
        {
            position = 0;
        }
        self.data.get(position..position + NOVEL_FONT_BYTES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_sjis_to_jis_like_the_reference() {
        // "あ" is SJIS 0x82A0, JIS 0x2422.
        assert_eq!(NovelFont::sjis_to_jis(0x82a0), Some(0x2422));
        // "亜" is SJIS 0x889F, JIS 0x3021.
        assert_eq!(NovelFont::sjis_to_jis(0x889f), Some(0x3021));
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

        let assert_anomaly_rasterizes = |font: &mut TrueTypeFont| {
            for text in ANOMALY_STRINGS {
                for ch in text.chars() {
                    let face = font.face_for(ch).expect("face");
                    assert_ne!(
                        face.glyph_id(ch).0,
                        0,
                        "tofu/zero glyph for {ch:?} (U+{:04X}) in {text:?}",
                        ch as u32
                    );
                    let bitmap = font
                        .glyph(ch, 24)
                        .unwrap_or_else(|| panic!("no bitmap for {ch:?} in {text:?}"));
                    assert!(
                        bitmap.width > 0
                            && bitmap.height > 0
                            && bitmap.coverage.iter().any(|&v| v > 0),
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
        let full_sc_bytes =
            build_synthetic_ttf(&format!("A{probe_str}鱼烧『你从以前起就有一位未婚妻。』"), 920);
        let subset_str: String = game_fs::SC_COVERAGE_PROBE
            .iter()
            .copied()
            .filter(|&ch| ch != '鲷' && ch != '邋' && ch != '遢')
            .collect();
        let subset_sc_bytes = build_synthetic_ttf(&format!("Aあ{subset_str}鱼烧"), 860);
        let jp_only_bytes = build_synthetic_ttf("Aあ日本語漢字", 800);

        let primary_advance = |font: &TrueTypeFont, ch: char| {
            let primary = font.faces.first().expect("primary face");
            primary.h_advance_unscaled(primary.glyph_id(ch))
        };

        let base = std::env::temp_dir().join(format!("avg32-sc-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        // (a) Full-SC game font preserved as primary under font_priority=true,
        // with embedded/host CJK kept as fallback.
        let dir_full = base.join("full");
        std::fs::create_dir_all(&dir_full).unwrap();
        std::fs::write(dir_full.join("full_sc.ttf"), &full_sc_bytes).unwrap();
        let mut font_full =
            TrueTypeFont::load_with_sources(&dir_full, true, &[], &[], &[host_cjk_bytes], false)
                .expect("full SC font");
        assert_eq!(primary_advance(&font_full, '鲷'), 920.0);
        assert_eq!(font_full.faces.len(), 2);
        assert_anomaly_rasterizes(&mut font_full);

        // (b) Subsetted SC game font (missing 鲷/邋/遢) rejected -> switches to host CJK fallback.
        let dir_subset = base.join("subset");
        std::fs::create_dir_all(&dir_subset).unwrap();
        std::fs::write(dir_subset.join("subset_sc.ttf"), &subset_sc_bytes).unwrap();
        let mut font_subset =
            TrueTypeFont::load_with_sources(&dir_subset, true, &[], &[], &[host_cjk_bytes], false)
                .expect("fallback CJK font");
        assert_eq!(primary_advance(&font_subset, '鲷'), 1000.0);
        assert_anomaly_rasterizes(&mut font_subset);

        // (c) Non-SC (JP-only) game font rejected -> switches to host CJK fallback.
        let dir_jp = base.join("jp");
        std::fs::create_dir_all(&dir_jp).unwrap();
        std::fs::write(dir_jp.join("jp_only.ttf"), &jp_only_bytes).unwrap();
        let mut font_jp =
            TrueTypeFont::load_with_sources(&dir_jp, true, &[], &[], &[host_cjk_bytes], false)
                .expect("fallback CJK font");
        assert_eq!(primary_advance(&font_jp, '鲷'), 1000.0);
        assert_anomaly_rasterizes(&mut font_jp);

        // (d) Overlay font in host_fonts(): full-SC overlay preserved; subsetted overlay demoted.
        let mut font_overlay_full = TrueTypeFont::load_with_sources(
            Path::new(""),
            true,
            &[Arc::new(full_sc_bytes.clone())],
            &[],
            &[host_cjk_bytes],
            false,
        )
        .expect("full SC overlay");
        assert_eq!(primary_advance(&font_overlay_full, '鲷'), 920.0);
        assert_anomaly_rasterizes(&mut font_overlay_full);

        let mut font_overlay_subset = TrueTypeFont::load_with_sources(
            Path::new(""),
            true,
            &[Arc::new(subset_sc_bytes.clone())],
            &[],
            &[host_cjk_bytes],
            false,
        )
        .expect("host CJK fallback");
        assert_eq!(primary_advance(&font_overlay_subset, '鲷'), 1000.0);
        assert_anomaly_rasterizes(&mut font_overlay_subset);

        // (e) Runtime host default font (wasm32 path with no embedded static_fonts):
        // under font_priority=false, bundled game font stays primary while host default
        // provides fallback; under font_priority=true, subsetted/JP game fonts yield to
        // host default while full-SC bundled fonts stay primary.
        let runtime_default = vec![Arc::new(host_cjk_bytes.to_vec())];
        let mut font_wasm_default_only =
            TrueTypeFont::load_with_sources(Path::new(""), false, &[], &runtime_default, &[], false)
                .expect("runtime default font without static embedded font");
        assert_eq!(primary_advance(&font_wasm_default_only, '鲷'), 1000.0);
        assert_anomaly_rasterizes(&mut font_wasm_default_only);

        let font_wasm_bundled_normal =
            TrueTypeFont::load_with_sources(&dir_jp, false, &[], &runtime_default, &[], false)
                .expect("bundled JP font with runtime default fallback");
        assert_eq!(primary_advance(&font_wasm_bundled_normal, 'あ'), 800.0);
        assert_eq!(font_wasm_bundled_normal.faces.len(), 2);

        let mut font_wasm_subset_priority =
            TrueTypeFont::load_with_sources(&dir_subset, true, &[], &runtime_default, &[], false)
                .expect("runtime default font overrides subsetted bundled font");
        assert_eq!(primary_advance(&font_wasm_subset_priority, '鲷'), 1000.0);
        assert_anomaly_rasterizes(&mut font_wasm_subset_priority);

        let mut font_wasm_full_priority =
            TrueTypeFont::load_with_sources(&dir_full, true, &[], &runtime_default, &[], false)
                .expect("full SC bundled preserved ahead of runtime default");
        assert_eq!(primary_advance(&font_wasm_full_priority, '鲷'), 920.0);
        assert_anomaly_rasterizes(&mut font_wasm_full_priority);

        let _ = std::fs::remove_dir_all(&base);
    }
}
