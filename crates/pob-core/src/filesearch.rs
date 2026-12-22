//! NewFileSearch: glob over one directory, with `*` and `?` in the file-name part.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use mlua::{UserData, UserDataMethods};

pub struct FileSearch {
    entries: Vec<(String, u64, f64)>,
    pos: usize,
}

fn glob_match(pat: &[u8], name: &[u8]) -> bool {
    match (pat.first(), name.first()) {
        (None, None) => true,
        (Some(b'*'), _) => glob_match(&pat[1..], name) || (!name.is_empty() && glob_match(pat, &name[1..])),
        (Some(b'?'), Some(_)) => glob_match(&pat[1..], &name[1..]),
        (Some(p), Some(n)) => p.eq_ignore_ascii_case(n) && glob_match(&pat[1..], &name[1..]),
        _ => false,
    }
}

impl FileSearch {
    pub fn new(spec: &str, dirs_only: bool) -> Option<Self> {
        let spec = spec.replace('\\', "/");
        let path = Path::new(&spec);
        let (dir, pat) = match (path.parent(), path.file_name()) {
            (Some(d), Some(f)) => (
                if d.as_os_str().is_empty() { PathBuf::from(".") } else { d.to_path_buf() },
                f.to_string_lossy().into_owned(),
            ),
            _ => return None,
        };
        let mut entries = Vec::new();
        for e in std::fs::read_dir(&dir).ok()?.flatten() {
            let Ok(meta) = e.metadata() else { continue };
            if meta.is_dir() != dirs_only {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name == "." || name == ".." || !glob_match(pat.as_bytes(), name.as_bytes()) {
                continue;
            }
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0.0, |d| d.as_secs_f64());
            entries.push((name, meta.len(), mtime));
        }
        if entries.is_empty() {
            return None;
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        Some(Self { entries, pos: 0 })
    }
}

impl UserData for FileSearch {
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_method("GetFileName", |_, this, ()| Ok(this.entries.get(this.pos).map(|e| e.0.clone())));
        m.add_method("GetFileSize", |_, this, ()| Ok(this.entries.get(this.pos).map_or(0, |e| e.1)));
        m.add_method("GetFileModifiedTime", |_, this, ()| Ok(this.entries.get(this.pos).map_or(0.0, |e| e.2)));
        m.add_method_mut("NextFile", |_, this, ()| {
            this.pos += 1;
            Ok(this.pos < this.entries.len())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::glob_match;

    #[test]
    fn globbing() {
        assert!(glob_match(b"*.xml", b"Build.XML"));
        assert!(glob_match(b"*", b"anything"));
        assert!(glob_match(b"a?c", b"abc"));
        assert!(!glob_match(b"*.xml", b"build.xmlx"));
    }
}
