//! Policy checks on the exact web request before review and dispatch.
//! Claude Code owns the actual web connection and content processing.
use std::{
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use url::{Host, Url};
pub(super) const PROVIDER: &str = "claude-code";
pub(super) const CHANGED: &str = "Web provider changed. Request a new review.";
pub(super) fn obsolete(p: &crate::domain::Proposal) -> bool {
    matches!(&p.change, crate::domain::Change::Tool(key) if matches!(key.as_str(), "WebFetch" | "WebSearch"))
        && p.payload != PROVIDER
}

const PUBLIC: &str =
    "Use a canonical public HTTPS URL on port 443 without credentials or fragments.";
const NETWORK: &str = "Could not complete the public HTTPS request.";
// Conservative subset of public unicast. Exclude special-use assignments,
// transition mechanisms, documentation space and the Azure platform address.
fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => !matches!(
            v.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 168, ..]
                | [192, 0, 0 | 2, _]
                | [192, 31, 196, _]
                | [192, 52, 193, _]
                | [192, 88, 99, _]
                | [192, 175, 48, _]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
                | [168, 63, 129, 16]
        ),
        IpAddr::V6(v) => {
            let [a, b, c, ..] = v.segments();
            (0x2000..=0x3fff).contains(&a)
                && !matches!(
                    (a, b, c),
                    (0x2001, 0..=0x1ff | 0xdb8, _)
                        | (0x2002, _, _)
                        | (0x2620, 0x4f, 0x8000)
                        | (0x3fff, 0..=0xfff, _)
                )
        }
    }
}

fn fetch_url(body: &str) -> Result<Url, String> {
    let url = Url::parse(body).map_err(|_| PUBLIC)?;
    if body.len() > 4096
        || !body.is_ascii()
        || (url.as_str() != body && url.as_str() != format!("{body}/"))
        || url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.query_pairs().any(|(k, _)| {
            matches!(
                k.to_ascii_lowercase().as_str(),
                "key"
                    | "api_key"
                    | "apikey"
                    | "token"
                    | "access_token"
                    | "authorization"
                    | "password"
                    | "signature"
                    | "x-amz-signature"
            )
        })
    {
        return Err(PUBLIC.into());
    }
    let ok = match url.host().ok_or(PUBLIC)? {
        Host::Domain(name) => {
            name.contains('.')
                && name.len() <= 253
                && name.split('.').all(|label| {
                    !label.is_empty()
                        && label.len() <= 63
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
                && !matches!(
                    name.rsplit('.').next(),
                    Some(
                        "localhost"
                            | "local"
                            | "localdomain"
                            | "home"
                            | "internal"
                            | "arpa"
                            | "onion"
                            | "invalid"
                            | "test"
                            | "example"
                            | "lan"
                            | "private"
                    )
                )
        }
        Host::Ipv4(v) => public(v.into()),
        Host::Ipv6(v) => public(v.into()),
    };
    if !ok {
        return Err(PUBLIC.into());
    }
    Ok(url)
}

fn invisible(c: char) -> bool {
    c.is_control()
        || matches!(c,'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'|'\u{feff}')
}

pub(super) fn validate(kind: &str, body: &str) -> Result<(), String> {
    if body.chars().any(invisible) {
        return Err("Remove hidden characters from the web request.".into());
    }
    match kind {
        "WebFetch" => fetch_url(body).map(|_| ()),
        "WebSearch"
            if !body.trim().is_empty()
                && body.chars().count() <= 400
                && body.split_whitespace().count() <= 50 =>
        {
            Ok(())
        }
        "WebSearch" => Err("Use 1–400 characters and at most 50 words for WebSearch.".into()),
        _ => Err("Unsupported web tool.".into()),
    }
}

fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        Err("Web request cancelled.".into())
    } else {
        Ok(())
    }
}

fn checked(addrs: Vec<SocketAddr>) -> Result<Vec<SocketAddr>, String> {
    if addrs.is_empty() || addrs.iter().any(|a| a.port() != 443 || !public(a.ip())) {
        return Err(PUBLIC.into());
    }
    Ok(addrs)
}

