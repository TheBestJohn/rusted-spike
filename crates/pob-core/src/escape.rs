//! SimpleGraphic colour escapes: `^0`-`^9` and `^xRRGGBB`.

const PALETTE: [[f32; 3]; 10] = [
    [0.0, 0.0, 0.0],
    [1.0, 0.0, 0.0],
    [0.0, 1.0, 0.0],
    [0.0, 0.0, 1.0],
    [1.0, 1.0, 0.0],
    [1.0, 0.0, 1.0],
    [0.0, 1.0, 1.0],
    [1.0, 1.0, 1.0],
    [0.7, 0.7, 0.7],
    [0.4, 0.4, 0.4],
];

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// If an escape starts at `i`, return its colour and byte length.
pub fn escape_at(s: &[u8], i: usize) -> Option<([f32; 3], usize)> {
    if s.get(i) != Some(&b'^') {
        return None;
    }
    match *s.get(i + 1)? {
        d @ b'0'..=b'9' => Some((PALETTE[(d - b'0') as usize], 2)),
        b'x' | b'X' if i + 8 <= s.len() => {
            let mut c = [0f32; 3];
            for (k, ch) in c.iter_mut().enumerate() {
                let hi = hex(s[i + 2 + k * 2])?;
                let lo = hex(s[i + 3 + k * 2])?;
                *ch = (hi * 16 + lo) as f32 / 255.0;
            }
            Some((c, 8))
        }
        _ => None,
    }
}

pub fn strip(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if let Some((_, n)) = escape_at(s, i) {
            i += n;
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_escapes() {
        assert_eq!(escape_at(b"^7x", 0), Some(([1.0, 1.0, 1.0], 2)));
        let (c, n) = escape_at(b"^xFF8000", 0).unwrap();
        assert_eq!(n, 8);
        assert!((c[1] - 128.0 / 255.0).abs() < 1e-6);
        assert_eq!(escape_at(b"^xFF80", 0), None);
        assert_eq!(escape_at(b"^q", 0), None);
        assert_eq!(strip(b"a^1b^xffffffc^"), b"abc^");
    }
}
