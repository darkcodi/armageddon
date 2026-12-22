use super::*;

const SIZES: [u32; 7] = [16, 32, 48, 64, 128, 256, 512];

pub fn install(binary: &Path, prefix: &Path) -> Result<()> {
    let program = prefix.join("bin/armageddon");
    let entry = desktop_entry(&program)?;
    let icons = prefix.join("share/icons/hicolor");
    put(&program, fs::File::open(binary)?, 0o755)?;
    for size in SIZES {
        let png = assets().join(format!("icon/{size}.png"));
        let path = icons.join(format!("{size}x{size}/apps/{APP_ID}.png"));
        put(&path, fs::File::open(png)?, 0o644)?;
    }
    let path = prefix.join(format!("share/applications/{APP_ID}.desktop"));
    put(&path, entry.as_bytes(), 0o644)
}

fn desktop_entry(program: &Path) -> Result<String> {
    let program = program.to_str().ok_or("The install path must be UTF-8")?;
    if program.chars().any(char::is_control) {
        return Err("The install path contains control characters".into());
    }
    let template = fs::read_to_string(assets().join(format!("{APP_ID}.desktop")))?;
    let (before, after) = template
        .split_once("\nExec=armageddon\n")
        .ok_or("Missing Exec line in the desktop entry")?;
    // GLib checks the executable before expanding %% and desktop executable
    // names cannot contain '='. In those paths pass the directory as data.
    let exec = if program.contains(['%', '=']) {
        let (dir, _) = program.rsplit_once('/').ok_or("Missing bin directory")?;
        format!("/usr/bin/env -C {} ./armageddon", quoted(dir))
    } else {
        quoted(program)
    };
    let try_exec = program.replace('\\', "\\\\");
    Ok(format!(
        "{before}\nExec={exec}\nTryExec={try_exec}\n{after}"
    ))
}

// Exec parses field codes and quoting after the desktop file's own escapes.
fn quoted(program: &str) -> String {
    let mut exec = String::new();
    for c in program.chars() {
        match c {
            '%' => exec.push('%'),
            '"' | '`' | '$' | '\\' => exec.push('\\'),
            _ => {}
        }
        exec.push(c);
    }
    format!("\"{}\"", exec.replace('\\', "\\\\"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_replaces_the_binary_and_reuses_the_desktop_assets() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("binary");
        let prefix = dir.path().join("app dir");
        let program = prefix.join("bin/armageddon");
        for version in ["old", "new"] {
            fs::write(&binary, version).unwrap();
            install(&binary, &prefix).unwrap();
            assert_eq!(fs::read_to_string(&program).unwrap(), version);
        }
        assert_eq!(
            fs::metadata(&program).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(fs::read_dir(prefix.join("bin")).unwrap().count(), 1);
        let entry = fs::read_to_string(prefix.join(format!("share/applications/{APP_ID}.desktop")))
            .unwrap();
        assert!(entry.contains(&format!("\nExec=\"{}\"\n", program.display())));
        assert!(entry.contains(&format!("\nIcon={APP_ID}\n")));
        for size in SIZES {
            let icon = prefix.join(format!(
                "share/icons/hicolor/{size}x{size}/apps/{APP_ID}.png"
            ));
            assert_eq!(
                fs::read(icon).unwrap(),
                fs::read(assets().join(format!("icon/{size}.png"))).unwrap()
            );
        }
        assert!(desktop_entry(Path::new("/invalid\npath/armageddon")).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn desktop_launcher_handles_literal_field_codes_and_shell_characters() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path().join("100% = $HOME & 'quoted'");
        let binary = dir.path().join("stub");
        fs::write(&binary, "#!/bin/sh\necho launched\n").unwrap();
        install(&binary, &prefix).unwrap();
        let entry = prefix.join(format!("share/applications/{APP_ID}.desktop"));
        let output = Command::new("gio").arg("launch").arg(entry).output();
        if let Err(e) = &output
            && e.kind() == io::ErrorKind::NotFound
        {
            return;
        }
        let output = output.unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"launched\n");
    }
}
