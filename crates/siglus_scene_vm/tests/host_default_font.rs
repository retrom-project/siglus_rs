use std::path::{Path, PathBuf};

use siglus_scene_vm::text_render::{
    FontCache, clear_host_default_font, embedded_default_font_available,
    embedded_default_font_names, font_name_matches_embedded_default, set_host_default_font,
    validate_default_font_bytes,
};

fn build_synthetic_cff_otf(chars: &str, advance_width: u16) -> Vec<u8> {
    let unique: Vec<u32> = chars
        .chars()
        .map(u32::from)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();

    let encode_index = |items: &[Vec<u8>]| -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(items.len() as u16).to_be_bytes());
        if items.is_empty() {
            return out;
        }
        out.push(1);
        let mut off = 1u8;
        out.push(off);
        for item in items {
            off = off.checked_add(item.len() as u8).expect("small CFF index");
            out.push(off);
        }
        for item in items {
            out.extend_from_slice(item);
        }
        out
    };
    let encode_cff_int = |val: i32| -> Vec<u8> {
        if (-107..=107).contains(&val) {
            vec![(val + 139) as u8]
        } else if (108..=1131).contains(&val) {
            let v = val - 108;
            vec![((v >> 8) + 247) as u8, (v & 0xff) as u8]
        } else if (-1131..=-108).contains(&val) {
            let v = -val - 108;
            vec![((v >> 8) + 251) as u8, (v & 0xff) as u8]
        } else {
            let mut v = vec![29u8];
            v.extend_from_slice(&val.to_be_bytes());
            v
        }
    };

    let name_index = encode_index(&[b"HostOTF".to_vec()]);
    let string_index = encode_index(&[]);
    let global_subr_index = encode_index(&[]);
    let notdef_cs = vec![14u8];
    let mut box_cs = Vec::new();
    box_cs.extend(encode_cff_int(100));
    box_cs.extend(encode_cff_int(100));
    box_cs.push(21);
    box_cs.extend(encode_cff_int(600));
    box_cs.push(6);
    box_cs.extend(encode_cff_int(600));
    box_cs.push(7);
    box_cs.extend(encode_cff_int(-600));
    box_cs.push(6);
    box_cs.push(14);
    let charstrings_index = encode_index(&[notdef_cs, box_cs]);
    let charset = vec![0u8, 0, 1];
    let private_dict = vec![139u8, 20];

    let encode_top_dict = |charset_off: i32, charstrings_off: i32, priv_off: i32| -> Vec<u8> {
        let mut d = Vec::new();
        d.push(29);
        d.extend_from_slice(&charset_off.to_be_bytes());
        d.push(15);
        d.push(29);
        d.extend_from_slice(&charstrings_off.to_be_bytes());
        d.push(17);
        d.push(29);
        d.extend_from_slice(&(private_dict.len() as i32).to_be_bytes());
        d.push(29);
        d.extend_from_slice(&priv_off.to_be_bytes());
        d.push(18);
        d
    };
    let dummy_top_index = encode_index(&[encode_top_dict(0, 0, 0)]);
    let base_off =
        4 + name_index.len() + dummy_top_index.len() + string_index.len() + global_subr_index.len();
    let charset_off = base_off as i32;
    let charstrings_off = (base_off + charset.len()) as i32;
    let priv_off = (base_off + charset.len() + charstrings_index.len()) as i32;
    let top_index = encode_index(&[encode_top_dict(charset_off, charstrings_off, priv_off)]);

    let mut cff = vec![1u8, 0, 4, 1];
    cff.extend_from_slice(&name_index);
    cff.extend_from_slice(&top_index);
    cff.extend_from_slice(&string_index);
    cff.extend_from_slice(&global_subr_index);
    cff.extend_from_slice(&charset);
    cff.extend_from_slice(&charstrings_index);
    cff.extend_from_slice(&private_dict);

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

    let mut maxp = Vec::with_capacity(6);
    maxp.extend_from_slice(&0x0000_5000u32.to_be_bytes());
    maxp.extend_from_slice(&2u16.to_be_bytes());

    let mut post = vec![0u8; 32];
    post[0..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());

    let tables: [(&[u8; 4], Vec<u8>); 7] = [
        (b"CFF ", cff),
        (b"cmap", cmap),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
        (b"maxp", maxp),
        (b"post", post),
    ];
    let mut out = Vec::new();
    out.extend_from_slice(b"OTTO");
    out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
    out.extend_from_slice(&64u16.to_be_bytes());
    out.extend_from_slice(&2u16.to_be_bytes());
    out.extend_from_slice(&48u16.to_be_bytes());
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

