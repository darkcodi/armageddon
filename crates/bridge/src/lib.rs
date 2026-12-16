//! The daemon's client for bridges (SPEC §9, §17), and the bridge SDK: it serves §9 and keeps a
//! durable outbox, retries and an idempotency store (plan §3.1).
