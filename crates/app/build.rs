//! Embeds our custom icons from their one folder, docs/design/mock/src/icons, so the app and the
//! mock draw the same files and a new SVG there needs no code change.
//!
//! Writes `$OUT_DIR/custom_icons.rs`: a slice of `("icons/<name>.svg", include_bytes!(…))`.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::{env, fs, io};

fn main() -> io::Result<()> {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").ok_or_else(missing)?);
    let out = PathBuf::from(env::var_os("OUT_DIR").ok_or_else(missing)?);
    let icons = manifest.join("../../docs/design/mock/src/icons");
    println!("cargo::rerun-if-changed={}", icons.display());

    let mut names: Vec<String> = fs::read_dir(&icons)?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.ends_with(".svg"))
        .collect();
    names.sort();

    let mut code = String::from("&[\n");
    for name in &names {
        let path = fs::canonicalize(icons.join(name))?;
        // `{:?}` gives a Rust string literal with any escaping the path needs.
        let _ = writeln!(
            code,
            "    (\"icons/{name}\", include_bytes!({:?}) as &[u8]),",
            path.display().to_string()
        );
    }
    code.push(']');
    fs::write(out.join("custom_icons.rs"), code)
}

fn missing() -> io::Error {
    io::Error::other("cargo sets CARGO_MANIFEST_DIR and OUT_DIR for build scripts")
}
