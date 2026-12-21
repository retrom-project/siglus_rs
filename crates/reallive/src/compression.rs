//! Scenario compression: an LZ77 variant whose stream is XORed with a fixed
//! 256-byte mask, plus the "second-level" XOR that newer compilers
//! (versions 110002 and 1110002) apply to a region of the decompressed
//! bytecode with a per-title 16-byte key.
//!
//! Known keys are listed by `#REGNAME`. For titles that are not in the
//! list, [`derive_xor2_key`] recovers the key statistically from the
//! scenarios themselves.

use anyhow::{Result, bail};

const XOR_MASK: [u8; 256] = [
    0x8b, 0xe5, 0x5d, 0xc3, 0xa1, 0xe0, 0x30, 0x44, 0x00, 0x85, 0xc0, 0x74, 0x09, 0x5f, 0x5e, 0x33,
    0xc0, 0x5b, 0x8b, 0xe5, 0x5d, 0xc3, 0x8b, 0x45, 0x0c, 0x85, 0xc0, 0x75, 0x14, 0x8b, 0x55, 0xec,
    0x83, 0xc2, 0x20, 0x52, 0x6a, 0x00, 0xe8, 0xf5, 0x28, 0x01, 0x00, 0x83, 0xc4, 0x08, 0x89, 0x45,
    0x0c, 0x8b, 0x45, 0xe4, 0x6a, 0x00, 0x6a, 0x00, 0x50, 0x53, 0xff, 0x15, 0x34, 0xb1, 0x43, 0x00,
    0x8b, 0x45, 0x10, 0x85, 0xc0, 0x74, 0x05, 0x8b, 0x4d, 0xec, 0x89, 0x08, 0x8a, 0x45, 0xf0, 0x84,
    0xc0, 0x75, 0x78, 0xa1, 0xe0, 0x30, 0x44, 0x00, 0x8b, 0x7d, 0xe8, 0x8b, 0x75, 0x0c, 0x85, 0xc0,
    0x75, 0x44, 0x8b, 0x1d, 0xd0, 0xb0, 0x43, 0x00, 0x85, 0xff, 0x76, 0x37, 0x81, 0xff, 0x00, 0x00,
    0x04, 0x00, 0x6a, 0x00, 0x76, 0x43, 0x8b, 0x45, 0xf8, 0x8d, 0x55, 0xfc, 0x52, 0x68, 0x00, 0x00,
    0x04, 0x00, 0x56, 0x50, 0xff, 0x15, 0x2c, 0xb1, 0x43, 0x00, 0x6a, 0x05, 0xff, 0xd3, 0xa1, 0xe0,
    0x30, 0x44, 0x00, 0x81, 0xef, 0x00, 0x00, 0x04, 0x00, 0x81, 0xc6, 0x00, 0x00, 0x04, 0x00, 0x85,
    0xc0, 0x74, 0xc5, 0x8b, 0x5d, 0xf8, 0x53, 0xe8, 0xf4, 0xfb, 0xff, 0xff, 0x8b, 0x45, 0x0c, 0x83,
    0xc4, 0x04, 0x5f, 0x5e, 0x5b, 0x8b, 0xe5, 0x5d, 0xc3, 0x8b, 0x55, 0xf8, 0x8d, 0x4d, 0xfc, 0x51,
    0x57, 0x56, 0x52, 0xff, 0x15, 0x2c, 0xb1, 0x43, 0x00, 0xeb, 0xd8, 0x8b, 0x45, 0xe8, 0x83, 0xc0,
    0x20, 0x50, 0x6a, 0x00, 0xe8, 0x47, 0x28, 0x01, 0x00, 0x8b, 0x7d, 0xe8, 0x89, 0x45, 0xf4, 0x8b,
    0xf0, 0xa1, 0xe0, 0x30, 0x44, 0x00, 0x83, 0xc4, 0x08, 0x85, 0xc0, 0x75, 0x56, 0x8b, 0x1d, 0xd0,
    0xb0, 0x43, 0x00, 0x85, 0xff, 0x76, 0x49, 0x81, 0xff, 0x00, 0x00, 0x04, 0x00, 0x6a, 0x00, 0x76,
];

