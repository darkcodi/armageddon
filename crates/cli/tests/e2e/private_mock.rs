//! Real SDK and private mock behind recording relays, driven by the test clock.
use armageddon_bridge::sdk::{Env, Log, Running, Sdk, Token};
use armageddon_bridge::testing::FakeClock;
use armageddon_mock::{Mock, Scenario};

use crate::harness::{Api, E2e, free_port, history_played, register_url_at};
use crate::relay::Relay;

pub struct PrivateMock {
    pub bridge: Running,
    pub calls: Relay,
    pub pushes: Relay,
}

pub async fn start(
    e: &E2e,
    app: &mut Api,
    clock: FakeClock,
    id: &str,
    story: Scenario,
) -> PrivateMock {
    let port = free_port();
    let calls = Relay::start(port);
    let token = register_url_at(app, id, calls.port).await;
    let pushes = Relay::start(e.running().local_addr().port());
    pushes.rewrite(
        &format!("http://127.0.0.1:{port}"),
        &format!("http://127.0.0.1:{}", calls.port),
    );
    let env = Env {
        daemon: format!("http://127.0.0.1:{}", pushes.port)
            .as_str()
            .try_into()
            .unwrap(),
        bridge_id: id.try_into().unwrap(),
        token: Token::new(&token).unwrap(),
        state_dir: e.path(id),
        port,
    };
    std::fs::create_dir_all(&env.state_dir).unwrap();
    let bridge = Sdk::new(Mock::new(story), env)
        .clock(clock)
        .log(Log::to(|_, _| {}))
        .start()
        .await
        .unwrap();
    e.until("coverage", "the initial mock history", async |api| {
        history_played(api, id).await.then_some(())
    })
    .await;
    PrivateMock {
        bridge,
        calls,
        pushes,
    }
}

pub fn read_db(e: &E2e) -> rusqlite::Connection {
    rusqlite::Connection::open_with_flags(
        e.data().join("armageddon.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
}
