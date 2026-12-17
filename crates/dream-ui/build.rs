#![forbid(unsafe_code)]

//! Injects the single repo-root `VERSION` file into `DREAM_RELEASE_VERSION` so
//! `dream --version`, `dream --update`, background update checks, and the About toast
//! all track one external version without requiring synchronized internal crate bumps.

use std::fs;
use std::path::Path;

fn main() {
    let version_path = Path::new("../../VERSION");
    println!("cargo:rerun-if-changed={}", version_path.display());

    let version = fs::read_to_string(version_path)
        .ok()
        .map(|s| s.trim().trim_start_matches('v').to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());

    println!("cargo:rustc-env=DREAM_RELEASE_VERSION={version}");
}
