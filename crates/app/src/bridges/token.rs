//! A URL bridge's token while the app holds it: from `bridges.token`'s answer, for the page's
//! Access token row to show or copy, and nowhere else. It never prints, and its bytes are
//! wiped when it goes (the row hides it, the page changes, the window closes).
//!
//! Where the wiping stops: proto's `BridgeToken` (whose `String` it is copied from) and the
//! answer's `serde_json::Value` drop theirs unwiped; the connection wipes its line buffer
//! after every line (`api::conn`), not the socket reader's own buffer; and the clipboard and
//! the text system keep their own copies once copied or drawn.

use std::fmt;

use armageddon_proto::local_api::bridges::TokenReveal;
use zeroize::Zeroizing;

/// What a token prints as, as proto's `BridgeToken` does.
const REDACTED: &str = "armb_[redacted]";

pub struct Token(Zeroizing<String>);

impl Token {
    /// The token itself: for the row that shows it, and the clipboard.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl From<TokenReveal> for Token {
    fn from(answer: TokenReveal) -> Self {
        Self(Zeroizing::new(answer.token.expose().to_owned()))
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

#[cfg(test)]
mod tests {
    use armageddon_proto::local_api::bridges::BridgeToken;

    use super::*;

    const SECRET: &str = "armb_TESTONLYnotarealtoken0000000000000000000";

    #[test]
    fn a_token_never_prints() {
        let token = Token::from(TokenReveal {
            token: BridgeToken::new(SECRET),
        });
        assert_eq!(token.expose(), SECRET);
        for printed in [
            format!("{token:?}"),
            format!("{token}"),
            format!("{token:#?}"),
            format!("{:?}", Some(&token)),
        ] {
            assert!(!printed.contains("TESTONLY"), "{printed}");
            assert!(printed.contains(REDACTED), "{printed}");
        }
    }
}
