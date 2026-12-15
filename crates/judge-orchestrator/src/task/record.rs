//! What a task journal holds, and how it rebuilds the task's state.

use std::collections::BTreeMap;

use host_core::{TaskSpec, TaskState, ToolCall};
use serde::{Deserialize, Serialize};

use super::Millis;
use crate::budget::BudgetUsage;

/// Lifecycle state of a durable `ToolBroker` external intent (`LOT 14-D`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DurableIntentState {
    InFlight,
    RequiresReconciliation,
    ReconciledCompleted,
    ReconciledAborted,
    Settled,
}

/// Human decision settling an uncertain external intent in `RequiresReconciliation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReconciliationResolution {
    ReconciledCompleted,
    ReconciledAborted,
}

/// Persisted metadata and locked budget reservation of a durable `ToolBroker` intent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DurableIntentRecord {
    pub idempotency_key: String,
    pub call_digest: String,
    pub tool_name: String,
    pub state: DurableIntentState,
    /// Budget locked while `InFlight` or `RequiresReconciliation`; atomically zeroed on settlement.
    pub reserved_budget: BudgetUsage,
    pub call: Option<ToolCall>,
    pub recorded_at: Millis,
    pub updated_at: Millis,
}

/// How an external action ended, as recorded after it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentOutcome {
    pub succeeded: bool,
    /// What the action reported (or what the human who reconciled it found).
    pub summary: String,
}

/// One entry of a task journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Record {
    Created {
        spec: TaskSpec,
        at: Millis,
    },
    LeaseGranted {
        generation: u64,
        worker_id: String,
        expires_at: Millis,
        at: Millis,
    },
    StateChanged {
        generation: u64,
        from: TaskState,
        to: TaskState,
        reason: String,
        at: Millis,
    },
    IntentRecorded {
        generation: u64,
        key: String,
        call_digest: String,
        at: Millis,
    },
    IntentResolved {
        generation: u64,
        key: String,
        outcome: IntentOutcome,
        reconciled_by_human: bool,
        at: Millis,
    },
    // Append only: existing bincode discriminants are part of the durable format.
    BudgetSpent {
        generation: u64,
        usage: BudgetUsage,
        paused: bool,
        at: Millis,
    },
    CorrectionCycle {
        generation: u64,
        signature: String,
        stopped: Option<TaskState>,
        at: Millis,
    },
    IntentSettled {
        generation: u64,
        key: String,
        outcome: IntentOutcome,
        usage: BudgetUsage,
        paused: bool,
        at: Millis,
    },
    IntentInFlightRecorded {
        generation: u64,
        key: String,
        call_digest: String,
        call: ToolCall,
        reserved: BudgetUsage,
        at: Millis,
    },
    IntentsFlaggedForReconciliation {
        keys: Vec<String>,
        from: TaskState,
        at: Millis,
    },
    IntentReconciled {
        generation: u64,
        key: String,
        resolution: ReconciliationResolution,
        outcome: IntentOutcome,
        charged_usage: BudgetUsage,
        at: Millis,
    },
    LeaseReleased {
        generation: u64,
        at: Millis,
    },
    ProviderTransfersInterrupted {
        keys: Vec<String>,
    },
}

/// What is known about a task, as of its last journal record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSnapshot {
    pub spec: TaskSpec,
    pub state: TaskState,
    /// The current generation (0 until a first lease).
    pub generation: u64,
    /// The worker holding the current lease and when it ends; `None` once the Host restarted,
    /// since a lease never outlives the process that granted it.
    pub lease: Option<(String, Millis)>,
    /// Unresolved external actions: idempotency key to digest of the call.
    pub pending_intents: BTreeMap<String, String>,
    /// Resolved external actions, by idempotency key.
    pub resolved_intents: BTreeMap<String, IntentOutcome>,
    /// State before the last `Paused`, where a resume must go back to.
    pub paused_from: Option<TaskState>,
    pub budget_spent: BudgetUsage,
    pub correction_failures: Vec<String>,
    /// Preserve digests after resolution to reject reuse of a key for a different call.
    pub call_digests: BTreeMap<String, String>,
    /// Full lifecycle and locked budget reservations of durable external intents (`LOT 14-D`).
    pub durable_intents: BTreeMap<String, DurableIntentRecord>,
}

pub(super) fn new_snapshot(spec: TaskSpec) -> TaskSnapshot {
    TaskSnapshot {
        state: spec.state,
        spec,
        generation: 0,
        lease: None,
        pending_intents: BTreeMap::new(),
        resolved_intents: BTreeMap::new(),
        paused_from: None,
        budget_spent: BudgetUsage::default(),
        correction_failures: Vec::new(),
        call_digests: BTreeMap::new(),
        durable_intents: BTreeMap::new(),
    }
}