/// One XOR key segment: `length` bytes from `offset` of the decompressed
/// bytecode are XORed with `key` repeated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XorSegment {
    pub key: [u8; 16],
    pub offset: usize,
    pub length: usize,
}

/// A title's complete second-level key (one or more segments).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Xor2Key {
    pub segments: Vec<XorSegment>,
}

impl Xor2Key {
    pub fn single(key: [u8; 16]) -> Self {
        Self {
            segments: vec![XorSegment {
                key,
                offset: 256,
                length: 257,
            }],
        }
    }

    pub fn apply(&self, data: &mut [u8]) {
        for segment in &self.segments {
            for i in 0..segment.length {
                if let Some(byte) = data.get_mut(segment.offset + i) {
                    *byte ^= segment.key[i % 16];
                }
            }
        }
    }
}

/// Second-level keys of the titles known to use them, by `#REGNAME`
/// (decoded as Shift-JIS).
pub fn known_xor2_key(regname: &str) -> Option<Xor2Key> {
    let key = match regname {
        "KEY\\CLANNAD_FV" => Xor2Key::single([
            0xaf, 0x2f, 0xfb, 0x6b, 0xaf, 0x30, 0x77, 0x17, 0x87, 0x48, 0xfe, 0x2c, 0x68, 0x1a,
            0xb9, 0xf0,
        ]),
        "KEY\\リトルバスターズ！" => Xor2Key::single([
            0xa8, 0x28, 0xfd, 0x66, 0xa0, 0x23, 0x77, 0x69, 0xf9, 0x45, 0xf8, 0x2c, 0x7c, 0x00,
            0xad, 0xf4,
        ]),
        "KEY\\リトルバスターズ！ＥＸ" => Xor2Key {
            segments: vec![
                XorSegment {
                    key: [
                        0xa8, 0x28, 0xfd, 0x71, 0xb4, 0x23, 0x64, 0x15, 0x96, 0x48, 0x8a, 0x43,
                        0x62, 0x0e, 0xad, 0xf0,
                    ],
                    offset: 256,
                    length: 128,
                },
                XorSegment {
                    key: [
                        0xde, 0xd9, 0x4a, 0x18, 0xaf, 0x23, 0x1d, 0x9a, 0xac, 0x23, 0x25, 0x48,
                        0xd8, 0xd4, 0x8f, 0xa7,
                    ],
                    offset: 384,
                    length: 128,
                },
                XorSegment {
                    key: [
                        0xde, 0xf1, 0xb7, 0x69, 0x1b, 0x00, 0x79, 0x8f, 0x3a, 0x6b, 0xaf, 0x0b,
                        0xba, 0xda, 0x22, 0x57,
                    ],
                    offset: 512,
                    length: 16,
                },
                XorSegment {
                    key: [
                        0x76, 0xf1, 0xb7, 0x69, 0x1b, 0x00, 0x79, 0x8f, 0x3a, 0x6b, 0xaf, 0x0b,
                        0xba, 0xda, 0x22, 0x57,
                    ],
                    offset: 528,
                    length: 113,
                },
            ],
        },
        "StudioMebius\\SNOWSE" => Xor2Key::single([
            0xe4, 0xab, 0xa2, 0xc9, 0xec, 0x39, 0x36, 0x62, 0xc9, 0x03, 0xba, 0x6d, 0x2e, 0x9c,
            0xf2, 0x64,
        ]),
        "KEY\\クドわふたー" => Xor2Key::single([
            0x67, 0x1c, 0x21, 0xbe, 0x6f, 0xef, 0xb5, 0x16, 0x4a, 0x82, 0x39, 0x2b, 0xad, 0x3a,
            0x71, 0x3f,
        ]),
        "KEY\\クドわふたー【全年齢対象版】" => Xor2Key::single([
            0xaf, 0x3f, 0xe6, 0x63, 0xad, 0x3a, 0x69, 0x18, 0x85, 0x45, 0xe5, 0x40, 0x1e, 0x7e,
            0xb9, 0xe0,
        ]),
        _ => return None,
    };
    Some(key)
}