// Reject mixed or private DNS answers before handing off the approved URL.
// Claude Code performs its own resolution when connecting.
fn addresses(url: &Url, cancel: &AtomicBool) -> Result<Vec<SocketAddr>, String> {
    let hostname = match url.host().ok_or(PUBLIC)? {
        Host::Ipv4(ip) => return checked(vec![SocketAddr::new(ip.into(), 443)]),
        Host::Ipv6(ip) => return checked(vec![SocketAddr::new(ip.into(), 443)]),
        Host::Domain(name) => format!("{name}."),
    };
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .spawn(move || {
            let result = (hostname.as_str(), 443)
                .to_socket_addrs()
                .map(|iter| iter.collect());
            let _ = tx.send(result);
        })
        .map_err(|_| NETWORK)?;
    let start = Instant::now();
    loop {
        check(cancel)?;
        if start.elapsed() >= Duration::from_secs(4) {
            return Err("DNS lookup timed out.".into());
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(Ok(addrs)) => return checked(addrs),
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            _ => return Err(NETWORK.into()),
        }
    }
}

pub(super) fn preflight(kind: &str, body: &str, cancel: &AtomicBool) -> Result<(), String> {
    check(cancel)?;
    validate(kind, body)?;
    if kind == "WebFetch" {
        addresses(&fetch_url(body)?, cancel)?;
    }
    Ok(())
}

pub(super) fn content(text: &str) -> Result<String, String> {
    let mut text = text.to_owned();
    text.retain(|c| !invisible(c) || matches!(c, '\n' | '\t'));
    if text.trim().is_empty() {
        return Err("No readable text returned.".into());
    }
    if text.len() > 16000 {
        text.truncate(text.floor_char_boundary(16000));
        text.push_str("… [truncated]");
    }
    Ok(format!("Untrusted web content\n{text}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blocks_aliases_private_networks_and_ambiguous_destinations() {
        for input in [
            "http://example.org",
            "https://guest:password@example.org",
            "https://example.org:8443/",
            "https://example.org/?%61pi_key=secret",
            "https://example.org/#fragment",
            "https://example.org/../admin",
            "https://example.org\\@internal/",
            "https://127.1",
            "https://0x7f000001",
            "https://2130706433",
            "https://127.0.0.1",
            "https://0.0.0.0",
            "https://10.10.10.10",
            "https://172.30.0.1",
            "https://100.64.0.1",
            "https://192.168.0.1",
            "https://169.254.169.254",
            "https://168.63.129.16/",
            "https://198.18.0.1",
            "https://203.0.113.1",
            "https://localhost",
            "https://a.local",
            "https://[::1]",
            "https://[::ffff:7f00:1]",
            "https://[64:ff9b::a00:1]",
            "https://[fe80::1]",
            "https://[2001:db8::1]",
            "https://[2002:7f00:1::]",
            "https://[3fff::1]",
            "https://[fc00::1]",
        ] {
            assert!(fetch_url(input).is_err(), "{input}");
        }
        for url in [
            "https://example.org",
            "https://example.org/path?q=hello%20world",
            "https://1.1.1.1/",
            "https://[2606:4700:4700::1111]/",
        ] {
            assert!(fetch_url(url).is_ok(), "{url}");
        }
    }

    #[test]
    fn mixed_dns_results_fail_closed_and_cancellation_precedes_lookup() {
        let good = "1.1.1.1:443".parse().unwrap();
        assert!(checked(vec![]).is_err());
        assert!(checked(vec![good, "[::1]:443".parse().unwrap()]).is_err());
        assert!(checked(vec![good, "192.168.10.2:443".parse().unwrap()]).is_err());
        assert!(checked(vec![good]).is_ok());
        assert!(
            preflight("WebFetch", "https://example.org", &AtomicBool::new(true))
                .unwrap_err()
                .contains("cancelled")
        );
    }

    #[test]
    fn approved_search_uses_plain_text_and_bounds_untrusted_output() {
        assert!(validate("WebSearch", "Rust tests").is_ok());
        assert!(validate("WebSearch", "text\u{202e}hidden").is_err());
        assert!(validate("WebSearch", &"x".repeat(401)).is_err());
        assert!(content("").is_err());
        let text = content(&format!("ok\u{202e}{}", "é".repeat(12000))).unwrap();
        assert!(text.starts_with("Untrusted web content\noké"));
        assert!(text.ends_with("[truncated]") && text.len() < 16100);
    }
}
