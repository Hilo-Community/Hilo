//! Closing an external action and charging its budget is one atomic journal event.

use super::record::Record;
use super::{IntentOutcome, Lease, Millis, RepositoryError, TaskStateRepository};
use crate::budget::{BudgetError, BudgetUsage};
use host_core::TaskState;

impl TaskStateRepository {
    /// Settles a durable `InFlight` intent recorded by `begin_in_flight_intent`, charging `actual`
    /// and releasing the durable budget reservation in one atomic journal event.
    pub(crate) fn settle_in_flight_intent(
        &self,
        lease: &Lease,
        key: &str,
        outcome: IntentOutcome,
        actual: BudgetUsage,
        now: Millis,
    ) -> Result<(), BudgetError> {
        self.with_task(lease.task_id(), |task| {
            task.check_lease(lease, now)?;
            task.check_live()?;
            if task.snapshot.state == TaskState::NeedsReconciliation {
                return Err(RepositoryError::NotAwaitingReconciliation.into());
            }
            if !task.snapshot.pending_intents.contains_key(key) {
                return Err(RepositoryError::UnknownIntent(key.into()).into());
            }
            let estimate = task
                .snapshot
                .durable_intents
                .get(key)
                .map(|entry| entry.reserved_budget)
                .ok_or(BudgetError::MissingReservation)?;
            let exceeded = !actual.fits(estimate);
            task.commit(Record::IntentSettled {
                generation: lease.generation(),
                key: key.into(),
                outcome,
                usage: actual,
                paused: exceeded,
                at: now,
            })?;
            if exceeded {
                return Err(BudgetError::ActualExceedsReservation);
            }
            Ok(())
        })
    }
}