/// Decompresses a scenario's code block: `src` starts with the 8-byte
/// block header (packed and unpacked size), `unpacked_len` comes from the
/// scenario header.
pub fn decompress(src: &[u8], unpacked_len: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(unpacked_len);
    let mut at = 8usize;
    let mut mask = 8u8;
    let mut next = |at: &mut usize, mask: &mut u8| -> Option<u8> {
        let byte = *src.get(*at)? ^ XOR_MASK[usize::from(*mask)];
        *at += 1;
        *mask = mask.wrapping_add(1);
        Some(byte)
    };
    let Some(mut flag) = next(&mut at, &mut mask) else {
        bail!("reallive: empty compressed block");
    };
    let mut bit = 1u32;
    while at < src.len() && out.len() < unpacked_len {
        if bit == 256 {
            bit = 1;
            match next(&mut at, &mut mask) {
                Some(byte) => flag = byte,
                None => break,
            }
        }
        if u32::from(flag) & bit != 0 {
            match next(&mut at, &mut mask) {
                Some(byte) => out.push(byte),
                None => break,
            }
        } else {
            let (Some(low), Some(high)) = (next(&mut at, &mut mask), next(&mut at, &mut mask))
            else {
                break;
            };
            let count = usize::from(low) | usize::from(high) << 8;
            let distance = count >> 4;
            let length = (count & 0x0f) + 2;
            if distance == 0 || distance > out.len() {
                bail!("reallive: corrupt compressed data (distance {distance})");
            }
            let start = out.len() - distance;
            for i in 0..length {
                if out.len() >= unpacked_len {
                    break;
                }
                out.push(out[start + i]);
            }
        }
        bit <<= 1;
    }
    Ok(out)
}

/// Compresses `data` so that [`decompress`] restores it (literals only:
/// used by tests and the scenario writer, not size-optimal).
pub fn compress_literal(data: &[u8]) -> Vec<u8> {
    let mut raw = vec![0u8; 8];
    for chunk in data.chunks(8) {
        let flag = if chunk.len() == 8 {
            0xff
        } else {
            ((1u16 << chunk.len()) - 1) as u8
        };
        raw.push(flag);
        raw.extend_from_slice(chunk);
    }
    let packed = raw.len() as u32;
    raw[0..4].copy_from_slice(&packed.to_le_bytes());
    raw[4..8].copy_from_slice(&(data.len() as u32).to_le_bytes());
    for (i, byte) in raw.iter_mut().enumerate().skip(8) {
        *byte ^= XOR_MASK[i % 256];
    }
    raw
}

