//! Read-only local bridges emit one UTF-8 JSON array of deliveries on stdout.
//! A custom executable runs as the current user and must be explicitly trusted.
use super::*;
use std::process::Command as Process;
pub(super) fn scan(c: &Connection, at: Time, cancel: &AtomicBool) -> Result<Scan, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled".into());
    }
    let window = c.scan_windows(at).first().ok_or("Missing scan window")?.1;
    let mut report = Coverage {
        scope: c.name.clone(),
        at,
        window: Some(window),
        ..Default::default()
    };
    let mut deliveries = match run(c, window, cancel) {
        Ok(rows) if rows.len() <= 1000 => rows,
        Ok(_) => {
            report.error = Some("Too many deliveries in one scan".into());
            vec![]
        }
        Err(e) if e == TOO_LARGE => {
            report.error = Some(e);
            vec![]
        }
        Err(e) => return Err(e),
    };
    report.partial = report.error.is_some();
    report.count = deliveries.len();
    for d in &mut deliveries {
        if d.key.is_empty()
            || d.key.len() > 512
            || d.title.trim().is_empty()
            || d.title.len() > 1024
            || d.body.len() > 32768
        {
            return Err("Invalid delivery key, title or body".into());
        }
        d.scope = c.name.clone();
        d.target = serde_json::Value::Null;
        if d.at <= 0 {
            d.at = now();
        }
        if !url::Url::parse(&d.url).is_ok_and(|u| {
            u.scheme() == "https" && u.username().is_empty() && u.password().is_none()
        }) {
            d.url.clear();
        }
    }
    Ok(Scan {
        account: "Local".into(),
        coverage: vec![report],
        deliveries,
    })
}

const TOO_LARGE: &str = "Custom scan exceeded 2 MiB";

fn run(
    c: &Connection,
    window: crate::scans::Window,
    cancel: &AtomicBool,
) -> Result<Vec<Delivery>, String> {
    let work = tempfile::tempdir().map_err(|e| e.to_string())?;
    let mut cmd = Process::new(&c.address);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("ARMAGEDDON_SINCE", window.from.to_string())
        .env("ARMAGEDDON_UNTIL", window.to.to_string())
        .current_dir(work.path());
    let mut data = Vec::new();
    // Check the cap in the consumer to distinguish an oversized response
    // from an executable failure without trusting the program's output.
    crate::runtime::pump(
        &mut cmd,
        &[],
        cancel,
        Duration::from_secs(30),
        usize::MAX,
        |chunk| {
            if data.len() + chunk.len() > 2 * 1024 * 1024 {
                return Err(TOO_LARGE.into());
            }
            data.extend_from_slice(chunk);
            Ok(())
        },
    )
    .map_err(|e| {
        if e == TOO_LARGE {
            e
        } else {
            "Custom scan failed, timed out or was stopped".into()
        }
    })?;
    serde_json::from_slice(&data).map_err(|_| "Expected a JSON array of deliveries".into())
}
