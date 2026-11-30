//! Internal event broadcast bus for real-time SSE streaming (`/v1/events`).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

/// Event kinds pushed over `/v1/events` SSE (PRD §6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DaemonEventKind {
    AssetAdded,
    MetadataUpdated,
    ConflictDetected,
}

impl DaemonEventKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AssetAdded => "asset_added",
            Self::MetadataUpdated => "metadata_updated",
            Self::ConflictDetected => "conflict_detected",
        }
    }
}

/// Structured event payload emitted on the daemon broadcast bus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonEvent {
    pub seq: u64,
    pub kind: DaemonEventKind,
    pub timestamp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Multi-subscriber broadcast bus for live daemon events.
#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<DaemonEvent>,
    next_seq: Arc<AtomicU64>,
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(16));
        Self {
            tx,
            next_seq: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn publish(
        &self,
        kind: DaemonEventKind,
        asset_id: Option<String>,
        stack_id: Option<String>,
        path: Option<String>,
        detail: Option<String>,
    ) -> DaemonEvent {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let event = DaemonEvent {
            seq,
            kind,
            timestamp: Utc::now().to_rfc3339(),
            asset_id,
            stack_id,
            path,
            detail,
        };
        let _ = self.tx.send(event.clone());
        event
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DaemonEvent> {
        self.tx.subscribe()
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(256)
    }
}
