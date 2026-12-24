//! Journeys of a person through the setup, imports, searches and reviews, as the window would send
//! them: every step is a public command. All of it is the real thing, with the bridges as
//! processes of their own, except for the services behind them (a GitLab, a Jira and a Slack made
//! up here) and Claude Code. Each test runs in a process of its own with an empty home.
use super::{lab::*, *};
use crate::{
    discovery::{self, Activity, Discovery, Draft, Goal, Stage},
    history::{Lookback, Progress},
    setup::{Move, Step},
};
use std::collections::BTreeSet;

mod found;
mod home;
mod older;
mod past;
mod reviews;
mod scale;
mod services;
mod wizard;
use home::*;
use services::*;

const HOUR: i64 = 3600;
const DAY: i64 = 86_400;

/// Runs the test in its own process. False there, where there is nothing left to do.
fn alone(test: &str) -> bool {
    let test = format!("backend::protocol::tests::journey::{test}");
    crate::backend::tests::isolated_cli(&test, FRONT, CLAUDE)
}

/// Some of the messages of `story`, by what they are called at the bridge.
struct Story {
    talk: String,
    alex: String,
    oauth: String,
    lunch: String,
    invoices: String,
    postgres: String,
    /// From before the last thirty days.
    rounding: String,
}
/// What Zed has done for the last two months. PAY-421 is still going on: its discussion never says
/// "retries" together with the ticket, and !93 is merged while !121 is in review. AUTH-7 and AUTH-9
/// are one project for Zed. DOC-5 is done, and so is PAY-300, which began 62 days ago.
fn story(home: &mut Home) -> Story {
    let mut g = home.gitlab.lock().unwrap();
    for (iid, title, text, opened) in [
        (60, "Round half to even", "For PAY-300", 61),
        (93, "Retry budget", "First part of PAY-421", 22),
        (101, "How we deploy", "Closes DOC-5", 13),
        (121, "Idempotency keys", "Second part of PAY-421", 8),
        (127, "Log in with OAuth", "AUTH-7", 12),
        (130, "Split the session store", "AUTH-9", 6),
    ] {
        g.mr(iid, 42, &[], title, (opened - 1) * DAY);
        g.describe(iid, text, opened * DAY);
    }
    g.mr(154, 12, &[42], "Cache the fee table", 4 * DAY);
    for (iid, days) in [(60, 58), (93, 10), (101, 11)] {
        g.merge(iid, days * DAY);
    }
    g.note(93, 901, 19, 15 * DAY, "Why not reuse the old budget?");
    g.note(121, 902, 19, 2 * DAY, "What happens to a key after a day?");
    g.note(
        127,
        903,
        12,
        3 * DAY,
        "The callback has to be registered first",
    );
    drop(g);

    let mut j = home.jira.lock().unwrap();
    for (key, title, days) in [
        ("PAY-300", "Invoices are off by a cent", 62),
        ("PAY-421", "Customers are charged twice", 25),
        ("DOC-5", "Describe the deployment", 14),
        ("AUTH-7", "Move the login to OAuth", 13),
        ("AUTH-9", "Refactor the authentication", 7),
    ] {
        j.issue(key, title, "", "zed", days * DAY);
    }
    j.comment("PAY-421", "alex", 20 * DAY, "pay/api!93 is a start");
    j.close("PAY-300", "zed", 58 * DAY);
    j.close("DOC-5", "zed", 11 * DAY);
    drop(j);

    let s = &mut home.slack;
    // There was something before each period here, so Slack doesn't hide any of it.
    s.say(PAYMENTS, "dana", 100 * DAY, "Welcome, <@U07ZZZ0WARD>!");
    s.say("D0DANA0001", "dana", 100 * DAY, "Hi, and welcome");
    let rounding = s.say(PAYMENTS, "alex", 60 * DAY, "Rounding looks wrong, PAY-300");
    let talk = s.say(
        PAYMENTS,
        "dana",
        26 * DAY,
        "Customers see duplicate charges",
    );
    s.reply(
        &talk,
        "zed",
        25 * DAY - HOUR,
        "I'll take it, that's PAY-421",
    );
    let alex = s.reply(
        &talk,
        "alex",
        24 * DAY,
        "Payment retries ignore the first answer",
    );
    let oauth = s.say(
        PAYMENTS,
        "zed",
        12 * DAY,
        "AUTH-7: the login moves to OAuth",
    );
    let invoices = s.say(
        "D0ALEX0001",
        "alex",
        9 * DAY,
        "The payment retries of invoicing are slow, any idea?",
    );
    let postgres = s.say(
        PAYMENTS,
        "zed",
        10 * DAY,
        "The database migration to Postgres 18 is through on staging",
    );
    s.reply(&postgres, "dana", 9 * DAY, "When is production?");
    let lunch = s.say(PAYMENTS, "dana", 5 * DAY, "Lunch at noon?");
    Story {
        talk,
        alex,
        oauth,
        lunch,
        invoices,
        postgres,
        rounding,
    }
}
