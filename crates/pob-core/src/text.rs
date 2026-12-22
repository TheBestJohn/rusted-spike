//! Text using SimpleGraphic's own bitmap fonts (runtime/SimpleGraphic/Fonts).
//!
//! Each family has a `.tgf` metrics file with one block per pixel height, and
//! a `<family>.<height>.tga` glyph sheet per height. Glyph entries are
//! `GLYPH x y width spaceLeft spaceRight` for character codes 0-127.

use std::path::{Path, PathBuf};

use crate::draw::DrawState;
use crate::escape::escape_at;
use crate::textures::{TexFlags, TextureStore};

const FAMILIES: [(&str, &str); 7] = [
    ("FIXED", "Bitstream Vera Sans Mono"),
    ("VAR", "Liberation Sans"),
    ("VAR BOLD", "Liberation Sans Bold"),
    ("FONTIN SC", "Fontin SmallCaps"),
    ("FONTIN SC ITALIC", "Fontin SmallCaps Italic"),
    ("FONTIN", "Fontin"),
    ("FONTIN ITALIC", "Fontin Italic"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
    CenterX,
    RightX,
}

impl Align {
    pub fn from_name(name: &str) -> Self {
        match name {
            "CENTER" => Align::Center,
            "RIGHT" => Align::Right,
            "CENTER_X" => Align::CenterX,
            "RIGHT_X" => Align::RightX,
            _ => Align::Left,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Glyph {
    x: u16,
    y: u16,
    width: u16,
    space_left: i16,
    space_right: i16,
}

impl Glyph {
    fn advance(&self) -> f32 {
        (self.space_left + self.width as i16 + self.space_right) as f32
    }
}

enum Sheet {
    NotLoaded,
    Loaded { tex: u32, w: f32, h: f32 },
    Failed,
}

struct Size {
    height: u32,
    glyphs: Vec<Glyph>,
    sheet: Sheet,
}

struct Family {
    file_stem: PathBuf,
    /// Sorted by height, ascending.
    sizes: Vec<Size>,
}

fn parse_tgf(text: &str) -> Vec<Size> {
    let mut sizes: Vec<Size> = Vec::new();
    for line in text.lines() {
        let line = line.split("//").next().unwrap_or("").trim().trim_end_matches(';');
        let mut it = line.split_whitespace();
        match it.next() {
            Some("HEIGHT") => {
                if let Some(Ok(h)) = it.next().map(str::parse) {
                    sizes.push(Size { height: h, glyphs: Vec::with_capacity(128), sheet: Sheet::NotLoaded });
                }
            }
            Some("GLYPH") => {
                let n: Vec<i32> = it.filter_map(|t| t.parse().ok()).collect();
                if let (Some(size), [x, y, w, l, r]) = (sizes.last_mut(), n.as_slice()) {
                    size.glyphs.push(Glyph {
                        x: *x as u16,
                        y: *y as u16,
                        width: *w as u16,
                        space_left: *l as i16,
                        space_right: *r as i16,
                    });
                }
            }
            _ => {}
        }
    }
    sizes.retain(|s| !s.glyphs.is_empty());
    sizes.sort_by_key(|s| s.height);
    sizes
}

pub struct TextSystem {
    families: Vec<Family>,
}

/// Index into the family table for a SimpleGraphic font name.
pub fn font_index(name: &str) -> usize {
    FAMILIES.iter().position(|(n, _)| *n == name).unwrap_or(1)
}

/// Iterate glyph codes in a line, skipping escapes. Non-ASCII becomes '?',
/// since the bitmap fonts only cover codes 0-127.
fn for_each_code(line: &[u8], mut f: impl FnMut(usize, Option<[f32; 3]>, u8)) {
    let mut i = 0;
    while i < line.len() {
        if let Some((c, n)) = escape_at(line, i) {
            f(i, Some(c), 0);
            i += n;
            continue;
        }
        let b = line[i];
        if b == b'\t' {
            f(i, None, b' ');
            i += 1;
        } else if b < 0x20 {
            // Other control characters have box glyphs in the sheets; skip them.
            i += 1;
        } else if b < 0x80 {
            f(i, None, b);
            i += 1;
        } else {
            // Skip a whole UTF-8 sequence as one '?'.
            f(i, None, b'?');
            i += 1;
            while i < line.len() && (line[i] & 0xc0) == 0x80 {
                i += 1;
            }
        }
    }
}

impl TextSystem {
    pub fn new(font_dir: &Path) -> Result<Self, String> {
        let mut families = Vec::new();
        for (_, file) in FAMILIES {
            let tgf = font_dir.join(format!("{file}.tgf"));
            let text = std::fs::read_to_string(&tgf).map_err(|e| format!("{}: {e}", tgf.display()))?;
            let sizes = parse_tgf(&text);
            if sizes.is_empty() {
                return Err(format!("{}: no glyph data", tgf.display()));
            }
            families.push(Family { file_stem: font_dir.join(file), sizes });
        }
        Ok(Self { families })
    }

    /// Smallest size at least `height` tall (downscaling stays crisp), else the largest.
    fn pick(&self, font: usize, height: f32) -> usize {
        let sizes = &self.families[font].sizes;
        sizes.iter().position(|s| s.height as f32 >= height).unwrap_or(sizes.len() - 1)
    }

    fn line_width(size: &Size, line: &[u8]) -> f32 {
        let mut w = 0.0;
        for_each_code(line, |_, esc, code| {
            if esc.is_none() {
                w += size.glyphs.get(code as usize).map_or(0.0, Glyph::advance);
            }
        });
        w
    }

    /// Width in virtual units of `text` drawn `height` virtual units tall, with
    /// `dpi` physical pixels per virtual unit (glyph sizes are chosen in pixels).
    pub fn width(&self, height: f32, font: usize, text: &[u8], dpi: f32) -> f32 {
        let px = height * dpi;
        let size = &self.families[font].sizes[self.pick(font, px)];
        let scale = px / size.height as f32;
        let w = text.split(|&b| b == b'\n').map(|l| Self::line_width(size, l)).fold(0.0, f32::max);
        (w * scale).round() / dpi
    }

    fn sheet(&mut self, font: usize, idx: usize, textures: &mut TextureStore) -> Option<(u32, f32, f32)> {
        let family = &mut self.families[font];
        let size = &mut family.sizes[idx];
        if let Sheet::NotLoaded = size.sheet {
            let mut path = family.file_stem.clone().into_os_string();
            path.push(format!(".{}.tga", size.height));
            let path = PathBuf::from(path);
            size.sheet = match textures.load(&path, TexFlags { clamp: true, mipmap: false, nearest: false }, false) {
                Some(tex) => {
                    let (w, h) = textures.size(tex);
                    Sheet::Loaded { tex, w: w as f32, h: h as f32 }
                }
                None => Sheet::Failed,
            };
        }
        match size.sheet {
            Sheet::Loaded { tex, w, h } => Some((tex, w, h)),
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        ds: &mut DrawState,
        textures: &mut TextureStore,
        left: f32,
        top: f32,
        align: Align,
        height: f32,
        font: usize,
        text: &[u8],
    ) {
        // Lay out in physical pixels so glyphs come from the sheet nearest their real size.
        let dpi = ds.scale;
        let (left, top, height) = (left * dpi, top * dpi, height * dpi);
        let idx = self.pick(font, height);
        let Some((tex, tw, th)) = self.sheet(font, idx, textures) else { return };
        let size = &self.families[font].sizes[idx];
        let scale = height / size.height as f32;
        let gh = size.height as f32;
        let vp_w = ds.viewport.w as f32 * dpi;
        let mut color = ds.color;
        for (line_no, line) in text.split(|&b| b == b'\n').enumerate() {
            let lw = Self::line_width(size, line) * scale;
            let mut x = match align {
                Align::Left => left,
                Align::Center => (vp_w - lw) / 2.0 + left,
                Align::Right => vp_w - lw - left,
                Align::CenterX => left - lw / 2.0,
                Align::RightX => left - lw,
            }
            .floor();
            let y = (top + line_no as f32 * height).round();
            for_each_code(line, |_, esc, code| {
                if let Some(c) = esc {
                    color = [c[0], c[1], c[2], color[3]];
                    return;
                }
                let Some(g) = size.glyphs.get(code as usize) else { return };
                if g.width > 0 && code != b' ' {
                    let tc = [
                        g.x as f32 / tw,
                        g.y as f32 / th,
                        (g.x + g.width) as f32 / tw,
                        (g.y as f32 + gh) / th,
                    ];
                    ds.rect_px(tex, x + g.space_left as f32 * scale, y, g.width as f32 * scale, height, tc, color);
                }
                x += g.advance() * scale;
            });
        }
    }

    /// 1-based byte index of the character boundary nearest (`cx`, `cy`),
    /// with coordinates relative to the text origin.
    pub fn cursor_index(&self, height: f32, font: usize, text: &[u8], cx: f32, cy: f32, dpi: f32) -> usize {
        let (height, cx, cy) = (height * dpi, cx * dpi, cy * dpi);
        let size = &self.families[font].sizes[self.pick(font, height)];
        let scale = height / size.height as f32;
        let lines: Vec<&[u8]> = text.split(|&b| b == b'\n').collect();
        let line_idx = if cy < 0.0 { 0 } else { ((cy / height) as usize).min(lines.len() - 1) };
        let offset: usize = lines[..line_idx].iter().map(|l| l.len() + 1).sum();
        let line = lines[line_idx];
        let mut x = 0.0;
        let mut found = None;
        for_each_code(line, |i, esc, code| {
            if found.is_some() || esc.is_some() {
                return;
            }
            let adv = size.glyphs.get(code as usize).map_or(0.0, Glyph::advance) * scale;
            if cx < x + adv / 2.0 {
                found = Some(i);
            }
            x += adv;
        });
        offset + found.unwrap_or(line.len()) + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fonts from a Path of Building checkout: POB_TEST_ROOT, else `PathOfBuilding/`
    /// beside the workspace.
    fn fonts_dir() -> PathBuf {
        let root = std::env::var_os("POB_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../PathOfBuilding"));
        root.join("runtime/SimpleGraphic/Fonts")
    }

    #[test]
    fn loads_all_families() {
        let ts = TextSystem::new(&fonts_dir()).unwrap();
        for f in &ts.families {
            assert_eq!(f.sizes.len(), 16);
            assert!(f.sizes.iter().all(|s| s.glyphs.len() == 128));
        }
    }

    #[test]
    fn width_and_cursor() {
        let ts = TextSystem::new(&fonts_dir()).unwrap();
        let fixed = font_index("FIXED");
        let one = ts.width(14.0, fixed, b"a", 1.0);
        assert!(one > 0.0);
        assert_eq!(ts.width(14.0, fixed, b"^1aa^xffffffa", 1.0), one * 3.0);
        assert_eq!(ts.width(14.0, fixed, b"aaa\na", 1.0), one * 3.0);
        assert_eq!(ts.cursor_index(14.0, fixed, b"abc", 0.0, 0.0, 1.0), 1);
        assert_eq!(ts.cursor_index(14.0, fixed, b"abc", one * 1.6, 0.0, 1.0), 3);
        assert_eq!(ts.cursor_index(14.0, fixed, b"abc", 1000.0, 0.0, 1.0), 4);
        assert_eq!(ts.cursor_index(14.0, fixed, b"ab\ncd", 0.0, 20.0, 1.0), 4);
        // At 200%, 14-unit text uses the 28px sheet; virtual widths stay close to 1x.
        let hi = ts.width(14.0, fixed, b"abcdefghij", 2.0);
        let lo = ts.width(14.0, fixed, b"abcdefghij", 1.0);
        assert!((hi - lo).abs() <= lo * 0.1, "{hi} vs {lo}");
        assert_eq!(ts.cursor_index(14.0, fixed, b"abc", 1000.0, 0.0, 2.0), 4);
    }
}
