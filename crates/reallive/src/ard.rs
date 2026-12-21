//! RealLive `.ARD` click-area maps (`CURSORAREA_LOAD` / `CURSORAREA_GET`).
//!
//! An `.ARD` file is either a raw `AREA\0` image or a RealLive LZ77-compressed
//! container (`packed_len: u32, unpacked_len: u32` followed by LZ77 stream)
//! whose payload starts with `AREA\0`, width/height at `+8/+12`, a 256-byte
//! table at `+0x20..+0x120`, and a `width * height` byte grid of area IDs at
//! `+0x120`. Coordinates are scaled linearly from the game's display size into
//! the map's authored dimensions.

use anyhow::{Result, bail};

const HEADER_SIZE: usize = 0x120;
const MAX_UNPACKED_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct AreaMap {
    width: usize,
    height: usize,
    ids: Vec<u8>,
}

fn decompress_lz(src: &[u8], unpacked_len: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(unpacked_len);
    let mut at = 0usize;
    while at < src.len() && out.len() < unpacked_len {
        let flag = src[at];
        at += 1;
        for bit in 0..8 {
            if at >= src.len() || out.len() >= unpacked_len {
                break;
            }
            if (flag & (1 << bit)) != 0 {
                out.push(src[at]);
                at += 1;
            } else {
                if at + 1 >= src.len() {
                    break;
                }
                let val = usize::from(src[at]) | (usize::from(src[at + 1]) << 8);
                at += 2;
                let distance = val >> 4;
                let length = (val & 0x0f) + 2;
                if distance == 0 || distance > out.len() {
                    bail!("reallive: corrupt ARD LZ77 back-reference (distance {distance})");
                }
                let start = out.len() - distance;
                for i in 0..length {
                    if out.len() >= unpacked_len {
                        break;
                    }
                    out.push(out[start + i]);
                }
            }
        }
    }
    Ok(out)
}

impl AreaMap {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let unpacked;
        let raw: &[u8] = if bytes.starts_with(b"AREA") {
            bytes
        } else {
            if bytes.len() < 8 {
                bail!("reallive: ARD file is shorter than its container header");
            }
            let unpacked_len =
                u32::from_le_bytes(bytes[4..8].try_into().expect("four bytes")) as usize;
            if !(HEADER_SIZE..=MAX_UNPACKED_BYTES).contains(&unpacked_len) {
                bail!("reallive: invalid ARD unpacked size {unpacked_len}");
            }
            unpacked = decompress_lz(&bytes[8..], unpacked_len)?;
            &unpacked
        };

        if raw.len() < HEADER_SIZE || &raw[0..4] != b"AREA" {
            bail!("reallive: invalid ARD header");
        }
        let width = u32::from_le_bytes(raw[8..12].try_into().expect("four bytes")) as usize;
        let height = u32::from_le_bytes(raw[12..16].try_into().expect("four bytes")) as usize;
        let length = width
            .checked_mul(height)
            .ok_or_else(|| anyhow::anyhow!("reallive: ARD dimensions overflow"))?;
        if width == 0 || height == 0 {
            bail!("reallive: ARD dimensions are empty ({width}x{height})");
        }
        let ids = raw
            .get(HEADER_SIZE..HEADER_SIZE + length)
            .ok_or_else(|| anyhow::anyhow!("reallive: ARD map is truncated"))?
            .to_vec();
        Ok(Self { width, height, ids })
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// Returns the area ID (0 for background, 1..=255 for an interactive area)
    /// at display coordinates `(x, y)` inside a `(screen_w, screen_h)` screen.
    pub fn area_at(&self, x: i32, y: i32, screen_w: u32, screen_h: u32) -> i32 {
        if x < 0 || y < 0 || screen_w == 0 || screen_h == 0 {
            return 0;
        }
        let (x, y) = (x as u32, y as u32);
        if x >= screen_w || y >= screen_h {
            return 0;
        }
        let ax = (x as usize) * self.width / (screen_w as usize);
        let ay = (y as usize) * self.height / (screen_h as usize);
        i32::from(self.ids[ay * self.width + ax])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_test_ard(width: u32, height: u32, grid: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; HEADER_SIZE + grid.len()];
        out[0..4].copy_from_slice(b"AREA");
        out[8..12].copy_from_slice(&width.to_le_bytes());
        out[12..16].copy_from_slice(&height.to_le_bytes());
        out[HEADER_SIZE..].copy_from_slice(grid);
        out
    }

    fn compress_literal(raw: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; 8];
        for chunk in raw.chunks(8) {
            let flag = if chunk.len() == 8 {
                0xff
            } else {
                ((1u16 << chunk.len()) - 1) as u8
            };
            out.push(flag);
            out.extend_from_slice(chunk);
        }
        let packed = out.len() as u32;
        out[0..4].copy_from_slice(&packed.to_le_bytes());
        out[4..8].copy_from_slice(&(raw.len() as u32).to_le_bytes());
        out
    }

    #[test]
    fn parses_raw_and_lz_compressed_ard_and_scales_to_display() {
        let raw = raw_test_ard(2, 2, &[1, 2, 3, 4]);
        for bytes in [raw.clone(), compress_literal(&raw)] {
            let map = AreaMap::parse(&bytes).unwrap();
            assert_eq!((map.width(), map.height()), (2, 2));
            assert_eq!(map.area_at(0, 0, 1280, 720), 1);
            assert_eq!(map.area_at(1279, 0, 1280, 720), 2);
            assert_eq!(map.area_at(0, 719, 1280, 720), 3);
            assert_eq!(map.area_at(1279, 719, 1280, 720), 4);
            assert_eq!(map.area_at(-1, 0, 1280, 720), 0);
            assert_eq!(map.area_at(1280, 0, 1280, 720), 0);
        }
    }
}
