//! The agent host (M6-host): sessions through the governor, their states written before
//! they are shown, their transcripts, stop, failures, retry, a message resuming, and the
//! restart rule. On FakeRuntime, a MemoryStore and a FakeLauncher that writes real config
//! files.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::claude::argv::{Start, session_args};
use armageddon_agents::fake::{FakeRuntime, HostAction, ManualWall, Record, Script, Step};
use armageddon_agents::governor::{GovernedRuntime, Governor, Limit, Limits, MemoryLedger};
use armageddon_agents::host::memory::{FakeLauncher, FakeRequests, FakeTools, MemoryStore, Write};
use armageddon_agents::host::{
    ANSWER_LOST, BridgeWait, Ends, GO_ON, Host, HostError, HostSessionId, OpenTool, Parts,
    RESTARTED, Reasked, SessionRecord, SessionSetup, TRY_AGAIN, Turn, TurnKind,
};
use armageddon_agents::host::{Backoff, PermissionParts, SettingsSource};
use armageddon_agents::mcp::Proposes;
use armageddon_agents::permissions::{PermissionConfig, PreAllowed};
use armageddon_agents::{AgentEvent, Role, RunResult, SessionId};
use armageddon_proto::local_api::agents::asks::{
    AskBrief, AskWhat, Call, Cut, Permission, Question,
};
use armageddon_proto::local_api::agents::transcript::{
    EntryWhat, OutcomeStatus, ResumedWhy, ToolCall,
};
use armageddon_proto::local_api::agents::{Failure, Held, SessionState};
use armageddon_proto::local_api::ids::WorkstreamId;
use common::*;
use jiff::tz::TimeZone;
use serde_json::json;

struct World {
    host: Host,
    store: MemoryStore,
    record: Record,
    ledger: MemoryLedger,
    launcher: Arc<FakeLauncher>,
    requests: Arc<FakeRequests>,
    _dir: tempfile::TempDir,
}

fn roomy() -> Limits {
    Role::ALL
        .iter()
        .fold(Limits::new(Limit::new(6).per_day(25.0)), |l, r| {
            l.with(*r, Limit::new(2).per_day(10.0))
        })
}

async fn world_with(
    limits: Limits,
    scripts: Vec<Script>,
    store: MemoryStore,
    reasked: Reasked,
) -> World {
    configured(limits, scripts, store, reasked, None).await
}

async fn configured(
    limits: Limits,
    scripts: Vec<Script>,
    store: MemoryStore,
    reasked: Reasked,
    settings: Option<SettingsSource>,
) -> World {
    let wall = ManualWall::new("2027-01-10T11:00:00Z".parse().unwrap(), TimeZone::UTC);
    let ledger = MemoryLedger::default();
    let gov = Governor::open(limits, Arc::new(ledger.clone()), Arc::new(wall.clone()))
        .await
        .unwrap();
    let fake = FakeRuntime::new(scripts);
    let record = fake.record();
    let dir = tempfile::tempdir().unwrap();
    let launcher = Arc::new(FakeLauncher::new(dir.path()));
    let requests = Arc::new(FakeRequests::new(reasked));
    let parts = Parts {
        store: Arc::new(store.clone()),
        runtime: Arc::new(GovernedRuntime::new(fake, gov)),
        launcher: launcher.clone(),
        requests: requests.clone(),
        wall: Arc::new(wall),
        tools: Arc::new(FakeTools::new(store.clone())),
        permissions: PermissionParts {
            config: PermissionConfig::new(Duration::from_secs(3600)),
            pre_allowed: Arc::new(|| Box::pin(async { PreAllowed::none() })),
            backoff: Backoff {
                first: Duration::from_millis(20),
                most: Duration::from_millis(100),
            },
        },
    };
    let host = w(async {
        match settings {
            Some(s) => Host::open_with_settings(parts, s).await,
            None => Host::open(parts).await,
        }
    })
    .await
    .unwrap();
    World {
        host,
        store,
        record,
        ledger,
        launcher,
        requests,
        _dir: dir,
    }
}

async fn world(limits: Limits, scripts: Vec<Script>) -> World {
    world_with(limits, scripts, MemoryStore::default(), Reasked::Lost).await
}

fn setup(ends: Ends) -> SessionSetup {
    SessionSetup {
        role: Role::Drafter,
        cwd: "/data/runs/r1".into(),
        model: None,
        prompt: Some("PROMPT".into()),
        budget_usd: Some(0.5),
        workstream: Some(WorkstreamId::try_from("ws_01JFZ0000000000000000000WS").unwrap()),
        first: Turn {
            text: "FIRST".into(),
            kind: TurnKind::First,
        },
        ends,
        proposes: Proposes::Any,
        thread: None,
        nonce: None,
    }
}

fn turns(turns: Vec<Vec<Step>>) -> Script {
    Script {
        on_start: vec![],
        turns,
    }
}

fn result(text: &str, cost: f64) -> Step {
    Step::Emit(AgentEvent::Result(RunResult {
        subtype: "success".into(),
        cost_usd: Some(cost),
        result: Some(text.into()),
        ..RunResult::default()
    }))
}

fn failed(subtype: &str, error: &str) -> Step {
    Step::Emit(AgentEvent::Result(RunResult {
        subtype: subtype.into(),
        is_error: true,
        errors: vec![error.into()],
        cost_usd: Some(0.01),
        ..RunResult::default()
    }))
}

fn said(text: &str) -> Step {
    Step::Emit(AgentEvent::Text { text: text.into() })
}

impl World {
    fn state(&self, id: &HostSessionId) -> SessionState {
        self.store.record(id).unwrap().state
    }