fn empty_project_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("siglus-host-font-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn host_default_font_integrates_through_game_fs_and_siglus_font_cache() {
    clear_host_default_font();
    game_fs::clear_default_host_font();

    let probe_str: String = game_fs::SC_COVERAGE_PROBE.iter().collect();
    let otf_bytes = build_synthetic_cff_otf(&format!("Aあ中{probe_str}鱼烧𠀋"), 900);
    assert!(validate_default_font_bytes(&otf_bytes).is_ok());

    // Simulate the exact retrom_set_default_font() path (stored in game_fs).
    game_fs::set_default_host_font(otf_bytes.clone());
    assert!(embedded_default_font_available());
    assert!(!embedded_default_font_names().is_empty());
    assert!(font_name_matches_embedded_default("ＭＳ Ｐゴシック"));

    let dir = empty_project_dir("game-fs");
    let mut cache = FontCache::new();
    assert!(cache.load_for_project_named(&dir, "ＭＳ Ｐゴシック"));
    assert_eq!(cache.loaded_from(), Some(Path::new("host:default-font")));
    let img = cache
        .render_mwnd_text_rgba("Aあ中鲷𠀋", 24.0, 320, 48, Some((0, 6)))
        .expect("render with host OTF default font");
    assert!(img.rgba.chunks_exact(4).any(|px| px[3] > 0));

    // Also verify explicit set_host_default_font() and clean reset.
    let otf_bytes_2 = build_synthetic_cff_otf(&format!("Bい漢{probe_str}"), 950);
    set_host_default_font(otf_bytes_2).expect("set explicit host default font");
    let mut cache2 = FontCache::new();
    cache2.set_font_priority(true);
    assert!(cache2.load_for_project_named(&dir, ""));
    assert_eq!(cache2.loaded_from(), Some(Path::new("host:default-font")));
    let img2 = cache2
        .render_mwnd_text_rgba("Bい漢鲷", 24.0, 320, 48, Some((0, 6)))
        .expect("render with explicit host OTF default font");
    assert!(img2.rgba.chunks_exact(4).any(|px| px[3] > 0));

    clear_host_default_font();
    game_fs::clear_default_host_font();
    let _ = std::fs::remove_dir_all(&dir);

    // Optional real-artifact verification (when real OTF/Pan-CJK font paths are supplied).
    const ANOMALY_STRINGS: &[&str] = &[
        "鲷鱼烧",
        "邋遢",
        "「…欢迎光临星象馆」",
        "『你从以前起就有一位未婚妻。』",
        "【Retrom外置简中】",
    ];
    for (env_var, require_ext_cjk) in [
        ("SIGLUS_TEST_CJK_OTF_PATH", false),
        ("SIGLUS_TEST_PAN_CJK_FONT_PATH", true),
    ] {
        let Ok(path) = std::env::var(env_var) else {
            continue;
        };
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {env_var}={path}: {e}"));
        validate_default_font_bytes(&bytes)
            .unwrap_or_else(|e| panic!("validate {env_var}={path}: {e}"));
        clear_host_default_font();
        game_fs::set_default_host_font(bytes);

        let dir_real = empty_project_dir(env_var);
        let mut cache = FontCache::new();
        cache.set_font_priority(true);
        assert!(cache.load_for_project_named(&dir_real, "ＭＳ Ｐゴシック"));
        assert_eq!(cache.loaded_from(), Some(Path::new("host:default-font")));
        for text in ANOMALY_STRINGS {
            let img = cache
                .render_mwnd_text_rgba(text, 24.0, 640, 64, Some((0, 6)))
                .unwrap_or_else(|| panic!("{env_var}: failed rendering {text:?}"));
            assert!(
                img.rgba.chunks_exact(4).any(|px| px[3] > 0),
                "{env_var}: no inked pixels for {text:?}"
            );
        }
        if require_ext_cjk {
            let img = cache
                .render_mwnd_text_rgba("𠀋𠮷𠮟𪚲", 24.0, 320, 64, Some((0, 6)))
                .unwrap_or_else(|| panic!("{env_var}: failed rendering Ext-CJK SMP"));
            assert!(img.rgba.chunks_exact(4).any(|px| px[3] > 0));
        }
        clear_host_default_font();
        game_fs::clear_default_host_font();
        let _ = std::fs::remove_dir_all(&dir_real);
    }
}
