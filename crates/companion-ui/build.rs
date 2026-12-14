#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=CARGO_FEATURE_DEV_DEBUG");
    println!("cargo:rerun-if-changed=../../ui/dist-dev/index.html");
    println!("cargo:rerun-if-changed=../../ui/dist/index.html");

    if env::var_os("CARGO_FEATURE_DEV_DEBUG").is_none() {
        return;
    }

    let manifest_dir = PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set by Cargo"),
    );
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR must be set by Cargo"));

    let dev_html = manifest_dir.join("../../ui/dist-dev/index.html");
    let release_html = manifest_dir.join("../../ui/dist/index.html");
    let dest = out_dir.join("embedded_ui.html");

    let source = if dev_html.is_file() {
        dev_html
    } else {
        println!(
            "cargo:warning=ui/dist-dev/index.html not found; falling back to ui/dist/index.html for dev-debug build"
        );
        release_html
    };

    fs::copy(&source, &dest).unwrap_or_else(|err| {
        panic!(
            "failed to copy {} to {}: {err}",
            source.display(),
            dest.display()
        )
    });
}
