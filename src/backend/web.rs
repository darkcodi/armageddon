//! One reviewed public URL or Brave query. No browsing session, credentials
//! from the browser, automatic navigation, scripts or subresource requests.
use reqwest::{
    blocking::{Client, RequestBuilder},
    header::{CONTENT_TYPE, HeaderValue},
};
use std::{
    io::Read,
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use url::{Host, Url};
use zeroize::Zeroizing;

const SEARCH: &str = "https://api.search.brave.com/res/v1/web/search";
const PUBLIC: &str =
    "Use a canonical public HTTPS URL on port 443 without credentials or fragments.";
const NETWORK: &str = "Could not complete the public HTTPS request.";
const MISSING: &str = "Launch Armageddon with BRAVE_SEARCH_API_KEY set to enable WebSearch.";
const MAX: usize = 512 * 1024;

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
    if body.chars().any(invisible)
        || std::env::var("BRAVE_SEARCH_API_KEY")
            .ok()
            .map(Zeroizing::new)
            .is_some_and(|key| !key.is_empty() && body.contains(key.as_str()))
    {
        return Err("Remove hidden characters and credentials from the web request.".into());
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

// Resolve exactly once, without local search suffixes. A blocked platform DNS
// lookup can finish independently but has no access to the HTTP client or key.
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

fn request(
    client: &Client,
    url: Url,
    body: &str,
    key: Option<&str>,
) -> Result<RequestBuilder, String> {
    if let Some(k) = key {
        if url.as_str() != SEARCH || k.trim().is_empty() {
            return Err(MISSING.into());
        }
        let mut token = HeaderValue::from_str(k).map_err(|_| MISSING)?;
        token.set_sensitive(true);
        Ok(client
            .get(url)
            .query(&[("q", body), ("count", "5"), ("text_decorations", "false")])
            .header("accept", "application/json")
            .header("X-Subscription-Token", token))
    } else {
        Ok(client.get(url).header(
            "accept",
            "text/html, text/plain, text/markdown, application/json",
        ))
    }
}

pub(super) fn run(kind: &str, body: &str, cancel: &AtomicBool) -> Result<String, String> {
    check(cancel)?;
    validate(kind, body)?;
    let (url, key) = if kind == "WebSearch" {
        let key = Zeroizing::new(std::env::var("BRAVE_SEARCH_API_KEY").map_err(|_| MISSING)?);
        if key.trim().is_empty() {
            return Err(MISSING.into());
        }
        (Url::parse(SEARCH).map_err(|_| NETWORK)?, Some(key))
    } else {
        (fetch_url(body)?, None)
    };
    let addrs = addresses(&url, cancel)?;
    let client = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .resolve_to_addrs(url.host_str().ok_or(PUBLIC)?, &addrs)
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(12))
        .user_agent(concat!("Armageddon/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| NETWORK)?;
    let key = key.as_ref().map(|k| k.as_str());
    let req = request(&client, url, body, key)?;
    check(cancel)?;
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut response = req.send().map_err(|_| NETWORK)?;
    if response.status().is_redirection() {
        return Err("Redirect blocked. Review the destination separately.".into());
    }
    if !response.status().is_success() {
        return Err(format!(
            "Web request failed with HTTP {}.",
            response.status().as_u16()
        ));
    }
    if !response
        .remote_addr()
        .is_some_and(|addr| addrs.contains(&addr))
    {
        return Err(PUBLIC.into());
    }
    let mime = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let mut bytes = Vec::new();
    let mut buf = [0; 8192];
    loop {
        check(cancel)?;
        if Instant::now() >= deadline {
            return Err("Web request timed out.".into());
        }
        let count = response.read(&mut buf).map_err(|_| NETWORK)?;
        if count == 0 {
            break;
        }
        if bytes.len() + count > MAX {
            return Err("Response exceeds 512 KiB.".into());
        }
        bytes.extend_from_slice(&buf[..count]);
    }
    check(cancel)?;
    render(&mime, &bytes, key)
}

fn render(mime: &str, bytes: &[u8], key: Option<&str>) -> Result<String, String> {
    let raw = std::str::from_utf8(bytes).map_err(|_| "Only UTF-8 text is supported.")?;
    let mut text = if let Some(secret) = key {
        let data: serde_json::Value = serde_json::from_str(raw).map_err(|_| NETWORK)?;
        let results = data["web"]["results"].as_array().ok_or("No web results.")?;
        let mut lines = Vec::new();
        for item in results.iter().take(5) {
            let field = |k: &str| item[k].as_str().unwrap_or_default();
            let link = field("url");
            if fetch_url(link).is_ok() {
                lines.push(format!(
                    "{} · {} · {}",
                    plain(field("title")),
                    link,
                    plain(field("description"))
                ));
            }
        }
        lines.join("\n").replace(secret, "[redacted]")
    } else {
        match mime {
            "text/html" | "application/xhtml+xml" => plain(raw),
            "text/plain" | "text/markdown" | "application/json" => raw.into(),
            _ => {
                return Err(
                    "This content type is unsupported. Use HTML, plain text, Markdown or JSON."
                        .into(),
                );
            }
        }
    };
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

// Text extraction only. Never render the result as markup.
fn plain(html: &str) -> String {
    let mut remaining = html;
    let mut output = String::new();
    let mut skip = String::new();
    while let Some((text, after)) = remaining.split_once('<') {
        if skip.is_empty() {
            output.push_str(text);
            output.push(' ');
        }
        if after.starts_with("!--") {
            remaining = after.split_once("-->").map_or("", |(_, r)| r);
            continue;
        }
        let Some((tag, rest)) = after.split_once('>') else {
            remaining = "";
            break;
        };
        let name = tag
            .split_ascii_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if skip.is_empty()
            && matches!(
                name.as_str(),
                "script" | "style" | "template" | "svg" | "noscript" | "iframe"
            )
        {
            skip = format!("/{name}");
        } else if name == skip {
            skip.clear();
        }
        remaining = rest;
    }
    if skip.is_empty() {
        output.push_str(remaining);
    }
    output
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("&nbsp;", " ")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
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
            run("WebFetch", "https://example.org", &AtomicBool::new(true))
                .unwrap_err()
                .contains("cancelled")
        );
    }

    #[test]
    fn search_credential_is_scoped_to_brave_and_excluded_from_results() {
        let token = "synthetic-credential";
        let client = Client::builder().no_proxy().build().unwrap();
        let other = Url::parse("https://example.org/").unwrap();
        assert!(request(&client, other.clone(), "query", Some(token)).is_err());
        let fetch = request(&client, other, "", None).unwrap().build().unwrap();
        assert!(!fetch.headers().contains_key("x-subscription-token"));
        let search = request(
            &client,
            Url::parse(SEARCH).unwrap(),
            "query & words",
            Some(token),
        )
        .unwrap()
        .build()
        .unwrap();
        assert!(search.headers()["x-subscription-token"].is_sensitive());
        assert!(!search.url().as_str().contains(token));
        assert!(
            search
                .url()
                .query_pairs()
                .any(|(k, v)| k == "q" && v == "query & words")
        );
        let body = serde_json::json!({"web":{"results":[
            {"title":"Useful","url":"https://example.org/","description":token},
            {"title":"Unsafe","url":"https://127.0.0.1/","description":"bad"}
        ]}});
        let text = render("application/json", body.to_string().as_bytes(), Some(token)).unwrap();
        assert!(text.contains("Useful"));
        assert!(!text.contains(token));
        assert!(!text.contains("Unsafe"));
    }

    #[test]
    fn extracts_static_text_and_bounds_output() {
        let result=render("text/html",b"<html><style>hidden</style><p>Good &amp; useful</p><!--hidden--><script>hidden()</script><br>End</html>",None).unwrap();
        assert!(result.contains("Good & useful"));
        assert!(result.contains("End"));
        assert!(!result.contains("hidden"));
        assert!(render("image/png", b"bytes", None).is_err());
        assert!(render("text/plain", &[0xff], None).is_err());
        assert!(
            render("text/plain", "xyz".repeat(12000).as_bytes(), None)
                .unwrap()
                .len()
                < 16100
        );
    }
}