    /// Waits until the session's state passes `pred`.
    async fn until(
        &self,
        id: &HostSessionId,
        pred: impl Fn(&SessionState) -> bool,
    ) -> SessionRecord {
        let wait = async {
            loop {
                if let Some(r) = self.store.record(id)
                    && pred(&r.state)
                {
                    return r;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        };
        match tokio::time::timeout(BOUND, wait).await {
            Ok(r) => r,
            Err(_) => {
                // Claude Code runs a turn only for a message: a run sent none waits forever.
                // Said by name at the bound, never sooner, so a slow host can't fail a test.
                assert!(
                    self.sent().len() >= self.starts().len(),
                    "a run was sent no turn: {:?}",
                    self.actions()
                );
                panic!("the session's state didn't finish within {BOUND:?}");
            }
        }
    }

    async fn at_rest(&self, id: &HostSessionId) -> SessionRecord {
        let r = self
            .until(id, |s| {
                matches!(
                    s,
                    SessionState::Idle
                        | SessionState::Done { .. }
                        | SessionState::Failed { .. }
                        | SessionState::Stopped
                )
            })
            .await;
        self.no_tasks().await;
        // Claude Code runs a turn only for a message: every run is sent one.
        assert!(
            self.sent().len() >= self.starts().len(),
            "a run was sent no turn: {:?}",
            self.actions()
        );
        r
    }

    /// No session task runs, and the map holds no sender.
    async fn no_tasks(&self) {
        within(BOUND, "every task to end", async {
            while self.host.tasks() != (0, 0) {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await;
    }

    fn actions(&self) -> Vec<HostAction> {
        self.record.actions()
    }

    fn starts(&self) -> Vec<(SessionId, bool)> {
        self.actions()
            .into_iter()
            .filter_map(|a| match a {
                HostAction::Started { spec, resumed } => Some((spec.id, resumed)),
                _ => None,
            })
            .collect()
    }

    fn sent(&self) -> Vec<String> {
        self.actions()
            .into_iter()
            .filter_map(|a| match a {
                HostAction::Sent(t) => Some(t),
                _ => None,
            })
            .collect()
    }

    fn entries(&self, id: &HostSessionId) -> Vec<EntryWhat> {
        self.store.entries(id).into_iter().map(|e| e.what).collect()
    }
}

// ---------------------------------------------------------------- a run

#[tokio::test]
async fn a_playbooks_session_runs_its_turn_and_is_done_with_its_summary_and_cost() {
    let x = world(
        roomy(),
        vec![turns(vec![vec![
            said("Looking at the thread."),
            Step::Emit(AgentEvent::ToolCall {
                id: "t1".into(),
                name: "mcp__armageddon__events_search".into(),
                input: json!({"query": "checkout"}),
            }),
            Step::Emit(AgentEvent::ToolResult {
                tool_use_id: "t1".into(),
                content: json!("[]"),
                is_error: false,
            }),
            result("  Drafted the reply to Dana.  ", 0.012),
        ]])],
    )
    .await;
    let id = w(x.host.start(setup(Ends::Done))).await.unwrap();
    let r = x.at_rest(&id).await;
    let call = ToolCall::EventsSearch {
        query: "checkout".into(),
        bridge: None,
    };
    let SessionState::Queued { since, .. } = x.store.states(&id)[0].clone() else {
        panic!("{:?}", x.store.states(&id))
    };
    assert_eq!(
        x.store.states(&id),
        vec![
            SessionState::Queued {
                why: Held::AtOnce,
                since
            },
            SessionState::Working { doing: None },
            SessionState::Working {
                doing: Some(Box::new(call.clone()))
            },
            SessionState::Working { doing: None },
            SessionState::Done {
                summary: Some("Drafted the reply to Dana.".into())
            },
        ]
    );
    assert_eq!(r.cost_micros, Some(12_000));
    assert!(r.ended_at.is_some() && r.running_since.is_none());
    assert!(r.claude_started && !r.cut_mid_turn);
    let entries = x.entries(&id);
    assert_eq!(
        entries[0],
        EntryWhat::Words {
            text: "Looking at the thread.".into()
        }
    );
    let EntryWhat::Tool {
        call: c,
        outcome: Some(o),
        took_ms: Some(_),
    } = &entries[1]
    else {
        panic!("{entries:?}")
    };
    assert_eq!((c, o.status), (&call, OutcomeStatus::Ok));
    assert_eq!(entries.len(), 2);
    // Its first turn, then its input closed; the permit charged what it reported.
    assert_eq!(x.starts(), vec![(r.claude.clone(), false)]);
    assert_eq!(x.sent(), vec!["FIRST"]);
    assert!(x.actions().contains(&HostAction::ClosedInput));
    let c = x.ledger.entries()[0].charge.unwrap();
    assert_eq!((c.usd, c.failed), (12_000, false));
}

#[tokio::test]
async fn a_conversation_rests_idle_and_your_message_resumes_it_with_the_same_id() {
    let x = world(
        roomy(),
        vec![
            turns(vec![vec![result("hello", 0.01)]]),
            turns(vec![vec![result("again", 0.02)]]),
        ],
    )
    .await;
    let id = w(x.host.start(setup(Ends::Idle))).await.unwrap();
    let first = x.at_rest(&id).await;
    assert_eq!(first.state, SessionState::Idle);
    assert_eq!(first.ended_at, None);
    w(x.host.message(&id, "and the rest?")).await.unwrap();
    // Written before the answer: it is queued or under way, never still idle.
    assert_ne!(x.state(&id), SessionState::Idle);
    let r = x.at_rest(&id).await;
    assert_eq!(r.state, SessionState::Idle);
    assert_eq!(
        x.starts(),
        vec![(r.claude.clone(), false), (r.claude.clone(), true)]
    );
    assert_eq!(x.sent(), vec!["FIRST", "and the rest?"]);
    assert_eq!(
        x.entries(&id),
        vec![EntryWhat::You {
            text: "and the rest?".into()
        }]
    );
    assert_eq!(r.cost_micros, Some(20_000));
}

#[tokio::test]
async fn a_coders_session_is_never_started_resumed_opened_live_or_restarted_here() {
    let x = world(roomy(), vec![]).await;
    let mut coder = setup(Ends::Done);
    coder.role = Role::Coder;
    coder.first = Turn::of("", TurnKind::Coder);
    assert_eq!(
        w(x.host.start(coder)).await,
        Err(HostError::Conflict("use the coder playbook"))
    );
    // A Coder a crash left working is the Coder host's to recover, never the restart rule's.
    let mark = |r: &mut SessionRecord| {
        r.setup.role = Role::Coder;
        r.setup.first = Turn::of("", TurnKind::Coder);
    };
    let (x, id) = restarted(
        SessionState::Working { doing: None },
        mark,
        Reasked::Lost,
        vec![],
    )
    .await;
    let left = x.store.record(&id).unwrap();
    assert_eq!(left.state, SessionState::Working { doing: None });
    let refused = Err(HostError::Conflict("this fix cannot be resumed"));
    assert_eq!(w(x.host.message(&id, "go on")).await, refused);
    assert_eq!(w(x.host.retry(&id)).await, refused);
    assert_eq!(w(x.host.open_live(&id)).await.err(), refused.err());
    assert!(x.store.record(&id).unwrap() == left);
    assert!(x.store.entries(&id).is_empty());
    assert!(x.record.actions().is_empty());
}

#[tokio::test]
async fn a_message_is_refused_while_queued_and_when_it_has_no_words() {
    let x = world(
        roomy().with(Role::Drafter, Limit::new(1)),
        vec![turns(vec![vec![Step::Hang]])],
    )
    .await;
    let a = w(x.host.start(setup(Ends::Idle))).await.unwrap();
    x.until(&a, |s| matches!(s, SessionState::Working { .. }))
        .await;
    let b = w(x.host.start(setup(Ends::Idle))).await.unwrap();
    assert_eq!(
        w(x.host.message(&b, "hi")).await,
        Err(HostError::Conflict("it's queued"))
    );
    assert_eq!(
        w(x.host.message(&a, " \n")).await,
        Err(HostError::Invalid("a message has words"))
    );
    assert_eq!(
        w(x.host.message(
            &HostSessionId::try_from("ses_00000000000000000000000099").unwrap(),
            "hi"
        ))
        .await,
        Err(HostError::NotFound)
    );
    w(x.host.stop(&b)).await.unwrap();
    w(x.host.stop(&a)).await.unwrap();
    x.no_tasks().await;
}

#[tokio::test]
async fn a_message_while_it_works_goes_to_the_same_process() {
    let x = world(roomy(), vec![turns(vec![vec![said("on it"), Step::Hang]])]).await;
    let id = w(x.host.start(setup(Ends::Idle))).await.unwrap();
    within(BOUND, "the words", async {
        while x.store.entries(&id).is_empty() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    w(x.host.message(&id, "also check the logs")).await.unwrap();
    assert_eq!(x.sent(), vec!["FIRST", "also check the logs"]);
    assert_eq!(x.starts().len(), 1);
    assert!(matches!(x.state(&id), SessionState::Working { .. }));
    assert_eq!(
        x.entries(&id)[1],
        EntryWhat::You {
            text: "also check the logs".into()
        }
    );
    w(x.host.stop(&id)).await.unwrap();
    x.no_tasks().await;
}

// ---------------------------------------------------------------- the governor

#[tokio::test]
async fn a_session_waits_queued_for_its_slot_and_works_once_the_first_ends() {
    let x = world(
        roomy().with(Role::Drafter, Limit::new(1)),
        vec![
            turns(vec![vec![Step::Hang]]),
            turns(vec![vec![result("second", 0.01)]]),
        ],
    )
    .await;
    let a = w(x.host.start(setup(Ends::Done))).await.unwrap();
    x.until(&a, |s| matches!(s, SessionState::Working { .. }))
        .await;
    let b = w(x.host.start(setup(Ends::Done))).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(matches!(
        x.state(&b),
        SessionState::Queued {
            why: Held::AtOnce,
            ..
        }
    ));
    assert_eq!(x.starts().len(), 1);
    w(x.host.stop(&a)).await.unwrap();
    let r = x.at_rest(&b).await;
    assert!(matches!(r.state, SessionState::Done { .. }), "{r:?}");
    assert_eq!(x.starts().len(), 2);
}

#[tokio::test]
async fn a_session_held_by_the_days_budget_says_so() {
    let x = world(
        roomy().with(Role::Drafter, Limit::new(2).per_day(0.6)),
        vec![turns(vec![vec![Step::Hang]])],
    )
    .await;
    let a = w(x.host.start(setup(Ends::Done))).await.unwrap();
    x.until(&a, |s| matches!(s, SessionState::Working { .. }))
        .await;
    let b = w(x.host.start(setup(Ends::Done))).await.unwrap();
    x.until(&b, |s| {
        matches!(
            s,
            SessionState::Queued {
                why: Held::DayBudget,
                ..
            }
        )
    })
    .await;
    w(x.host.stop(&b)).await.unwrap();
    w(x.host.stop(&a)).await.unwrap();
    x.no_tasks().await;
}

#[tokio::test]
async fn stop_while_queued_never_starts_it_and_the_next_takes_the_slot() {
    let x = world(
        roomy().with(Role::Drafter, Limit::new(1)),
        vec![
            turns(vec![vec![Step::Hang]]),
            turns(vec![vec![result("third", 0.01)]]),
        ],
    )
    .await;
    let a = w(x.host.start(setup(Ends::Done))).await.unwrap();
    x.until(&a, |s| matches!(s, SessionState::Working { .. }))
        .await;
    let b = w(x.host.start(setup(Ends::Done))).await.unwrap();
    let c = w(x.host.start(setup(Ends::Done))).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    w(x.host.stop(&b)).await.unwrap();
    // Written before the answer.
    assert_eq!(x.state(&b), SessionState::Stopped);
    w(x.host.stop(&a)).await.unwrap();
    let r = x.at_rest(&c).await;
    assert!(matches!(r.state, SessionState::Done { .. }), "{r:?}");
    let b_claude = x.store.record(&b).unwrap().claude;
    assert!(!x.starts().iter().any(|(s, _)| *s == b_claude));
    assert!(
        !x.ledger
            .entries()
            .iter()
            .any(|e| e.reservation.session.as_deref() == Some(b_claude.as_str()))
    );
    assert_eq!(
        w(x.host.stop(&b)).await,
        Err(HostError::Conflict("it has ended"))
    );
    x.no_tasks().await;
}

// ---------------------------------------------------------------- stop

#[tokio::test]
async fn stop_while_working_ends_the_process_and_charges_it() {
    let x = world(
        roomy(),
        vec![
            turns(vec![vec![said("thinking"), Step::Hang]]),
            turns(vec![vec![result("back", 0.01)]]),
        ],
    )
    .await;
    let id = w(x.host.start(setup(Ends::Idle))).await.unwrap();
    within(BOUND, "the words", async {
        while x.store.entries(&id).is_empty() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    w(x.host.stop(&id)).await.unwrap();
    let r = x.store.record(&id).unwrap();
    assert_eq!(r.state, SessionState::Stopped);
    assert!(r.cut_mid_turn && r.ended_at.is_some());
    assert!(x.actions().contains(&HostAction::Stopped));
    x.no_tasks().await;
    // Its cost unknown: charged its most, failed.
    let c = x.ledger.entries()[0].charge.unwrap();
    assert_eq!((c.usd, c.failed), (500_000, true));
    // A message to a stopped session resumes it.
    w(x.host.message(&id, "go on")).await.unwrap();
    let r = x.at_rest(&id).await;
    assert_eq!(r.state, SessionState::Idle);
    assert_eq!(x.starts()[1], (r.claude, true));
}

#[tokio::test]
async fn stop_on_an_idle_session_stops_it_with_no_task_left() {
    let x = world(roomy(), vec![turns(vec![vec![result("hi", 0.01)]])]).await;
    let id = w(x.host.start(setup(Ends::Idle))).await.unwrap();
    x.at_rest(&id).await;
    w(x.host.stop(&id)).await.unwrap();
    assert_eq!(x.state(&id), SessionState::Stopped);
    x.no_tasks().await;
}

// ---------------------------------------------------------------- failures and retry

#[tokio::test]
async fn a_start_that_fails_charges_nothing_and_retry_starts_it_afresh() {
    let x = world(roomy(), vec![turns(vec![vec![result("ok", 0.01)]])]).await;
    x.launcher.fail_next("no endpoint");
    let id = w(x.host.start(setup(Ends::Done))).await.unwrap();
    let r = x.at_rest(&id).await;
    assert_eq!(
        r.state,
        SessionState::Failed {
            why: Failure::Error {
                text: "couldn't start the agent: no endpoint".into()
            },
            retry: true
        }
    );
    assert!(!r.claude_started);
    // Dropping an unused permit schedules its charge independently of
    // the host task. Wait for the ledger itself before checking the cost.
    w(async {
        while x.ledger.entries()[0].charge.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let c = x.ledger.entries()[0].charge.unwrap();
    assert_eq!((c.usd, c.estimated), (0, false));
    w(x.host.retry(&id)).await.unwrap();
    let r = x.at_rest(&id).await;
    assert!(matches!(r.state, SessionState::Done { .. }), "{r:?}");
    assert_eq!(x.starts(), vec![(r.claude, false)]);
    assert_eq!(x.sent(), vec!["FIRST"]);
}

#[tokio::test]
async fn an_exit_mid_turn_fails_and_retry_resumes_it_with_no_message() {
    let x = world(
        roomy(),
        vec![
            turns(vec![vec![said("half"), Step::Exit(1)]]),
            turns(vec![vec![said("picking up"), result("finished", 0.02)]]),
        ],
    )
    .await;
    let id = w(x.host.start(setup(Ends::Done))).await.unwrap();
    let r = x.at_rest(&id).await;
    assert_eq!(
        r.state,
        SessionState::Failed {
            why: Failure::Exited {
                status: Some(1),
                signal: None
            },
            retry: true
        }
    );
    assert!(r.cut_mid_turn);
    w(x.host.retry(&id)).await.unwrap();
    let r = x.at_rest(&id).await;
    assert_eq!(
        r.state,
        SessionState::Done {
            summary: Some("finished".into())
        }
    );
    assert_eq!(
        x.starts(),
        vec![(r.claude.clone(), false), (r.claude, true)]
    );
    assert_eq!(x.sent(), vec!["FIRST", GO_ON]);
    // The retry before the run's first words, and none of them yours.
    assert_eq!(
        x.entries(&id),
        vec![
            EntryWhat::Words {
                text: "half".into()
            },
            SAYS_RETRY,
            EntryWhat::Words {
                text: "picking up".into()
            },
        ]
    );
}

#[tokio::test]
async fn an_error_result_fails_and_retry_asks_again_shown_as_a_retry() {
    let x = world(
        roomy(),
        vec![
            turns(vec![vec![failed(
                "error_during_execution",
                "the tool broke",
            )]]),
            turns(vec![vec![result("fine now", 0.02)]]),
        ],
    )
    .await;
    let id = w(x.host.start(setup(Ends::Done))).await.unwrap();
    let r = x.at_rest(&id).await;
    assert_eq!(
        r.state,
        SessionState::Failed {
            why: Failure::Error {
                text: "the tool broke".into()
            },
            retry: true
        }
    );
    w(x.host.retry(&id)).await.unwrap();
    let r = x.at_rest(&id).await;
    assert!(matches!(r.state, SessionState::Done { .. }), "{r:?}");
    assert_eq!(x.sent(), vec!["FIRST", TRY_AGAIN]);
    assert_eq!(x.starts()[1], (r.claude, true));
    // Retry's line is shown as a retry, never as your words.
    assert_eq!(x.entries(&id), vec![SAYS_RETRY]);
}

#[tokio::test]
async fn a_spent_budget_fails_with_no_retry() {
    let x = world(
        roomy(),
        vec![turns(vec![vec![failed("error_max_budget_usd", "spent")]])],
    )
    .await;
    let id = w(x.host.start(setup(Ends::Done))).await.unwrap();
    let r = x.at_rest(&id).await;
    assert_eq!(
        r.state,
        SessionState::Failed {
            why: Failure::Budget {
                most_micros: 500_000
            },
            retry: false
        }
    );
    assert_eq!(
        w(x.host.retry(&id)).await,
        Err(HostError::Conflict(
            "only a failed session that offers Retry can retry"
        ))
    );
    x.no_tasks().await;
}

#[tokio::test]
async fn a_stop_the_store_refuses_still_ends_the_process_and_its_task() {
    let x = world(roomy(), vec![turns(vec![vec![said("a"), Step::Hang]])]).await;
    let id = w(x.host.start(setup(Ends::Done))).await.unwrap();
    x.until(&id, |s| matches!(s, SessionState::Working { .. }))
        .await;
    x.store.refuse("the disk is full");
    assert_eq!(
        w(x.host.stop(&id)).await,
        Err(HostError::Store(
            armageddon_agents::host::StoreError::Failed("the disk is full".into())
        ))
    );
    assert!(x.actions().contains(&HostAction::Stopped));
    // The run is still open in the store: the task keeps its end, and tries again, until
    // the store takes it. A command meanwhile hears the store's failure.
    assert!(matches!(x.state(&id), SessionState::Working { .. }));
    assert!(matches!(
        w(x.host.message(&id, "and?")).await,
        Err(HostError::Store(_))
    ));
    assert_eq!(x.host.tasks().0, 1);
    x.store.accept();
    x.no_tasks().await;
    assert_eq!(x.state(&id), SessionState::Stopped);
    assert!(x.store.runs().iter().all(|r| r.ended_at.is_some()));
}

// ---------------------------------------------------------------- the MCP secret

#[tokio::test]
async fn no_runs_command_line_holds_the_secret_and_its_config_file_goes_with_the_run() {
    let x = world(
        roomy(),
        vec![
            turns(vec![vec![result("a", 0.01)]]),
            turns(vec![vec![result("b", 0.01)]]),
        ],
    )
    .await;
    let id = w(x.host.start(setup(Ends::Idle))).await.unwrap();
    x.at_rest(&id).await;
    w(x.host.message(&id, "more")).await.unwrap();
    x.at_rest(&id).await;
    let secret = x.launcher.secret();
    let mut runs = 0;
    for a in x.actions() {
        if let HostAction::Started { spec, resumed } = a {
            runs += 1;
            let start = if resumed { Start::Resume } else { Start::New };
            let argv = session_args(&spec, start).unwrap();
            assert!(!argv.iter().any(|a| a.contains(secret)), "{argv:?}");
            assert!(argv.iter().any(|a| Path::new(a) == spec.mcp_config));
        }
    }
    assert_eq!(runs, 2);
    let launched = x.launcher.launched();
    assert_eq!(launched.len(), 2);
    assert!(launched[1].0.resumed);
    for (_, path) in launched {
        assert!(!path.exists(), "{path:?} was left");
    }
}

// ---------------------------------------------------------------- tasks

#[tokio::test]
async fn after_a_hundred_sessions_end_no_task_and_no_sender_is_left() {
    let scripts = (0..100)
        .map(|i| turns(vec![vec![result(&format!("s{i}"), 0.001)]]))
        .collect();
    let x = world(
        roomy().with(Role::Drafter, Limit::new(2).per_day(100.0)),
        scripts,
    )
    .await;
    let mut ids = Vec::new();
    for _ in 0..100 {
        ids.push(w(x.host.start(setup(Ends::Done))).await.unwrap());
    }
    for id in &ids {
        let r = x
            .until(id, |s| matches!(s, SessionState::Done { .. }))
            .await;
        assert!(r.claude_started);
    }
    x.no_tasks().await;
    // A command to an ended session runs a task that ends with it.
    assert_eq!(
        w(x.host.stop(&ids[0])).await,
        Err(HostError::Conflict("it has ended"))
    );
    x.no_tasks().await;
}

// ---------------------------------------------------------------- the restart rule

fn left(
    store: &MemoryStore,
    state: SessionState,
    f: impl FnOnce(&mut SessionRecord),
) -> HostSessionId {
    let at: armageddon_proto::time::Timestamp = "2027-01-10T10:00:00Z".parse().unwrap();
    let mut r = SessionRecord {
        id: HostSessionId::try_from("ses_00000000000000000000000001").unwrap(),
        claude: SessionId::random(),
        setup: setup(Ends::Done),
        model: "claude-haiku-5-5".into(),
        state,
        started_at: at,
        ended_at: None,
        ran_ms: 0,
        running_since: Some(at),
        cost_micros: None,
        claude_started: true,
        cut_mid_turn: false,
        resumed_after_restart: false,
        queued_turn: None,
        bridge_waits: Vec::new(),
        question: None,
        open_tools: Vec::new(),
        given_through: None,
        pressed_through: None,
        pending_guides: Vec::new(),
    };
    f(&mut r);
    let id = r.id.clone();
    store.seed(r);
    id
}

async fn restarted(
    state: SessionState,
    f: impl FnOnce(&mut SessionRecord),
    reasked: Reasked,
    scripts: Vec<Script>,
) -> (World, HostSessionId) {
    let store = MemoryStore::default();
    let id = left(&store, state, f);
    let x = world_with(roomy(), scripts, store, reasked).await;
    (x, id)
}

fn continues() -> Vec<Script> {
    vec![turns(vec![vec![result("continued", 0.01)]])]
}

fn permission() -> AskWhat {
    AskWhat::Permission(Permission {
        tool: Cut::new("Bash", 200),
        display_name: None,
        call: Call::Other { input: "{}".into() },
        always_allow: None,
    })
}

fn question() -> AskWhat {
    AskWhat::Question(Question {
        question: "Which total?".into(),
        choices: vec![],
    })
}

fn ask(what: AskWhat) -> SessionState {
    SessionState::NeedsYou {
        ask: Box::new(AskBrief {
            id: "ask_00000000000000000000000001".try_into().unwrap(),
            what,
        }),
    }
}

const SAYS_RETRY: EntryWhat = EntryWhat::Resumed {
    why: ResumedWhy::Retry,
};
const SAYS_RESTART: EntryWhat = EntryWhat::Resumed {
    why: ResumedWhy::Restart,
};

#[tokio::test]
async fn a_restart_resumes_a_working_session_with_its_line_and_marks_it() {
    for state in [SessionState::Working { doing: None }, ask(permission())] {
        let (x, id) = restarted(state, |_| {}, Reasked::Lost, continues()).await;
        let r = x.at_rest(&id).await;
        assert_eq!(
            r.state,
            SessionState::Done {
                summary: Some("continued".into())
            }
        );
        assert_eq!(x.starts(), vec![(r.claude.clone(), true)]);
        assert_eq!(x.sent(), vec![RESTARTED]);
        assert_eq!(x.entries(&id), vec![SAYS_RESTART]);
        // The restart wrote it Queued and marked, before it ran.
        let first = x
            .store
            .log()
            .into_iter()
            .find_map(|w| match w {
                Write::Saved(r) => Some(*r),
                _ => None,
            })
            .unwrap();
        assert!(matches!(first.state, SessionState::Queued { .. }));
        assert!(first.resumed_after_restart);
        // Its run ended well: the mark is gone.
        assert!(!r.resumed_after_restart);
    }
}

#[tokio::test]
async fn a_second_restart_in_one_run_fails_it_interrupted() {
    let (x, id) = restarted(
        SessionState::Working { doing: None },
        |r| r.resumed_after_restart = true,
        Reasked::Lost,
        continues(),
    )
    .await;
    let r = x.store.record(&id).unwrap();
    assert_eq!(
        r.state,
        SessionState::Failed {
            why: Failure::Interrupted,
            retry: true
        }
    );
    assert!(r.cut_mid_turn);
    assert!(x.starts().is_empty());
    x.no_tasks().await;
    // Retry resumes it, asked to go on.
    w(x.host.retry(&id)).await.unwrap();
    let r = x.at_rest(&id).await;
    assert!(matches!(r.state, SessionState::Done { .. }), "{r:?}");
    assert_eq!(x.starts(), vec![(r.claude, true)]);
    assert_eq!(x.sent(), vec![GO_ON]);
    // Failed by the restart, not resumed by it: only the retry is shown.
    assert_eq!(x.entries(&id), vec![SAYS_RETRY]);
}

#[tokio::test]
async fn a_restart_queues_a_queued_session_again_with_its_turn() {
    let (x, id) = restarted(
        SessionState::Queued {
            why: Held::AtOnce,
            since: "2027-01-10T10:30:00Z".parse().unwrap(),
        },
        |r| {
            r.claude_started = false;
            r.running_since = None;
            r.queued_turn = Some(r.setup.first.clone());
        },
        Reasked::Lost,
        vec![turns(vec![vec![result("drafted", 0.01)]])],
    )
    .await;
    let r = x.at_rest(&id).await;
    assert!(matches!(r.state, SessionState::Done { .. }), "{r:?}");
    assert_eq!(x.starts(), vec![(r.claude, false)]);
    assert_eq!(x.sent(), vec!["FIRST"]);
}

#[tokio::test]
async fn a_restart_leaves_a_question_live_and_idle_sessions_as_they_were() {
    for state in [
        ask(question()),
        SessionState::Live {
            since: "2027-01-10T10:30:00Z".parse().unwrap(),
            live: "live_00000000000000000000000001".try_into().unwrap(),
        },
        SessionState::Idle,
    ] {
        let live = matches!(state, SessionState::Live { .. });
        let (x, id) = restarted(
            state.clone(),
            |r| r.running_since = None,
            Reasked::Lost,
            vec![],
        )
        .await;
        let r = x.store.record(&id).unwrap();
        assert_eq!(r.state, state);
        assert!(x.store.log().is_empty(), "{:?}", x.store.log());
        assert!(x.requests.asked().is_empty());
        x.no_tasks().await;
        // Live: a message is refused until it is handed back.
        if live {
            assert_eq!(
                w(x.host.message(&id, "hi")).await,
                Err(HostError::Conflict("it's live"))
            );
            assert_eq!(
                w(x.host.stop(&id)).await,
                Err(HostError::Conflict("it's live: hand it back first"))
            );
        }
    }
}

fn wait(key: &str) -> BridgeWait {
    BridgeWait {
        request: "req_00000000000000000000000001".try_into().unwrap(),
        key: key.into(),
        bridge: armageddon_proto::ids::BridgeId::try_from("jira").unwrap(),
        kind: armageddon_proto::vocab::RequestKind::try_from("search").unwrap(),
    }
}

#[tokio::test]
async fn a_restart_asks_a_bridge_request_again_and_leaves_the_session_waiting() {
    let (x, id) = restarted(
        SessionState::Idle,
        |r| {
            r.running_since = None;
            r.bridge_waits = vec![wait("k1")];
        },
        Reasked::Asked,
        vec![],
    )
    .await;
    assert_eq!(x.requests.asked(), vec![(id.clone(), wait("k1"))]);
    let r = x.store.record(&id).unwrap();
    assert_eq!(r.state, SessionState::Idle);
    assert_eq!(r.bridge_waits, vec![wait("k1")]);
    assert!(x.starts().is_empty());
}

#[tokio::test]
async fn a_restart_tells_a_session_its_bridge_answer_was_lost() {
    let (x, id) = restarted(
        SessionState::Idle,
        |r| {
            r.running_since = None;
            r.setup.ends = Ends::Idle;
            r.bridge_waits = vec![wait("k1")];
        },
        Reasked::Lost,
        vec![turns(vec![vec![result("I'll ask again", 0.01)]])],
    )
    .await;
    let r = x.at_rest(&id).await;
    assert_eq!(r.state, SessionState::Idle);
    assert!(r.bridge_waits.is_empty());
    assert_eq!(x.starts(), vec![(r.claude, true)]);
    assert_eq!(x.sent(), vec![ANSWER_LOST]);
}

// ---------------------------------------------------------------- open tool rows

fn bash(id: &str) -> Step {
    Step::Emit(AgentEvent::ToolCall {
        id: id.into(),
        name: "Bash".into(),
        input: json!({"command": "cargo test"}),
    })
}

fn bash_row() -> ToolCall {
    ToolCall::Bash {
        command: "cargo test".into(),
    }
}

/// The session's tool rows: each call and its outcome's status.
fn rows(x: &World, id: &HostSessionId) -> Vec<(ToolCall, Option<OutcomeStatus>, bool)> {
    x.entries(id)
        .into_iter()
        .filter_map(|e| match e {
            EntryWhat::Tool {
                call,
                outcome,
                took_ms,
            } => Some((call, outcome.map(|o| o.status), took_ms.is_some())),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_call_under_way_when_stopped_is_shown_cut() {
    let x = world(roomy(), vec![turns(vec![vec![bash("t1"), Step::Hang]])]).await;
    let id = w(x.host.start(setup(Ends::Done))).await.unwrap();
    let r = x
        .until(&id, |s| {
            matches!(s, SessionState::Working { doing: Some(_) })
        })
        .await;
    // Kept with the state, for a restart to find.
    assert_eq!(
        r.open_tools,
        vec![OpenTool {
            n: 1,
            call: bash_row()
        }]
    );
    w(x.host.stop(&id)).await.unwrap();
    assert_eq!(
        rows(&x, &id),
        vec![(bash_row(), Some(OutcomeStatus::Cut), true)]
    );
    assert!(x.store.record(&id).unwrap().open_tools.is_empty());
}

#[tokio::test]
async fn a_call_under_way_when_the_process_exits_is_shown_cut() {
    let x = world(
        roomy(),
        vec![turns(vec![vec![bash("t1"), Step::Exit(137)]])],
    )
    .await;
    let id = w(x.host.start(setup(Ends::Done))).await.unwrap();
    let r = x.at_rest(&id).await;
    assert!(matches!(r.state, SessionState::Failed { .. }), "{r:?}");
    assert_eq!(
        rows(&x, &id),
        vec![(bash_row(), Some(OutcomeStatus::Cut), true)]
    );
    assert!(r.open_tools.is_empty());
}

#[tokio::test]
async fn a_restart_cuts_the_dead_processs_open_rows_then_says_it_resumed() {
    for again in [false, true] {
        let store = MemoryStore::default();
        let id = left(&store, SessionState::Working { doing: None }, |r| {
            r.resumed_after_restart = again;
            r.open_tools = vec![OpenTool {
                n: 1,
                call: bash_row(),
            }];
        });
        let at = "2027-01-10T10:59:00Z".parse().unwrap();
        let open = EntryWhat::Tool {
            call: bash_row(),
            outcome: None,
            took_ms: None,
        };
        use armageddon_agents::host::HostStore;
        store.append(id.clone(), at, open).await.unwrap();
        let x = world_with(roomy(), continues(), store, Reasked::Lost).await;
        let r = if again {
            x.store.record(&id).unwrap()
        } else {
            x.at_rest(&id).await
        };
        assert!(r.open_tools.is_empty());
        assert_eq!(
            rows(&x, &id),
            vec![(bash_row(), Some(OutcomeStatus::Cut), false)]
        );
        // Cut first, then the resumed entry (none for a session failed Interrupted).
        let order: Vec<&str> = x
            .store
            .log()
            .iter()
            .filter_map(|w| match w {
                Write::Updated(..) => Some("cut"),
                Write::Appended(_, e) if e.what == SAYS_RESTART => Some("resumed"),
                _ => None,
            })
            .collect();
        if again {
            assert_eq!(order, vec!["cut"]);
            assert!(matches!(r.state, SessionState::Failed { .. }));
        } else {
            assert_eq!(order, vec!["cut", "resumed"]);
        }
    }
}

/// A call that finished leaves the record's open rows: a restart cuts only what was under
/// way, and a finished call keeps its outcome. A and B run at once and A ends first, so no
/// later call's save can hide a row kept open.
#[tokio::test]
async fn a_restart_cuts_only_the_calls_still_open_and_a_finished_one_keeps_its_outcome() {
    let done = Step::Emit(AgentEvent::ToolResult {
        tool_use_id: "a".into(),
        content: json!("ok"),
        is_error: false,
    });
    let x = world(
        roomy(),
        vec![turns(vec![vec![bash("a"), bash("b"), done, Step::Hang]])],
    )
    .await;
    let id = w(x.host.start(setup(Ends::Done))).await.unwrap();
    let ns = |x: &World| -> Vec<u64> {
        x.store
            .entries(&id)
            .iter()
            .filter(|e| matches!(e.what, EntryWhat::Tool { .. }))
            .map(|e| e.n)
            .collect()
    };
    // The record saved after A's result: the last write, once A's row is updated.
    let saved_after_a = |x: &World| {
        let log = x.store.log();
        let a = log.iter().position(|w| matches!(w, Write::Updated(..)))?;
        log[a..].iter().rev().find_map(|w| match w {
            Write::Saved(r) => Some(r.open_tools.clone()),
            _ => None,
        })
    };
    let open = within(BOUND, "the save after A's result", async {
        loop {
            if let Some(open) = saved_after_a(&x) {
                return open;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    assert_eq!(
        open,
        vec![OpenTool {
            n: ns(&x)[1],
            call: bash_row(),
        }]
    );
    // The daemon dies here: a new one starts on what the store holds.
    let y = world_with(roomy(), continues(), x.store.copy(), Reasked::Lost).await;
    let r = y.at_rest(&id).await;
    assert!(matches!(r.state, SessionState::Done { .. }), "{r:?}");
    assert_eq!(
        rows(&y, &id),
        vec![
            (bash_row(), Some(OutcomeStatus::Ok), true),
            (bash_row(), Some(OutcomeStatus::Cut), false),
        ]
    );
}

#[tokio::test]
async fn closing_the_host_reaps_the_process_and_leaves_interrupted_work_for_restart() {
    let x = world(
        roomy().with(Role::Drafter, Limit::new(1)),
        vec![turns(vec![vec![Step::Hang]])],
    )
    .await;
    let working = x.host.start(setup(Ends::Idle)).await.unwrap();
    x.until(&working, |s| matches!(s, SessionState::Working { .. }))
        .await;
    let queued = x.host.start(setup(Ends::Idle)).await.unwrap();
    w(x.host.close()).await;
    assert!(matches!(x.state(&working), SessionState::Working { .. }));
    assert!(matches!(x.state(&queued), SessionState::Queued { .. }));
    assert_eq!(x.starts().len(), 1);
    assert!(x.actions().contains(&HostAction::Stopped));
    assert_eq!(x.host.tasks(), (0, 0));
    assert_eq!(x.host.start(setup(Ends::Idle)).await, Err(HostError::Gone));
}

#[tokio::test]
async fn the_tools_must_connect_and_stay_until_the_turn_ends() {
    use armageddon_agents::mcp::endpoint::End;
    for (end, why) in [
        (
            End::NeverConnected,
            Failure::Error {
                text: "couldn't start the agent: armctl mcp did not connect in time".into(),
            },
        ),
        (End::Closed, Failure::ToolsLost),
    ] {
        let x = world(roomy(), vec![turns(vec![vec![Step::Hang]])]).await;
        x.launcher.end_next(end);
        let id = x.host.start(setup(Ends::Idle)).await.unwrap();
        assert_eq!(
            x.at_rest(&id).await.state,
            SessionState::Failed { why, retry: true }
        );
        assert!(x.actions().contains(&HostAction::Stopped));
    }
}

#[tokio::test]
async fn settings_one_snapshot_per_run_drives_admission_launch_and_the_record() {
    use armageddon_agents::host::agent_role;
    use armageddon_proto::local_api::agents::settings::RoleSettings;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let x = configured(
        Limits::new(Limit::new(2)),
        (0..4)
            .map(|_| turns(vec![vec![result("ok", 0.02)]]))
            .collect(),
        MemoryStore::default(),
        Reasked::Lost,
        Some(Arc::new(move |role| {
            assert_eq!(role, Role::Drafter);
            let (model, per_run_micros) = match count.fetch_add(1, Ordering::SeqCst) {
                0 => ("sonnet", Some(130_000)),
                1 => ("opus", None),
                2 => ("haiku", Some(210_000)),
                _ => return None,
            };
            Some(RoleSettings {
                role: agent_role(role),
                model: model.try_into().unwrap(),
                per_run_micros,
                at_once: 1,
                per_day_micros: None,
            })
        })),
    )
    .await;
    let mut original = setup(Ends::Idle);
    original.model = Some("initial".into());
    let id = w(x.host.start(original.clone())).await.unwrap();
    for (i, (model, most)) in [
        ("sonnet", Some(130_000)),
        ("opus", None),
        ("haiku", Some(210_000)),
        ("initial", Some(500_000)),
    ]
    .into_iter()
    .enumerate()
    {
        if i > 0 {
            w(x.host.message(&id, "another turn")).await.unwrap();
        }
        let r = x.at_rest(&id).await;
        assert_eq!(r.model, model);
        assert_eq!(r.setup, original);
        assert_eq!(calls.load(Ordering::SeqCst), i + 1);
        let (spec, resumed) = x
            .actions()
            .into_iter()
            .filter_map(|a| match a {
                HostAction::Started { spec, resumed } => Some((spec, resumed)),
                _ => None,
            })
            .nth(i)
            .unwrap();
        assert_eq!(resumed, i > 0);
        assert_eq!(spec.id, r.claude);
        assert_eq!(spec.model(), model);
        assert_eq!(
            spec.budget.map(|b| b.as_usd()),
            most.map(armageddon_agents::governor::day::usd)
        );
        assert_eq!(x.ledger.entries()[i].reservation.most, most);
    }
}

#[tokio::test]
async fn an_interactive_resume_uses_current_settings_without_a_headless_reservation() {
    use armageddon_agents::host::agent_role;
    use armageddon_proto::local_api::agents::settings::RoleSettings;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let count = AtomicUsize::new(0);
    let x = configured(
        roomy(),
        (0..2)
            .map(|_| turns(vec![vec![result("ok", 0.01)]]))
            .collect(),
        MemoryStore::default(),
        Reasked::Lost,
        Some(Arc::new(move |role| {
            Some(RoleSettings {
                role: agent_role(role),
                model: ["sonnet", "haiku", "opus"][count.fetch_add(1, Ordering::SeqCst)]
                    .try_into()
                    .unwrap(),
                per_run_micros: Some(500_000),
                at_once: 1,
                per_day_micros: None,
            })
        })),
    )
    .await;
    let id = w(x.host.start(setup(Ends::Idle))).await.unwrap();
    let r = x.at_rest(&id).await;
    let (_connect, end) = x.launcher.terminal_next();
    let offer = w(x.host.open_live(&id)).await.unwrap();
    assert!(
        offer
            .args
            .windows(2)
            .any(|pair| pair == ["--model", "haiku"])
    );
    assert!(offer.args.windows(2).any(|pair| pair == ["--tools", ""]));
    assert!(!offer.args.iter().any(|a| a == "--max-budget-usd"));
    let live = x.store.record(&id).unwrap();
    assert_eq!(live.model, "haiku");
    assert_eq!(live.setup, r.setup);
    assert_eq!(live.cost_micros, r.cost_micros);
    assert_eq!(x.ledger.entries().len(), 1);
    end.send(armageddon_agents::mcp::endpoint::End::NeverConnected)
        .unwrap();
    w(x.host.hand_back(&id, &offer.live)).await.unwrap();
    assert_eq!(x.at_rest(&id).await.model, "opus");
    assert_eq!(x.ledger.entries().len(), 2);
}
