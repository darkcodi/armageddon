//! `cargo xtask bundle [--release]` (macOS, plan §3.7): `target/<profile>/Armageddon.app`.
//!
//! - `Contents/MacOS/`: `armageddon`, `armageddond` and `armctl` side by side, so the daemon's
//!   peer check finds the app beside itself;
//! - `Contents/Info.plist`: the bundle id ([`crate::APP_ID`]), the workspace's version, the icon;
//! - `Contents/Resources/armageddon.icns`, from the committed PNGs;
//! - `Contents/PkgInfo`.
//!
//! Not signed yet. The launch agent comes with M2-service.

use std::fs;
use std::path::Path;

use crate::install::{BINARIES, put};
use crate::{icons, plist};

/// The bundle's name in the target folder.
pub const APP_DIR: &str = "Armageddon.app";
/// The oldest macOS the bundle says it runs on: rustc's default for aarch64-apple-darwin.
pub const MINIMUM_MACOS: &str = "11.0";

/// Builds the binaries and makes the bundle from them.
pub fn bundle(root: &Path, args: &[&str]) -> Result<(), String> {
    let release = match args {
        [] => false,
        ["--release"] => true,
        _ => return Err("usage: cargo xtask bundle [--release]".to_owned()),
    };
    if !cfg!(target_os = "macos") {
        return Err(
            "bundle builds the app for macOS, which needs a Mac: GPUI's macOS build script runs \
             only there"
                .to_owned(),
        );
    }
    let mut build = vec!["build", "--locked"];
    if release {
        build.push("--release");
    }
    for bin in BINARIES {
        build.extend(["--bin", bin]);
    }
    crate::cargo(&build)?;
    let profile = crate::target_dir(root).join(if release { "release" } else { "debug" });
    let app = profile.join(APP_DIR);
    bundle_into(root, &app, &profile, env!("CARGO_PKG_VERSION"))?;
    eprintln!("xtask: made {}", app.display());
    Ok(())
}

/// Makes the bundle at `app` (replacing one there) from the binaries in `bins`.
pub fn bundle_into(root: &Path, app: &Path, bins: &Path, version: &str) -> Result<(), String> {
    if app.exists() {
        fs::remove_dir_all(app).map_err(|e| format!("{}: {e}", app.display()))?;
    }
    let contents = app.join("Contents");
    for name in BINARIES {
        let from = bins.join(name);
        let bytes = fs::read(&from).map_err(|e| format!("{}: {e}", from.display()))?;
        put(&contents.join("MacOS").join(name), &bytes, 0o755)?;
    }
    put(
        &contents.join("Info.plist"),
        info_plist(version).as_bytes(),
        0o644,
    )?;
    put(
        &contents.join("Resources/armageddon.icns"),
        &icons::icns(root)?,
        0o644,
    )?;
    put(&contents.join("PkgInfo"), b"APPL????", 0o644)?;
    Ok(())
}

/// The bundle's `Info.plist`.
pub fn info_plist(version: &str) -> String {
    use plist::Value::{Bool, Text};
    plist::write(&[
        ("CFBundleIdentifier", Text(crate::APP_ID)),
        ("CFBundleName", Text("Armageddon")),
        ("CFBundleDisplayName", Text("Armageddon")),
        ("CFBundleExecutable", Text("armageddon")),
        ("CFBundleIconFile", Text("armageddon")),
        ("CFBundlePackageType", Text("APPL")),
        ("CFBundleInfoDictionaryVersion", Text("6.0")),
        ("CFBundleShortVersionString", Text(version)),
        ("CFBundleVersion", Text(version)),
        ("LSMinimumSystemVersion", Text(MINIMUM_MACOS)),
        (
            "LSApplicationCategoryType",
            Text("public.app-category.developer-tools"),
        ),
        ("LSUIElement", Bool(false)),
        ("NSHighResolutionCapable", Bool(true)),
        ("NSPrincipalClass", Text("NSApplication")),
    ])
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn the_bundle_holds_the_binaries_side_by_side_its_plist_and_its_icon() {
        let dir = tempfile::tempdir().unwrap();
        let bins = dir.path().join("release");
        fs::create_dir_all(&bins).unwrap();
        for name in BINARIES {
            fs::write(bins.join(name), name).unwrap();
        }
        let app = bins.join(APP_DIR);
        // Over an old bundle: what it held goes.
        fs::create_dir_all(app.join("Contents/Old")).unwrap();
        bundle_into(&crate::root(), &app, &bins, env!("CARGO_PKG_VERSION")).unwrap();

        let mut files: Vec<String> = Vec::new();
        let mut stack = vec![app.clone()];
        while let Some(at) = stack.pop() {
            for entry in fs::read_dir(&at).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    files.push(path.strip_prefix(&app).unwrap().display().to_string());
                }
            }
        }
        files.sort();
        assert_eq!(
            files,
            [
                "Contents/Info.plist",
                "Contents/MacOS/armageddon",
                "Contents/MacOS/armageddond",
                "Contents/MacOS/armctl",
                "Contents/PkgInfo",
                "Contents/Resources/armageddon.icns",
            ]
        );
        for name in BINARIES {
            let path = app.join("Contents/MacOS").join(name);
            assert_eq!(fs::read_to_string(&path).unwrap(), name);
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }
        assert_eq!(fs::read(app.join("Contents/PkgInfo")).unwrap(), b"APPL????");
        let icns = fs::read(app.join("Contents/Resources/armageddon.icns")).unwrap();
        assert_eq!(icons::icns_entries(&icns).unwrap().len(), 11);

        // Read back by a reader that isn't ours.
        let read = ::plist::Value::from_file(app.join("Contents/Info.plist")).unwrap();
        let dict = read.as_dictionary().unwrap();
        let text = |key: &str| {
            dict.get(key)
                .and_then(|v| v.as_string())
                .unwrap()
                .to_owned()
        };
        assert_eq!(text("CFBundleIdentifier"), crate::APP_ID);
        assert_eq!(text("CFBundleExecutable"), "armageddon");
        assert_eq!(text("CFBundleIconFile"), "armageddon");
        assert_eq!(text("CFBundleName"), "Armageddon");
        assert_eq!(text("CFBundlePackageType"), "APPL");
        assert_eq!(
            text("CFBundleShortVersionString"),
            env!("CARGO_PKG_VERSION")
        );
        assert_eq!(text("CFBundleVersion"), env!("CARGO_PKG_VERSION"));
        assert_eq!(text("LSMinimumSystemVersion"), MINIMUM_MACOS);
        // The same kind of app as the .desktop file's Categories=Development.
        assert_eq!(
            text("LSApplicationCategoryType"),
            "public.app-category.developer-tools"
        );
        assert_eq!(
            dict.get("LSUIElement").and_then(|v| v.as_boolean()),
            Some(false)
        );
        assert_eq!(
            dict.get("NSHighResolutionCapable")
                .and_then(|v| v.as_boolean()),
            Some(true)
        );
        assert_eq!(dict.len(), 14);
    }

    /// A value holding XML's own characters reads back as it was.
    #[test]
    fn plist_text_is_escaped() {
        let written = plist::write(&[("K", plist::Value::Text("a<b & \"c\" 'd' >e"))]);
        let read = ::plist::Value::from_reader_xml(written.as_bytes()).unwrap();
        assert_eq!(
            read.as_dictionary().unwrap().get("K").unwrap().as_string(),
            Some("a<b & \"c\" 'd' >e")
        );
    }
}
