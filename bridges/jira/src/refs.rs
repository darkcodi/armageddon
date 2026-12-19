//! Refs to other things that a text names (SPEC §6.1): Jira issues and GitLab MRs.

use reqwest::Url;

// The GitLab bridge takes only these project paths in its refs.
const MAX_PROJECT_PATH: usize = 192;
/// Words that look like a Jira key but name a standard.
const NOT_JIRA: [&str; 10] = [
    "AES", "CVE", "GPL", "HTTP", "ISO", "RFC", "RSA", "SHA", "TLS", "UTF",
];

/// The refs in `text` and in its `links`, each once, but none to the issue `own` itself.
pub fn refs(text: &str, links: &[String], own: &str) -> Vec<String> {
    let own = format!("jira:issue:{own}");
    let mut refs: Vec<String> = Vec::new();
    let mut add = |r: String| {
        if r != own && !refs.contains(&r) {
            refs.push(r);
        }
    };
    jira_refs(text).into_iter().for_each(&mut add);
    for link in links {
        if let Some(r) = mr_of_url(link) {
            add(r);
        }
    }
    for token in text.split(|c: char| c.is_whitespace() || "<>()[]{}\"'|`".contains(c)) {
        let token = token.trim_end_matches(['.', ',', ';', ':', '!', '?']);
        let found = if token.starts_with("https://") || token.starts_with("http://") {
            mr_of_url(token)
        } else {
            mr_of_short(token)
        };
        if let Some(r) = found {
            add(r);
        }
    }
    refs
}

/// Whether a wiki text from the changelog mentions the account.
pub fn wiki_mentions(text: &str, account_id: &str) -> bool {
    text.contains(&format!("[~accountid:{account_id}]"))
}

/// `https://<gitlab>/<path>/-/merge_requests/<iid>`, and any page of it.
fn mr_of_url(text: &str) -> Option<String> {
    let url = Url::parse(text).ok()?;
    if !matches!(url.scheme(), "https" | "http") {
        return None;
    }
    let (path, rest) = url
        .path()
        .trim_start_matches('/')
        .split_once("/-/merge_requests/")?;
    let iid = rest.split('/').next()?;
    mr_ref(path, iid)
}

/// `group/project!123`, as GitLab writes an MR of another project.
fn mr_of_short(text: &str) -> Option<String> {
    let (path, iid) = text.rsplit_once('!')?;
    mr_ref(path, iid)
}

fn mr_ref(path: &str, iid: &str) -> Option<String> {
    let segment = |s: &str| {
        !s.is_empty()
            && !s.bytes().all(|b| b == b'.')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    };
    let good_path = path.len() <= MAX_PROJECT_PATH
        && path.split('/').count() >= 2
        && path.split('/').all(segment);
    let good_iid = !iid.is_empty()
        && iid.len() <= 18
        && !iid.starts_with('0')
        && iid.bytes().all(|b| b.is_ascii_digit());
    (good_path && good_iid).then(|| format!("gitlab:mr:{path}!{iid}"))
}

/// Jira keys in `text`, such as PAY-42, as the GitLab bridge finds them.
fn jira_refs(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut refs = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let starts_word = i == 0 || !bytes.get(i - 1).is_some_and(|b| b.is_ascii_alphanumeric());
        if !starts_word || !bytes.get(i).is_some_and(u8::is_ascii_uppercase) {
            i += 1;
            continue;
        }
        let key_end = i + bytes
            .get(i..)
            .unwrap_or_default()
            .iter()
            .take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || **b == b'_')
            .count();
        let digits = bytes
            .get(key_end + 1..)
            .unwrap_or_default()
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        let end = key_end + 1 + digits;
        let project = text.get(i..key_end).unwrap_or_default();
        let ends_word = !bytes.get(end).is_some_and(|b| b.is_ascii_alphanumeric());
        if bytes.get(key_end) == Some(&b'-')
            && (2..=10).contains(&project.len())
            && digits > 0
            && bytes.get(key_end + 1) != Some(&b'0')
            && ends_word
            && !NOT_JIRA.contains(&project)
        {
            let key = format!("jira:issue:{}", text.get(i..end).unwrap_or_default());
            if !refs.contains(&key) {
                refs.push(key);
            }
            i = end;
        } else {
            i = key_end.max(i + 1);
        }
    }
    refs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jira_keys_become_refs_but_not_the_issue_itself() {
        assert_eq!(
            refs(
                "See PAY-42, CHK-7 and PAY-42 again, UTF-8, X-1",
                &[],
                "CHK-7"
            ),
            ["jira:issue:PAY-42"]
        );
    }

    #[test]
    fn mr_links_and_short_forms_become_gitlab_refs() {
        let text = "Created MR !123: https://gitlab.example.com/pay/api/-/merge_requests/123. \
            Also (grp/sub/svc!7) and https://gitlab.example.com/pay/api/-/merge_requests/9/diffs#note_1";
        let links = ["https://gitlab.example.com/pay/web/-/merge_requests/5".to_owned()];
        assert_eq!(
            refs(text, &links, "PAY-1"),
            [
                "gitlab:mr:pay/web!5",
                "gitlab:mr:pay/api!123",
                "gitlab:mr:grp/sub/svc!7",
                "gitlab:mr:pay/api!9"
            ]
        );
    }

    #[test]
    fn odd_mr_texts_are_not_refs() {
        for text in [
            "!123",
            "wow!123",
            "pay/api!0123",
            "pay/..!1",
            "pay/a%2Fb!1",
            "ftp://gitlab.example.com/pay/api/-/merge_requests/1",
            "https://gitlab.example.com/api/-/merge_requests/1",
            "https://gitlab.example.com/pay/api/-/merge_requests/x",
        ] {
            assert!(refs(text, &[], "PAY-1").is_empty(), "{text}");
        }
    }

    #[test]
    fn wiki_mentions_need_the_account_id() {
        assert!(wiki_mentions("hi [~accountid:557058:zed]!", "557058:zed"));
        assert!(!wiki_mentions("hi [~accountid:557058:zedd]", "557058:zed"));
    }
}
