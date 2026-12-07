//! The test fixture `tests/fixtures/experiments/` (a copy of the starter experiment) embedded the way an app's
//! experiments crate embeds its own folder; `src/lib.rs` includes it under `#[cfg(test)]` only.

fn main() {
    modlab_embed::embed(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/experiments"));
}