/// Recovers an unknown second-level key from the first-level-decompressed
/// code of many scenarios.
///
/// RealLive second-level XOR keys have a 16-byte period starting at byte
/// 256, most commonly a single 257-byte segment (`256..513`), or 128-byte
/// aligned segments followed by a tail (`256..384`, `384..512`, `512..528`,
/// `528..641`, as in Little Busters! EX).
///
/// The unencrypted tail past the XOR2 region is plain bytecode whose byte
/// distribution is strongly skewed (`$`, `#`, `\xff`, `\0`, text lead
/// bytes). Pooling log-likelihood scores modulo 16 across aligned blocks
/// yields 7x-16x more samples per key byte than independent per-position
/// scoring, recovering both standard 257-byte keys and multi-segment keys
/// accurately from as few as 16 scenarios.
pub fn derive_xor2_key(codes: &[Vec<u8>]) -> Option<Xor2Key> {
    const START: usize = 256;
    const END: usize = 1024;
    const BLOCK: usize = 128;

    // Background distribution from the unencrypted tails.
    let mut counts = [1.0f64; 256];
    for code in codes {
        for &byte in code.iter().skip(END) {
            counts[usize::from(byte)] += 1.0;
        }
    }
    let mut total: f64 = counts.iter().sum();
    if total < 10_000.0 {
        // Fallback for archives with shorter scenarios: sample past byte 641.
        counts = [1.0f64; 256];
        for code in codes {
            for &byte in code.iter().skip(641) {
                counts[usize::from(byte)] += 1.0;
            }
        }
        total = counts.iter().sum();
        if total < 4_000.0 {
            return None;
        }
    }
    let log_p: Vec<f64> = counts.iter().map(|count| (count / total).ln()).collect();

    let best_lane_xor = |start: usize, end: usize, lane: usize| -> Option<(u8, f64, usize)> {
        let mut hist = [0u32; 256];
        let mut sample_count = 0usize;
        let mut pos = start + lane;
        while pos < end {
            for code in codes {
                if let Some(&byte) = code.get(pos) {
                    hist[usize::from(byte)] += 1;
                    sample_count += 1;
                }
            }
            pos += 16;
        }
        if sample_count < 8 {
            return None;
        }
        let score = |x: u8| -> f64 {
            let mut s = 0.0;
            for (b, &c) in hist.iter().enumerate() {
                if c != 0 {
                    s += f64::from(c) * log_p[b ^ usize::from(x)];
                }
            }
            s
        };
        let zero_score = score(0);
        let (best, best_score) = (0..=255u8)
            .map(|x| (x, score(x)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .expect("256 candidates");
        Some((best, best_score - zero_score, sample_count))
    };

    let derive_range_key = |start: usize, end: usize| -> Option<([u8; 16], f64, usize)> {
        let mut key = [0u8; 16];
        let mut total_gain = 0.0;
        let mut total_samples = 0usize;
        for (lane, slot) in key.iter_mut().enumerate() {
            let (best, gain, count) = best_lane_xor(start, end, lane)?;
            *slot = best;
            total_gain += gain;
            total_samples += count;
        }
        if total_samples == 0 || key == [0u8; 16] {
            return None;
        }
        // Require a clear per-byte log-likelihood improvement over unencrypted.
        if total_gain > total_samples as f64 * 0.35 {
            Some((key, total_gain, total_samples))
        } else {
            None
        }
    };

    let pos_score_diff = |pos: usize, cand: u8, baseline: u8| -> Option<(f64, usize)> {
        let mut diff = 0.0;
        let mut count = 0usize;
        for code in codes {
            if let Some(&byte) = code.get(pos) {
                diff += log_p[usize::from(byte ^ cand)] - log_p[usize::from(byte ^ baseline)];
                count += 1;
            }
        }
        (count >= 8).then_some((diff, count))
    };

    // First 128-byte block [256..384) must be encrypted for any XOR2 archive.
    let (key0, _, _) = derive_range_key(START, START + BLOCK)?;
    let block1 = derive_range_key(START + BLOCK, START + 2 * BLOCK);

    // Common case: single 16-byte key covering [256..512) (and usually byte 512 = 257 bytes).
    if let Some((key1, _, _)) = block1
        && key1 == key0
    {
        // Re-derive pooled across the full 257-byte span [256..513) for maximum precision.
        let pooled_key = derive_range_key(START, START + 257)
            .map(|(k, _, _)| k)
            .unwrap_or(key0);

        // Check if encryption continues past byte 512 (i.e. [513..528) or [528..640)).
        let tail_528 = derive_range_key(528, 641);
        let tail_513_encrypted = {
            let mut gain = 0.0;
            let mut samples = 0usize;
            for pos in 513..528 {
                if let Some((best, g, n)) = best_lane_xor(pos, pos + 1, 0) {
                    if best != 0 {
                        gain += g;
                    }
                    samples += n;
                }
            }
            samples > 0 && gain > samples as f64 * 0.45
        };

        if tail_528.is_none() && !tail_513_encrypted {
            // Standard RealLive single-segment 257-byte XOR2 key.
            return Some(Xor2Key::single(pooled_key));
        }
    }

    // Multi-segment or non-standard length layout (e.g. Little Busters! EX:
    // 256..384, 384..512, 512..528, 528..641).
    let mut segments: Vec<XorSegment> = Vec::new();
    let push_or_merge = |segments: &mut Vec<XorSegment>, seg: XorSegment| {
        if let Some(last) = segments.last_mut()
            && last.offset + last.length == seg.offset
            && last.length % 16 == 0
            && last.key == seg.key
        {
            last.length += seg.length;
        } else {
            segments.push(seg);
        }
    };

    push_or_merge(
        &mut segments,
        XorSegment {
            key: key0,
            offset: START,
            length: BLOCK,
        },
    );

    if let Some((key1, _, _)) = block1 {
        push_or_merge(
            &mut segments,
            XorSegment {
                key: key1,
                offset: START + BLOCK,
                length: BLOCK,
            },
        );
    } else {
        // Only [256..384) encrypted; check whether byte 384 is also XORed with key0[0].
        if let Some((diff, count)) = pos_score_diff(START + BLOCK, key0[0], 0)
            && diff > count as f64 * 0.35
        {
            segments[0].length += 1;
        }
        return Some(Xor2Key { segments });
    }

    // Check tail starting at 512: either [512..528) + [528..641) (LB!EX layout)
    // or continuing 128-byte blocks.
    if let Some((key3, _, _)) = derive_range_key(528, 641) {
        // Derive the 16-byte transition [512..528), anchoring to `key3` unless
        // a byte position strongly prefers a distinct XOR value (like LB!EX byte 512).
        let mut key2 = key3;
        for (lane, slot) in key2.iter_mut().enumerate() {
            if let Some((best, _, _)) = best_lane_xor(512 + lane, 512 + lane + 1, 0)
                && best != key3[lane]
                && let Some((diff, count)) = pos_score_diff(512 + lane, best, key3[lane])
                && diff > count as f64 * 0.45
            {
                *slot = best;
            }
        }
        push_or_merge(
            &mut segments,
            XorSegment {
                key: key2,
                offset: 512,
                length: 16,
            },
        );
        push_or_merge(
            &mut segments,
            XorSegment {
                key: key3,
                offset: 528,
                length: 113,
            },
        );
        // Check any further 128-byte blocks up to END.
        let mut cursor = 640;
        while cursor + BLOCK <= END {
            if let Some((k, _, _)) = derive_range_key(cursor, cursor + BLOCK) {
                if segments.last().is_some_and(|s| s.offset + s.length == 641) {
                    segments.last_mut().expect("last").length -= 1;
                }
                push_or_merge(
                    &mut segments,
                    XorSegment {
                        key: k,
                        offset: cursor,
                        length: BLOCK,
                    },
                );
                cursor += BLOCK;
            } else {
                break;
            }
        }
    } else if let Some((diff, count)) = pos_score_diff(512, segments.last().expect("seg").key[0], 0)
        && diff > count as f64 * 0.35
    {
        segments.last_mut().expect("seg").length += 1;
    }

    Some(Xor2Key { segments })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_compression_round_trips() {
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 7 % 251) as u8).collect();
        assert_eq!(
            decompress(&compress_literal(&data), data.len()).unwrap(),
            data
        );
    }

    #[test]
    fn back_references_copy_overlapping_runs() {
        // flag 0b10: literal 'a' then a back reference (distance 1, length 5).
        let mut raw = vec![0u8; 8];
        raw.push(0b01);
        raw.push(b'a');
        let count: u16 = (1 << 4) | 3;
        raw.extend_from_slice(&count.to_le_bytes());
        for (i, byte) in raw.iter_mut().enumerate().skip(8) {
            *byte ^= XOR_MASK[i % 256];
        }
        assert_eq!(decompress(&raw, 6).unwrap(), b"aaaaaa");
    }

    #[test]
    fn derives_a_key_from_many_scenarios() {
        // Fake bytecode with a skewed byte distribution.
        let mut state = 12345u32;
        let mut random = move || {
            state = state.wrapping_mul(1103515245).wrapping_add(12345);
            (state >> 16) as u8
        };
        let alphabet = b"$\xff\x00\x00\x00\x00#\x01\x02\n\x0a@$$$\x82\x82\xa0\xa9(),";
        let key = Xor2Key::single(*b"0123456789abcdef");
        let codes: Vec<Vec<u8>> = (0..200)
            .map(|_| {
                let mut code: Vec<u8> = (0..3000)
                    .map(|_| alphabet[usize::from(random()) % alphabet.len()])
                    .collect();
                key.apply(&mut code);
                code
            })
            .collect();
        let derived = derive_xor2_key(&codes).unwrap();
        let mut probe = vec![0u8; 1024];
        key.apply(&mut probe);
        let mut again = vec![0u8; 1024];
        derived.apply(&mut again);
        assert_eq!(probe, again);
    }

    #[test]
    fn derives_single_key_from_small_sample_with_short_stubs_and_zero_byte() {
        let mut state = 0x5eed_cafeu32;
        let mut random = move || {
            state = state.wrapping_mul(1103515245).wrapping_add(12345);
            (state >> 16) as u8
        };
        let alphabet = b"$\xff\x00\x00\x00\x00#\x01\x02\n\x0a@$$$\x82\x82\xa0\xa9(),";
        let key = Xor2Key::single([
            0xb5, 0x0d, 0x8c, 0x7e, 0x9f, 0x7d, 0x63, 0x58, 0xce, 0x00, 0xba, 0x7c, 0x2b, 0x5e,
            0xb4, 0xc7,
        ]);
        let mut codes: Vec<Vec<u8>> = (0..16)
            .map(|i| {
                let len = if i == 1 { 358 } else { 2400 };
                let mut code: Vec<u8> = (0..len)
                    .map(|_| alphabet[usize::from(random()) % alphabet.len()])
                    .collect();
                key.apply(&mut code);
                code
            })
            .collect();
        let derived = derive_xor2_key(&codes).expect("derived key");
        assert_eq!(derived, key);
        // Also verify unencrypted bytecode returns None.
        for code in &mut codes {
            key.apply(code);
        }
        assert!(derive_xor2_key(&codes).is_none());
    }

    #[test]
    fn derives_multi_segment_key_like_little_busters_ex() {
        let mut state = 987654321u32;
        let mut random = move || {
            state = state.wrapping_mul(1103515245).wrapping_add(12345);
            (state >> 16) as u8
        };
        let alphabet = b"$\xff\x00\x00\x00\x00#\x01\x02\n\x0a@$$$\x82\x82\xa0\xa9(),";
        let key = known_xor2_key("KEY\\リトルバスターズ！ＥＸ").unwrap();
        let codes: Vec<Vec<u8>> = (0..64)
            .map(|_| {
                let mut code: Vec<u8> = (0..3000)
                    .map(|_| alphabet[usize::from(random()) % alphabet.len()])
                    .collect();
                key.apply(&mut code);
                code
            })
            .collect();
        let derived = derive_xor2_key(&codes).expect("derived multi-segment key");
        let mut probe = vec![0u8; 1024];
        key.apply(&mut probe);
        let mut again = vec![0u8; 1024];
        derived.apply(&mut again);
        assert_eq!(probe, again);
    }
}
