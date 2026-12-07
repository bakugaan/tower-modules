//! Experiment files: the app's embedded table (its experiments crate's `build.rs`, via `modlab-embed`), or — dev
//! loop only — an `experiments/` dir on disk (`<PREFIX>_MODLAB_DIR`, read on every request, never set in a live
//! unit). Both sources answer the same questions (which experiments exist, which files they have, a file's bytes)
//! and refuse the same paths.

use crate::Experiments;
use crate::manifest::{self, Manifest};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::path::PathBuf;

/// Env var of the dev loop for env prefix `prefix`: path to an `experiments/` dir served from disk instead of the
/// embedded table (`TW_MODLAB_DIR`, `ZWERK_MODLAB_DIR`).
pub fn dev_env(prefix: &str) -> String {
    format!("{prefix}_MODLAB_DIR")
}

/// Where one app's experiment files come from: its embedded table, or a dev dir on disk. Backends are always the
/// compiled ones of `exp`.
#[derive(Clone)]
pub struct Source {
    exp: &'static Experiments,
    dir: Option<PathBuf>,
}

/// One experiment as `/experiments` lists it.
#[derive(Serialize, Clone, Debug)]
pub struct Experiment {
    #[serde(flatten)]
    pub manifest: Manifest,
    pub has_backend: bool,
    /// Asset path of the tile icon (`icon.svg` before `icon.png`), None = monogram.
    pub icon: Option<&'static str>,
    pub html: bool,
    pub css: bool,
    pub js: bool,
}

/// Every experiment that validates, newest `created` first (then slug), plus one error line per folder that does not.
#[derive(Serialize, Clone, Debug, Default)]
pub struct Listing {
    pub experiments: Vec<Experiment>,
    pub errors: Vec<String>,
}

impl Listing {
    pub fn get(&self, slug: &str) -> Option<&Experiment> {
        self.experiments.iter().find(|e| e.manifest.slug == slug)
    }
}

/// A path segment a request may name: `^[A-Za-z0-9._-]+$`, no leading dot (so no `.`, `..`, dotfiles).
fn valid_segment(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('.') && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// A relative asset path: valid segments joined by `/`, never a Rust file (backends are compiled, not served).
pub fn valid_path(p: &str) -> bool {
    !p.ends_with(".rs") && p.split('/').all(valid_segment)
}

/// Content type by extension; unknown → `application/octet-stream` (never sniffed: the kernel sends nosniff).
pub fn content_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("html") => "text/html; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("txt" | "md" | "toml") => "text/plain; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    }
}

/// Strong ETag: quoted sha256 hex of the bytes.
pub fn etag(bytes: &[u8]) -> String {
    let d = Sha256::digest(bytes);
    let mut s = String::with_capacity(66);
    s.push('"');
    for b in d {
        s.push_str(&format!("{b:02x}"));
    }
    s.push('"');
    s
}

impl Source {
    /// The embedded table of `exp`.
    pub fn embedded(exp: &'static Experiments) -> Source {
        Source { exp, dir: None }
    }

    /// The static files from `dir` (dev loop), the backends of `exp`.
    pub fn dir(exp: &'static Experiments, dir: PathBuf) -> Source {
        Source { exp, dir: Some(dir) }
    }

    /// The env var `dev_env` set (see [`dev_env`]) → that dir, else the embedded table.
    pub fn from_env(exp: &'static Experiments, dev_env: &str) -> Source {
        match std::env::var_os(dev_env) {
            Some(p) if !p.is_empty() => Source::dir(exp, PathBuf::from(p)),
            _ => Source::embedded(exp),
        }
    }

    pub fn is_dev(&self) -> bool {
        self.dir.is_some()
    }

    /// Experiment folder names, sorted (not yet validated as slugs).
    fn slugs(&self) -> Vec<String> {
        match &self.dir {
            None => {
                let mut v: Vec<String> = self.exp.assets.iter().map(|a| a.0.to_string()).collect();
                v.dedup();
                v
            }
            Some(d) => {
                let mut v: Vec<String> = std::fs::read_dir(d)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(|e| e.path().is_dir())
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|n| !n.starts_with('.'))
                    .collect();
                v.sort();
                v
            }
        }
    }

    /// One file of one experiment; None for an unknown slug/file or a refused path.
    pub fn file(&self, slug: &str, path: &str) -> Option<Cow<'static, [u8]>> {
        if !valid_segment(slug) || !valid_path(path) {
            return None;
        }
        match &self.dir {
            None => self.exp.assets.iter().find(|a| a.0 == slug && a.1 == path).map(|a| Cow::Borrowed(a.2)),
            Some(d) => {
                let p = d.join(slug).join(path);
                // segments are checked above; a symlink inside the dir must still not lead out of it
                let (root, real) = (d.canonicalize().ok()?, p.canonicalize().ok()?);
                if !real.starts_with(&root) || !real.is_file() {
                    return None;
                }
                std::fs::read(real).ok().map(Cow::Owned)
            }
        }
    }

    fn has(&self, slug: &str, path: &str) -> bool {
        match &self.dir {
            None => self.exp.assets.iter().any(|a| a.0 == slug && a.1 == path),
            Some(d) => d.join(slug).join(path).is_file(),
        }
    }

    /// Read and validate every experiment.
    pub fn list(&self) -> Listing {
        let mut l = Listing::default();
        for slug in self.slugs() {
            match self.experiment(&slug) {
                Ok(e) => l.experiments.push(e),
                Err(e) => l.errors.push(format!("{e:#}")),
            }
        }
        l.experiments.sort_by(|a, b| b.manifest.created.cmp(&a.manifest.created).then_with(|| a.manifest.slug.cmp(&b.manifest.slug)));
        l
    }

    fn experiment(&self, slug: &str) -> anyhow::Result<Experiment> {
        if !manifest::valid_slug(slug) {
            anyhow::bail!("experiment {slug}: slug must match ^[a-z][a-z0-9-]{{1,40}}$ (the folder name)");
        }
        let toml = self.file(slug, "experiment.toml").ok_or_else(|| anyhow::anyhow!("experiment {slug}: experiment.toml missing"))?;
        let manifest = manifest::parse(slug, std::str::from_utf8(&toml).map_err(|_| anyhow::anyhow!("experiment {slug}: experiment.toml is not UTF-8"))?)?;
        let (html, css, js) = (self.has(slug, "index.html"), self.has(slug, "style.css"), self.has(slug, "main.js"));
        if !html && !js {
            anyhow::bail!("experiment {slug}: index.html or main.js required");
        }
        let icon = ["icon.svg", "icon.png"].into_iter().find(|i| self.has(slug, i));
        Ok(Experiment { manifest, has_backend: self.exp.has_backend(slug), icon, html, css, js })
    }
}
