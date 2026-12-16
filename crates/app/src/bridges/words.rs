//! The words for bridges (DESIGN, Bridge states): every state's line, the health line, and the
//! durations, kinds and intervals they use. The daemon sends states and facts; a bridge's own
//! `message` is the one text shown as it came.

/// The sidebar's health line, for the bridges behind, by name: one is named, more are counted,
/// so the line fits the sidebar where names don't (DESIGN, Source health).
pub fn health_line(behind: &[String]) -> Option<String> {
    match behind {
        [] => None,
        [one] => Some(format!("{one} is behind")),
        more => Some(format!("{} sources are behind", more.len())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_health_line_names_one_and_counts_more() {
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(health_line(&[]), None);
        assert_eq!(
            health_line(&names(&["GitLab"])).as_deref(),
            Some("GitLab is behind")
        );
        assert_eq!(
            health_line(&names(&["GitLab", "Splunk"])).as_deref(),
            Some("2 sources are behind")
        );
        assert_eq!(
            health_line(&names(&["GitLab", "Splunk", "Jira"])).as_deref(),
            Some("3 sources are behind")
        );
    }
}
