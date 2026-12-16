# Spike S4, daemon half: the local API and the service

Throwaway code. The answers are in `docs/IMPLEMENTATION_PLAN.md`, "S4 answer".

| Path | What |
| --- | --- |
| `src/wire.rs` | The frames and the 16 MiB line cap |
| `src/server.rs` | The tokio server: per-connection reader and writer tasks, a `broadcast` per topic, `lagged` |
| `src/client.rs` | The client with no async runtime: a reader thread and a bounded flume channel |
| `src/peer.rs` | The peer check, Linux and macOS |
| `src/bin/armageddond.rs` | The stand-in daemon |
| `src/bin/armageddon.rs`, `armctl.rs` | Stand-in clients: hello, then `decide` |
| `src/bin/attacker.rs` | The exec attack |
| `src/bin/bench.rs` | The push measurements |
| `src/bin/keyring-probe.rs` | One keyring item (`armageddon-s4-test` / `probe`): set, get, delete |
| `service/` | The systemd user unit and the launchd agent |
| `tests/peer.rs` | What the peer check concludes in each case |

## Rerun

```sh
cargo build --release
S=$TMPDIR/s4/api.sock
./target/release/armageddond --socket $S &
./target/release/bench --socket $S                       # 50 and 1,000 a second, 1 and 16 KiB
./target/release/bench --socket $S --secs 5 --runs 10000x1024,50000x1024,100000x1024,200000x1024
./target/release/bench --socket $S --stall               # stop draining for 12 s
kill %1

cargo test --release -- --nocapture --test-threads 1     # the peer check, with its figures
cargo check --target aarch64-apple-darwin --all-targets  # the macOS path compiles
```

The keyring, without touching yours: a private bus and a throwaway gnome-keyring.

```sh
K=$TMPDIR/kr; mkdir -p $K/home $K/data $K/run; chmod 700 $K/run
E="env -i HOME=$K/home XDG_DATA_HOME=$K/data XDG_RUNTIME_DIR=$K/run PATH=/usr/bin"
$E dbus-daemon --session --address=unix:path=$K/run/bus --nofork --nopidfile & DB=$!
printf pw | $E DBUS_SESSION_BUS_ADDRESS=unix:path=$K/run/bus \
  gnome-keyring-daemon --foreground --unlock --components=secrets & GK=$!
$E ./target/release/keyring-probe all        # no bus address: zbus finds $XDG_RUNTIME_DIR/bus
$E secret-tool lock --collection=/org/freedesktop/secrets/collection/login
$E ./target/release/keyring-probe get        # locked, no prompter: NoStorageAccess(Prompt)
kill $GK $DB; rm -rf $K
```
