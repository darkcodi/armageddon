//! The mock bridge: a bridge built on the SDK, as any author's, that plays a scenario from
//! `fixtures/scenarios/` and behaves like the source it stands for, the same way every run.
//! `armctl bridge mock` runs it as a process; tests run it in-process on their own clock:
//!
//! ```no_run
//! # async fn run(env: armageddon_bridge::sdk::Env) {
//! use armageddon_bridge::sdk::Sdk;
//! use armageddon_mock::{Mock, Scenario};
//! let mock = Mock::new(Scenario::named("slack").unwrap());
//! let running = Sdk::new(mock, env).start().await.unwrap();
//! # }
//! ```
//!
//! What it plays:
//! - **A world**: each scope's happenings, with the scenario's source-derived ids and story
//!   times. A scan of a window reports what the world holds in it, the same every time. An
//!   action changes the world (a reply is a message by the account), and the next scan of its
//!   scope reports that.
//! - **Time**: at the first start, the story's now is set to the clock's, and every story time
//!   is moved by the same amount. On a clock at the story's now (a test's, or
//!   [`StoryClock`]), the times are the scenario's; on the real clock, "2 h ago" stays 2 h ago.
//! - **History**: the first start pushes each scope's history (`now − history` to its last
//!   span) as scan reports, gaps and failures included, so the daemon learns the coverage from
//!   scans. The SDK's scheduler goes on from there.
//! - **Health and scans** as the scenario says: degraded until a time, and scans that end
//!   `partial` or `failed` while a live rule holds.
//! - **Outcomes on demand** ([`Outcome`]): queued for the next call ([`queue`]), set for every
//!   call ([`Mock::outcome`]), or the scenario's. Preconditions are checked against the world
//!   first.
//! - **Requests** answered from the world: `thread`, `object`, `change.diff` and `search`.
//!   What isn't there is `not_found`.
//!
//! On disk, in the state folder's `mock/`: `world.json` (the shift, whether the history
//! played, and what actions changed), `executions.json` (see [`executions`]) and `next/` (see
//! [`queue`]).

mod clock;
mod fault;
mod files;
mod mock;
mod outcome;
mod scenario;
mod world;

pub use clock::StoryClock;
pub use fault::Fault;
pub use mock::Mock;
pub use outcome::{Outcome, executions, queue};
pub use scenario::{NAMES, Scenario, ScenarioError};
pub use world::{Begun, another_story, story_in};
