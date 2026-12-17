//! The governor's [`Ledger`] over core's `agent_ledger`.
//!
//! A reservation is one INSERT in one store job. Once the job is queued, the store's thread
//! runs it to its end whether or not the future that queued it is still polled: a permit
//! dropped while it reserves leaves the row whole, so the run's $0 close finds it.

use armageddon_agents::governor::{Charge, Entry, Ledger, LedgerError, Micros, Reservation, RunId};
use armageddon_agents::host::agent_role;
use armageddon_agents::model::Role;
use armageddon_agents::runtime::BoxFuture;
use armageddon_core::store::{AgentsError, LedgerCharge, LedgerEntry, LedgerReservation, Store};
use armageddon_proto::local_api::proposals::AgentRole;

use super::errors;
use crate::store::StoreHandle;

#[derive(Clone)]
pub struct CoreLedger {
    store: StoreHandle,
}

impl CoreLedger {
    pub fn new(store: StoreHandle) -> Self {
        Self { store }
    }

    async fn write<F>(&self, f: F) -> Result<(), LedgerError>
    where
        F: FnOnce(&mut Store) -> Result<(), AgentsError> + Send + 'static,
    {
        self.store
            .call(move |s| Ok(f(s)))
            .await
            .map_err(|e| errors::ledger(errors::call(e)))?
            .map_err(|e| errors::ledger(errors::agents(e)))
    }
}

/// The role a ledger row names, as the governor knows it.
fn role(r: AgentRole) -> Role {
    match r {
        AgentRole::Triage => Role::Triage,
        AgentRole::Summarize => Role::Summarize,
        AgentRole::Drafter => Role::Drafter,
        AgentRole::Assistant => Role::Assistant,
        AgentRole::Investigator => Role::Investigator,
        AgentRole::Reviewer => Role::Reviewer,
        AgentRole::Coder => Role::Coder,
    }
}

fn charge_of(c: LedgerCharge) -> Charge {
    Charge {
        usd: c.usd,
        at: c.at.into(),
        failed: c.failed,
        session_total: c.session_total,
        estimated: c.estimated,
    }
}

fn entry(e: LedgerEntry) -> Entry {
    Entry {
        reservation: Reservation {
            id: RunId::kept(e.reservation.run),
            role: role(e.reservation.role),
            most: e.reservation.most,
            at: e.reservation.at.into(),
            session: e.reservation.session,
        },
        charge: e.charge.map(charge_of),
    }
}

impl Ledger for CoreLedger {
    fn reserve(&self, r: Reservation) -> BoxFuture<'_, Result<(), LedgerError>> {
        Box::pin(async move {
            let row = LedgerReservation {
                run: r.id.as_str().to_owned(),
                role: agent_role(r.role),
                most: r.most,
                at: r.at.into(),
                session: r.session,
            };
            self.write(move |s| s.ledger_reserve(&row)).await
        })
    }

    fn charge(&self, id: RunId, charge: Charge) -> BoxFuture<'_, Result<(), LedgerError>> {
        Box::pin(async move {
            let c = LedgerCharge {
                usd: charge.usd,
                at: charge.at.into(),
                failed: charge.failed,
                session_total: charge.session_total,
                estimated: charge.estimated,
            };
            self.write(move |s| s.ledger_charge(id.as_str(), &c)).await
        })
    }

    fn since(&self, from: jiff::Timestamp) -> BoxFuture<'_, Result<Vec<Entry>, LedgerError>> {
        Box::pin(async move {
            let rows = self
                .store
                .call(move |s| s.ledger_since(from.into()))
                .await
                .map_err(|e| errors::ledger(errors::call(e)))?;
            Ok(rows.into_iter().map(entry).collect())
        })
    }

    fn session_total(&self, session: String) -> BoxFuture<'_, Result<Option<Micros>, LedgerError>> {
        Box::pin(async move {
            self.store
                .call(move |s| s.ledger_session_total(&session))
                .await
                .map_err(|e| errors::ledger(errors::call(e)))
        })
    }
}
