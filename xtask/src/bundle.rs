use super::*;

const APP: &str = "Armageddon.app";

pub fn bundle(binary: &Path, identity: &str) -> Result<PathBuf> {
    let dir = binary.parent().ok_or("Missing Cargo output directory")?;
    let app = dir.join(APP);
    let staging = tempfile::tempdir_in(dir)?;
    let staged = staging.path().join(APP);
    assemble(binary, &staged)?;
    codesign(&staged, identity, None)?;
    replace(staging, &app)?;
    Ok(app)
}

pub fn sign_binary(binary: &Path, identity: &str) -> Result<()> {
    codesign(binary, identity, Some(APP_ID))
}

fn codesign_args<'a>(
    target: &'a Path,
    identity: &'a str,
    identifier: Option<&'a str>,
) -> Vec<&'a OsStr> {
    let mut args = vec![
        OsStr::new("--force"),
        OsStr::new("--sign"),
        OsStr::new(identity),
    ];
    if let Some(id) = identifier {
        args.push(OsStr::new("--identifier"));
        args.push(OsStr::new(id));
    }
    args.push(target.as_os_str());
    args
}

fn codesign(target: &Path, identity: &str, identifier: Option<&str>) -> Result<()> {
    let status = Command::new("/usr/bin/codesign")
        .args(codesign_args(target, identity, identifier))
        .status()?;
    if !status.success() {
        return Err(format!("codesign failed ({status})").into());
    }
    Ok(())
}

// Replace the entire bundle so files from older releases cannot linger.
fn replace(staging: tempfile::TempDir, app: &Path) -> Result<()> {
    let staged = staging.path().join(APP);
    if app.is_symlink() {
        return Err(format!("Refusing to replace symlink {}", app.display()).into());
    }
    if !app.try_exists()? {
        return Ok(fs::rename(staged, app)?);
    }
    if !app.join("Contents/MacOS/armageddon").is_file() {
        return Err(format!("{} is not an Armageddon bundle", app.display()).into());
    }
    let backup = staged.with_file_name("previous.app");
    fs::rename(app, &backup)?;
    if let Err(e) = fs::rename(staged, app) {
        if fs::rename(&backup, app).is_err() {
            let _ = staging.keep();
            return Err(format!(
                "Bundle replacement failed ({e}). Previous bundle saved at {}",
                backup.display()
            )
            .into());
        }
        return Err(e.into());
    }
    Ok(())
}

fn assemble(binary: &Path, app: &Path) -> Result<()> {
    let contents = app.join("Contents");
    let plist = format!(
        include_str!("Info.plist.in"),
        id = APP_ID,
        version = env!("CARGO_PKG_VERSION")
    );
    put(
        &contents.join("MacOS/armageddon"),
        fs::File::open(binary)?,
        0o755,
    )?;
    put(&contents.join("Info.plist"), plist.as_bytes(), 0o644)?;
    put(&contents.join("PkgInfo"), &b"APPL????"[..], 0o644)?;
    put(
        &contents.join("Resources/armageddon.icns"),
        icns()?.as_slice(),
        0o644,
    )
}

// Standard and Retina entries, each containing a complete PNG. Both the
// container and entry lengths include their eight-byte headers.
fn icns() -> Result<Vec<u8>> {
    let mut bytes = b"icns\0\0\0\0".to_vec();
    for (kind, size) in [
        (b"icp4", 16),
        (b"icp5", 32),
        (b"icp6", 64),
        (b"ic07", 128),
        (b"ic08", 256),
        (b"ic09", 512),
        (b"ic10", 1024),
        (b"ic11", 32),
        (b"ic12", 64),
        (b"ic13", 256),
        (b"ic14", 512),
    ] {
        let png = fs::read(assets().join(format!("icon/{size}.png")))?;
        bytes.extend_from_slice(kind);
        bytes.extend_from_slice(&u32::try_from(8 + png.len())?.to_be_bytes());
        bytes.extend_from_slice(&png);
    }
    let length = u32::try_from(bytes.len())?;
    bytes[4..8].copy_from_slice(&length.to_be_bytes());
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_replaces_stale_files_and_contains_only_the_desktop_binary() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join(APP);
        let contents = app.join("Contents");
        let binary = dir.path().join("armageddon");
        fs::write(&binary, "app").unwrap();
        for _ in 0..2 {
            let staged = tempfile::tempdir_in(dir.path()).unwrap();
            assemble(&binary, &staged.path().join(APP)).unwrap();
            replace(staged, &app).unwrap();
            assert_eq!(fs::read_dir(contents.join("MacOS")).unwrap().count(), 1);
            let exe = contents.join("MacOS/armageddon");
            assert_eq!(fs::read_to_string(&exe).unwrap(), "app");
            assert_eq!(
                fs::metadata(exe).unwrap().permissions().mode() & 0o777,
                0o755
            );
            fs::write(contents.join("MacOS/armageddond"), "obsolete").unwrap();
        }
        let plist = fs::read_to_string(contents.join("Info.plist")).unwrap();
        for (key, value) in [
            ("CFBundleIdentifier", APP_ID),
            ("CFBundleExecutable", "armageddon"),
            ("CFBundleShortVersionString", env!("CARGO_PKG_VERSION")),
            ("CFBundleVersion", env!("CARGO_PKG_VERSION")),
            ("CFBundleIconFile", "armageddon.icns"),
        ] {
            assert!(plist.contains(&format!("<key>{key}</key><string>{value}</string>")));
        }
        assert_eq!(fs::read(contents.join("PkgInfo")).unwrap(), b"APPL????");
        let bytes = fs::read(contents.join("Resources/armageddon.icns")).unwrap();
        let size = |data: &[u8]| u32::from_be_bytes(data[4..8].try_into().unwrap()) as usize;
        assert_eq!(&bytes[..4], b"icns");
        assert_eq!(size(&bytes), bytes.len());
        let mut entries = &bytes[8..];
        for px in [16, 32, 64, 128, 256, 512, 1024, 32, 64, 256, 512] {
            let (icon, rest) = entries.split_at(size(entries));
            assert_eq!(
                &icon[8..],
                fs::read(assets().join(format!("icon/{px}.png"))).unwrap()
            );
            entries = rest;
        }
        assert!(entries.is_empty());
    }

    #[test]
    fn failed_replacement_preserves_the_previous_app() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join(APP);
        let exe = app.join("Contents/MacOS/armageddon");
        put(&exe, &b"original"[..], 0o755).unwrap();
        let empty = tempfile::tempdir_in(dir.path()).unwrap();
        assert!(replace(empty, &app).is_err());
        assert_eq!(fs::read(exe).unwrap(), b"original");
    }

    #[test]
    fn codesign_args_include_identity_and_optional_identifier() {
        let app = Path::new("/tmp/Armageddon.app");
        assert_eq!(
            codesign_args(app, "-", None),
            ["--force", "--sign", "-", "/tmp/Armageddon.app"]
        );
        assert_eq!(
            codesign_args(app, "Armageddon Dev", None),
            ["--force", "--sign", "Armageddon Dev", "/tmp/Armageddon.app"]
        );
        let bin = Path::new("/tmp/armageddon");
        assert_eq!(
            codesign_args(bin, "Armageddon Dev", Some(APP_ID)),
            [
                "--force",
                "--sign",
                "Armageddon Dev",
                "--identifier",
                APP_ID,
                "/tmp/armageddon",
            ]
        );
    }
}