/// Applies one journal record to the state it follows.
pub(super) fn apply(snapshot: &mut TaskSnapshot, record: Record) {
    match record {
        Record::Created { .. } => {}
        Record::LeaseGranted {
            generation,
            worker_id,
            expires_at,
            ..
        } => {
            snapshot.generation = generation;
            snapshot.lease = Some((worker_id, expires_at));
        }
        Record::StateChanged { from, to, at, .. } => {
            if to == TaskState::Paused {
                snapshot.paused_from = Some(from);
            } else if from == TaskState::Paused {
                snapshot.paused_from = None;
            }
            if to == TaskState::NeedsReconciliation {
                for entry in snapshot.durable_intents.values_mut() {
                    if entry.state == DurableIntentState::InFlight {
                        entry.state = DurableIntentState::RequiresReconciliation;
                        entry.updated_at = at;
                    }
                }
            }
            if to.is_terminal() {
                snapshot.lease = None;
            }
            snapshot.state = to;
        }
        Record::IntentRecorded {
            key,
            call_digest,
            at,
            ..
        } => {
            snapshot
                .call_digests
                .insert(key.clone(), call_digest.clone());
            snapshot
                .pending_intents
                .insert(key.clone(), call_digest.clone());
            snapshot.durable_intents.insert(
                key.clone(),
                DurableIntentRecord {
                    idempotency_key: key,
                    call_digest,
                    tool_name: String::new(),
                    state: DurableIntentState::InFlight,
                    reserved_budget: BudgetUsage::default(),
                    call: None,
                    recorded_at: at,
                    updated_at: at,
                },
            );
        }
        Record::IntentResolved {
            key,
            outcome,
            reconciled_by_human,
            at,
            ..
        } => {
            snapshot.pending_intents.remove(&key);
            if let Some(entry) = snapshot.durable_intents.get_mut(&key) {
                entry.state = if reconciled_by_human {
                    if outcome.succeeded {
                        DurableIntentState::ReconciledCompleted
                    } else {
                        DurableIntentState::ReconciledAborted
                    }
                } else {
                    DurableIntentState::Settled
                };
                entry.reserved_budget = BudgetUsage::default();
                entry.updated_at = at;
            }
            snapshot.resolved_intents.insert(key, outcome);
        }
        Record::BudgetSpent { usage, paused, .. } => {
            snapshot.budget_spent = snapshot.budget_spent.add(usage);
            if paused {
                snapshot.paused_from = Some(snapshot.state);
                snapshot.state = TaskState::Paused;
            }
        }
        Record::CorrectionCycle {
            signature, stopped, ..
        } => {
            snapshot.correction_failures.push(signature);
            if let Some(state) = stopped {
                if state == TaskState::Paused {
                    snapshot.paused_from = Some(snapshot.state);
                }
                snapshot.state = state;
            }
        }
        Record::IntentSettled {
            key,
            outcome,
            usage,
            paused,
            at,
            ..
        } => {
            snapshot.pending_intents.remove(&key);
            if let Some(entry) = snapshot.durable_intents.get_mut(&key) {
                entry.state = DurableIntentState::Settled;
                entry.reserved_budget = BudgetUsage::default();
                entry.updated_at = at;
            }
            snapshot.resolved_intents.insert(key, outcome);
            snapshot.budget_spent = snapshot.budget_spent.add(usage);
            if paused {
                snapshot.paused_from = Some(snapshot.state);
                snapshot.state = TaskState::Paused;
            }
        }
        Record::IntentInFlightRecorded {
            key,
            call_digest,
            call,
            reserved,
            at,
            ..
        } => {
            snapshot
                .call_digests
                .insert(key.clone(), call_digest.clone());
            snapshot
                .pending_intents
                .insert(key.clone(), call_digest.clone());
            snapshot.durable_intents.insert(
                key.clone(),
                DurableIntentRecord {
                    idempotency_key: key,
                    call_digest,
                    tool_name: call.tool_name.clone(),
                    state: DurableIntentState::InFlight,
                    reserved_budget: reserved,
                    call: Some(call),
                    recorded_at: at,
                    updated_at: at,
                },
            );
        }
        Record::IntentsFlaggedForReconciliation { keys, at, .. } => {
            snapshot.state = TaskState::NeedsReconciliation;
            for key in keys {
                if let Some(entry) = snapshot.durable_intents.get_mut(&key) {
                    if entry.state == DurableIntentState::InFlight {
                        entry.state = DurableIntentState::RequiresReconciliation;
                        entry.updated_at = at;
                    }
                }
            }
        }
        Record::IntentReconciled {
            key,
            resolution,
            outcome,
            charged_usage,
            at,
            ..
        } => {
            snapshot.pending_intents.remove(&key);
            snapshot.budget_spent = snapshot.budget_spent.add(charged_usage);
            if let Some(entry) = snapshot.durable_intents.get_mut(&key) {
                match resolution {
                    ReconciliationResolution::ReconciledCompleted => {
                        entry.state = DurableIntentState::ReconciledCompleted;
                        entry.reserved_budget = BudgetUsage::default();
                    }
                    ReconciliationResolution::ReconciledAborted => {
                        entry.state = DurableIntentState::ReconciledAborted;
                        entry.reserved_budget = BudgetUsage::default();
                    }
                }
                entry.updated_at = at;
            }
            snapshot.resolved_intents.insert(key, outcome);
        }
        Record::LeaseReleased { generation, .. } => {
            if snapshot.generation == generation {
                snapshot.lease = None;
            }
        }
        Record::ProviderTransfersInterrupted { keys } => {
            for key in keys {
                if let Some(entry) = snapshot.durable_intents.get_mut(&key) {
                    // The provider may already have accepted the request. Count the call
                    // locally without asserting that it succeeded or that it was billed.
                    snapshot.budget_spent = snapshot.budget_spent.add(entry.reserved_budget);
                    entry.state = DurableIntentState::Settled;
                    entry.reserved_budget = BudgetUsage::default();
                }
                snapshot.pending_intents.remove(&key);
                snapshot.resolved_intents.insert(
                    key,
                    IntentOutcome {
                        succeeded: false,
                        summary: "Provider transfer interrupted; upstream outcome unknown".into(),
                    },
                );
            }
            if snapshot.pending_intents.is_empty() {
                snapshot.state = TaskState::Cancelled;
                snapshot.paused_from = None;
            }
        }
    }
}
