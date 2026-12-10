//! modlab-embed — the one embedding walk of Modlab (ADR 0044 §3). An experiments crate's `build.rs` is
//!
//! ```ignore
//! fn main() {
//!     modlab_embed::embed(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("experiments"));
//! }
//! ```
//!
//! and its `lib.rs` does `include!(concat!(env!("OUT_DIR"), "/assets.rs"))`, which defines
//! `pub static ASSETS: &[(slug, relative path, bytes)]`, sorted, so the table is deterministic. Every file of every
//! `experiments/<slug>/` is embedded except dotfiles (and dot-dirs) and `*.rs` (backends are compiled, never
//! served) — the same rules `mod-modlab` applies when it serves a dev dir.

use std::fs;
use std::path::{Path, PathBuf};

/// Embed `experiments_dir` into `$OUT_DIR/assets.rs` and make Cargo rescan it: an added, edited or removed file
/// rebuilds the crate. Panics (= fails the build) when the dir is unreadable.
pub fn embed(experiments_dir: &Path) {
    println!("cargo:rerun-if-changed={}", experiments_dir.display());
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR is set in a build script")).join("assets.rs");
    fs::write(&out, render(experiments_dir)).unwrap_or_else(|e| panic!("write {}: {e}", out.display()));
}

/// The `(slug, relative path, file)` triples of `experiments_dir`, sorted by slug, then path.
pub fn files(experiments_dir: &Path) -> Vec<(String, String, PathBuf)> {
    let mut out = vec![];
    for (slug, dir) in entries(experiments_dir) {
        if dir.is_dir() {
            let mut files = vec![];
            walk(&dir, "", &mut files);
            out.extend(files.into_iter().map(|(rel, path)| (slug.clone(), rel, path)));
        }
    }
    out
}

/// The source text of `assets.rs` for `experiments_dir`.
pub fn render(experiments_dir: &Path) -> String {
    let mut src = String::from("pub static ASSETS: &[(&str, &str, &[u8])] = &[\n");
    for (slug, rel, path) in files(experiments_dir) {
        let abs = path.canonicalize().unwrap_or_else(|e| panic!("canonicalize {}: {e}", path.display()));
        src.push_str(&format!("    ({slug:?}, {rel:?}, include_bytes!({abs:?})),\n"));
    }
    src.push_str("];\n");
    src
}

/// The non-dot entries of `dir`, sorted by name.
fn entries(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|e| {
            let e = e.unwrap_or_else(|e| panic!("read {}: {e}", dir.display()));
            (e.file_name().into_string().expect("experiment file names are UTF-8"), e.path())
        })
        .filter(|(name, _)| !name.starts_with('.'))
        .collect();
    v.sort();
    v
}

fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf)>) {
    for (name, path) in entries(dir) {
        let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        if path.is_dir() {
            walk(&path, &r, out);
        } else if !name.ends_with(".rs") {
            out.push((r, path));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_dotfiles_and_rust_and_sorts() {
        let d = std::env::temp_dir().join(format!("modlab-embed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        for (p, body) in [
            ("zeta/main.js", "z"),
            ("alpha/sub/b.css", "b"),
            ("alpha/a.html", "a"),
            ("alpha/server.rs", "no"),
            ("alpha/sub/x.rs", "no"),
            ("alpha/.secret", "no"),
            ("alpha/.git/config", "no"),
            (".hidden/main.js", "no"),
        ] {
            let f = d.join(p);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, body).unwrap();
        }
        fs::write(d.join("stray.txt"), "not an experiment").unwrap();
        let got: Vec<(String, String)> = files(&d).into_iter().map(|(s, r, _)| (s, r)).collect();
        let want = [("alpha", "a.html"), ("alpha", "sub/b.css"), ("zeta", "main.js")];
        assert_eq!(got, want.map(|(s, r)| (s.to_string(), r.to_string())));
        let src = render(&d);
        assert!(src.starts_with("pub static ASSETS: &[(&str, &str, &[u8])] = &[\n") && src.ends_with("];\n"));
        assert_eq!(src.lines().count(), 5, "{src}");
        assert_eq!(src, render(&d), "deterministic");
        let _ = fs::remove_dir_all(&d);
    }
}
