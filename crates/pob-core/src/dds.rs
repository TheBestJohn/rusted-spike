//! DDS textures, optionally Zstandard-compressed (`.dds.zst`), as Path of
//! Building for PoE 2 ships its passive tree art: DX10 headers, texture arrays
//! (one layer per icon, chosen with DrawImage's stackIdx) and full mip chains,
//! in RGBA8, BC1 or BC7.
//!
//! Block-compressed data is kept as it is so the renderer can upload it
//! compressed; `decode_rgba` turns a level into RGBA8 where it cannot.

use std::io::Read;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Rgba8,
    Bc1,
    Bc3,
    Bc7,
}

impl Format {
    fn from_dxgi(dxgi: u32) -> Option<Format> {
        Some(match dxgi {
            28 | 29 => Format::Rgba8, // R8G8B8A8_UNORM(_SRGB)
            71 | 72 => Format::Bc1,
            77 | 78 => Format::Bc3,
            98 | 99 => Format::Bc7,
            _ => return None,
        })
    }

    fn from_fourcc(cc: &[u8]) -> Option<Format> {
        match cc {
            b"DXT1" => Some(Format::Bc1),
            b"DXT5" => Some(Format::Bc3),
            _ => None,
        }
    }

    pub fn is_compressed(self) -> bool {
        self != Format::Rgba8
    }

    /// Bytes for one mip level of this size.
    pub fn level_size(self, width: u32, height: u32) -> usize {
        let (w, h) = (width.max(1) as usize, height.max(1) as usize);
        match self {
            Format::Rgba8 => w * h * 4,
            Format::Bc1 => w.div_ceil(4) * h.div_ceil(4) * 8,
            Format::Bc3 | Format::Bc7 => w.div_ceil(4) * h.div_ceil(4) * 16,
        }
    }
}

/// Size and shape, from the header alone.
#[derive(Clone, Copy, Debug)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    pub layers: u32,
    pub mips: u32,
    pub format: Format,
    /// Where the pixel data starts.
    data_offset: usize,
}

pub struct Dds {
    pub info: Info,
    /// `levels[layer][mip]`.
    pub levels: Vec<Vec<Vec<u8>>>,
}

pub fn is_dds(path: &Path) -> bool {
    let name = path.to_string_lossy().to_ascii_lowercase();
    name.ends_with(".dds") || name.ends_with(".dds.zst")
}

fn open(path: &Path) -> Result<Box<dyn Read>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let reader = std::io::BufReader::new(file);
    if path.to_string_lossy().to_ascii_lowercase().ends_with(".zst") {
        let dec = ruzstd::decoding::StreamingDecoder::new(reader).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Box::new(dec))
    } else {
        Ok(Box::new(reader))
    }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn parse_header(b: &[u8]) -> Result<Info, String> {
    if b.len() < 128 || &b[0..4] != b"DDS " {
        return Err("not a DDS file".into());
    }
    let height = u32_at(b, 12);
    let width = u32_at(b, 16);
    let mips = u32_at(b, 28).max(1);
    let fourcc = &b[84..88];
    let (format, layers, data_offset) = if fourcc == b"DX10" {
        if b.len() < 148 {
            return Err("truncated DX10 header".into());
        }
        let dxgi = u32_at(b, 128);
        let format = Format::from_dxgi(dxgi).ok_or_else(|| format!("unsupported DXGI format {dxgi}"))?;
        (format, u32_at(b, 140).max(1), 148)
    } else if let Some(format) = Format::from_fourcc(fourcc) {
        (format, 1, 128)
    } else if u32_at(b, 80) & 0x40 != 0 && u32_at(b, 88) == 32 {
        // Uncompressed RGB(A) with 32 bits per pixel; PoB's files are RGBA order.
        (Format::Rgba8, 1, 128)
    } else {
        return Err(format!("unsupported DDS pixel format {:?}", String::from_utf8_lossy(fourcc)));
    };
    if width == 0 || height == 0 {
        return Err("empty DDS".into());
    }
    Ok(Info { width, height, layers, mips, format, data_offset })
}

/// Read only the header (for ImageSize while the rest loads).
pub fn read_info(path: &Path) -> Result<Info, String> {
    let mut r = open(path)?;
    let mut head = vec![0u8; 148];
    let mut got = 0;
    while got < head.len() {
        match r.read(&mut head[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    head.truncate(got);
    parse_header(&head).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn load(path: &Path) -> Result<Dds, String> {
    let mut bytes = Vec::new();
    open(path)?.read_to_end(&mut bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    let info = parse_header(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut at = info.data_offset;
    let mut levels = Vec::with_capacity(info.layers as usize);
    for _ in 0..info.layers {
        let mut mips = Vec::with_capacity(info.mips as usize);
        for m in 0..info.mips {
            let size = info.format.level_size(info.width >> m, info.height >> m);
            let Some(data) = bytes.get(at..at + size) else {
                return Err(format!("{}: truncated pixel data", path.display()));
            };
            mips.push(data.to_vec());
            at += size;
        }
        levels.push(mips);
    }
    Ok(Dds { info, levels })
}

/// Decode one level to RGBA8.
pub fn decode_rgba(format: Format, width: u32, height: u32, data: &[u8]) -> Result<Vec<u8>, String> {
    let (w, h) = (width.max(1) as usize, height.max(1) as usize);
    if format == Format::Rgba8 {
        return Ok(data.to_vec());
    }
    let mut px = vec![0u32; w * h];
    let res = match format {
        Format::Bc1 => texture2ddecoder::decode_bc1(data, w, h, &mut px),
        Format::Bc3 => texture2ddecoder::decode_bc3(data, w, h, &mut px),
        Format::Bc7 => texture2ddecoder::decode_bc7(data, w, h, &mut px),
        Format::Rgba8 => unreachable!(),
    };
    res.map_err(|e| e.to_string())?;
    // The decoder writes each pixel as a u32 in BGRA byte order.
    let mut out = Vec::with_capacity(w * h * 4);
    for p in px {
        let [b, g, r, a] = p.to_le_bytes();
        out.extend([r, g, b, a]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_sizes() {
        assert_eq!(Format::Bc1.level_size(172, 172), 43 * 43 * 8);
        assert_eq!(Format::Bc7.level_size(1, 1), 16);
        assert_eq!(Format::Rgba8.level_size(108, 108), 108 * 108 * 4);
    }

    #[test]
    fn header_and_bc1_decode() {
        // A 4x4 BC1 texture, one layer: colour 0 red, colour 1 blue, all texels colour 0.
        let mut b = vec![0u8; 148];
        b[0..4].copy_from_slice(b"DDS ");
        b[12..16].copy_from_slice(&4u32.to_le_bytes());
        b[16..20].copy_from_slice(&4u32.to_le_bytes());
        b[28..32].copy_from_slice(&1u32.to_le_bytes());
        b[84..88].copy_from_slice(b"DX10");
        b[128..132].copy_from_slice(&71u32.to_le_bytes());
        b[140..144].copy_from_slice(&1u32.to_le_bytes());
        let info = parse_header(&b).unwrap();
        assert_eq!((info.width, info.height, info.layers, info.format), (4, 4, 1, Format::Bc1));
        let block = [0x00, 0xF8, 0x1F, 0x00, 0, 0, 0, 0]; // c0 = 0xF800 (red), c1 = 0x001F (blue)
        let rgba = decode_rgba(Format::Bc1, 4, 4, &block).unwrap();
        assert_eq!(&rgba[0..4], &[255, 0, 0, 255]);
    }
}
