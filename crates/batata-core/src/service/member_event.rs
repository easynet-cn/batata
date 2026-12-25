// Member change event handling
// Provides event-driven notifications for cluster membership changes

use batata_common::datetime::DateTimeExt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::{RwLock, broadcast, mpsc};
use tracing::{debug, info, warn};

use batata_api::model::{Member, NodeState};

/// Type of member change event
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MemberChangeType {
    /// A new member joined the cluster
    MemberJoin,
    /// A member left the cluster
    MemberLeave,
    /// A member's state changed (e.g., UP -> DOWN)
    MemberStateChange,
    /// Member metadata was updated
    MemberMetaUpdate,
}

impl std::fmt::Display for MemberChangeType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MemberChangeType::MemberJoin => write!(f, "MEMBER_JOIN"),
            MemberChangeType::MemberLeave => write!(f, "MEMBER_LEAVE"),
            MemberChangeType::MemberStateChange => write!(f, "MEMBER_STATE_CHANGE"),
            MemberChangeType::MemberMetaUpdate => write!(f, "MEMBER_META_UPDATE"),
        }
    }
}

/// Member change event
#[derive(Clone, Debug)]
pub struct MemberChangeEvent {
    /// Type of change
    pub change_type: MemberChangeType,
    /// The affected member
    pub member: Member,
    /// Previous state (for state changes)
    pub previous_state: Option<NodeState>,
    /// Timestamp of the event
    pub timestamp: i64,
}

impl MemberChangeEvent {
    /// Create a new member join event
    pub fn member_join(member: Member) -> Self {
        Self {
            change_type: MemberChangeType::MemberJoin,
            member,
            previous_state: None,
            timestamp: batata_common::datetime::Utc::now().timestamp_millis(),
        }
    }

    /// Create a new member leave event
    pub fn member_leave(member: Member) -> Self {
        Self {
            change_type: MemberChangeType::MemberLeave,
            member,
            previous_state: None,
            timestamp: batata_common::datetime::Utc::now().timestamp_millis(),
        }
    }

    /// Create a new member state change event
    pub fn member_state_change(member: Member, previous_state: NodeState) -> Self {
        Self {
            change_type: MemberChangeType::MemberStateChange,
            member,
            previous_state: Some(previous_state),
            timestamp: batata_common::datetime::Utc::now().timestamp_millis(),
        }
    }

    /// Create a new member meta update event
    pub fn member_meta_update(member: Member) -> Self {
        Self {
            change_type: MemberChangeType::MemberMetaUpdate,
            member,
            previous_state: None,
            timestamp: batata_common::datetime::Utc::now().timestamp_millis(),
        }
    }
}

/// Trait for handling member change events
#[tonic::async_trait]
pub trait MemberChangeListener: Send + Sync {
    /// Called when a member change event occurs
    async fn on_member_change(&self, event: &MemberChangeEvent);
}

/// Member change event publisher
/// Manages subscriptions and broadcasts events to listeners
pub struct MemberChangeEventPublisher {
    /// Broadcast sender for events
    broadcast_tx: broadcast::Sender<MemberChangeEvent>,
    /// Channel for async event submission
    event_tx: mpsc::Sender<MemberChangeEvent>,
    /// Registered listeners
    listeners: Arc<RwLock<Vec<Arc<dyn MemberChangeListener>>>>,
    /// Whether the publisher is running
    running: Arc<RwLock<bool>>,
}

impl MemberChangeEventPublisher {
    /// Create a new event publisher
    pub fn new(queue_size: usize) -> Self {
        let (broadcast_tx, _) = broadcast::channel(queue_size);
        let (event_tx, _event_rx) = mpsc::channel(queue_size);

        Self {
            broadcast_tx,
            event_tx,
            listeners: Arc::new(RwLock::new(Vec::new())),
            running: Arc::new(RwLock::new(false)),
        }
    }

    /// Start the event publisher
    pub async fn start(&self) {
        let mut running = self.running.write().await;
        if *running {
            return;
        }
        *running = true;
        info!("Starting member change event publisher");
    }

    /// Stop the event publisher
    pub async fn stop(&self) {
        let mut running = self.running.write().await;
        *running = false;
        info!("Stopped member change event publisher");
    }

    /// Register a listener for member change events
    pub async fn register_listener(&self, listener: Arc<dyn MemberChangeListener>) {
        let mut listeners = self.listeners.write().await;
        listeners.push(listener);
        debug!(
            "Registered member change listener, total: {}",
            listeners.len()
        );
    }

    /// Publish a member change event
    pub async fn publish(&self, event: MemberChangeEvent) {
        let is_running = *self.running.read().await;
        if !is_running {
            return;
        }

        info!(
            "Publishing member change event: {} for {}",
            event.change_type, event.member.address
        );

        // Broadcast to subscribers
        if let Err(e) = self.broadcast_tx.send(event.clone()) {
            warn!(
                "Failed to broadcast member change event for {} (no active receivers): {}",
                e.0.member.address, e
            );
        }

        // Snapshot listener arcs and release the read guard before awaiting
        // user callbacks so registration is never blocked by a slow listener.
        let listeners: Vec<Arc<dyn MemberChangeListener>> = self.listeners.read().await.clone();
        for listener in listeners.iter() {
            listener.on_member_change(&event).await;
        }
    }

    /// Subscribe to member change events
    pub fn subscribe(&self) -> broadcast::Receiver<MemberChangeEvent> {
        self.broadcast_tx.subscribe()
    }

    /// Get event sender for async publishing
    pub fn get_sender(&self) -> mpsc::Sender<MemberChangeEvent> {
        self.event_tx.clone()
    }
}

/// A simple logging listener for debugging
pub struct LoggingMemberChangeListener;

#[tonic::async_trait]
impl MemberChangeListener for LoggingMemberChangeListener {
    async fn on_member_change(&self, event: &MemberChangeEvent) {
        match event.change_type {
            MemberChangeType::MemberJoin => {
                info!(
                    "[MemberEvent] Member joined: {} (state: {})",
                    event.member.address, event.member.state
                );
            }
            MemberChangeType::MemberLeave => {
                info!("[MemberEvent] Member left: {}", event.member.address);
            }
            MemberChangeType::MemberStateChange => {
                if let Some(prev_state) = &event.previous_state {
                    info!(
                        "[MemberEvent] Member state changed: {} ({} -> {})",
                        event.member.address, prev_state, event.member.state
                    );
                }
            }
            MemberChangeType::MemberMetaUpdate => {
                debug!(
                    "[MemberEvent] Member meta updated: {}",
                    event.member.address
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use batata_api::model::MemberBuilder;

    #[tokio::test]
    async fn test_event_publisher() {
        let publisher = MemberChangeEventPublisher::new(100);
        publisher.start().await;

        let mut receiver = publisher.subscribe();

        let member = MemberBuilder::new("127.0.0.1".to_string(), 8848).build();
        let event = MemberChangeEvent::member_join(member);

        publisher.publish(event.clone()).await;

        let received = receiver.try_recv();
        assert!(received.is_ok());
        assert_eq!(received.unwrap().change_type, MemberChangeType::MemberJoin);
    }

    #[test]
    fn test_event_creation() {
        let member = MemberBuilder::new("127.0.0.1".to_string(), 8848).build();

        let join_event = MemberChangeEvent::member_join(member.clone());
        assert_eq!(join_event.change_type, MemberChangeType::MemberJoin);

        let leave_event = MemberChangeEvent::member_leave(member.clone());
        assert_eq!(leave_event.change_type, MemberChangeType::MemberLeave);

        let state_event = MemberChangeEvent::member_state_change(member.clone(), NodeState::Up);
        assert_eq!(state_event.change_type, MemberChangeType::MemberStateChange);
        assert!(state_event.previous_state.is_some());
    }

    #[test]
    fn test_member_change_type_display() {
        assert_eq!(MemberChangeType::MemberJoin.to_string(), "MEMBER_JOIN");
        assert_eq!(MemberChangeType::MemberLeave.to_string(), "MEMBER_LEAVE");
        assert_eq!(
            MemberChangeType::MemberStateChange.to_string(),
            "MEMBER_STATE_CHANGE"
        );
        assert_eq!(
            MemberChangeType::MemberMetaUpdate.to_string(),
            "MEMBER_META_UPDATE"
        );
    }

    #[test]
    fn test_member_meta_update_event() {
        let member = MemberBuilder::new("10.0.0.1".to_string(), 8848).build();
        let event = MemberChangeEvent::member_meta_update(member.clone());

        assert_eq!(event.change_type, MemberChangeType::MemberMetaUpdate);
        assert!(event.previous_state.is_none());
        assert_eq!(event.member.address, member.address);
    }

    #[tokio::test]
    async fn test_publisher_multiple_subscribers() {
        let publisher = MemberChangeEventPublisher::new(100);
        publisher.start().await;

        let mut receiver1 = publisher.subscribe();
        let mut receiver2 = publisher.subscribe();

        let member = MemberBuilder::new("127.0.0.1".to_string(), 8848).build();
        let event = MemberChangeEvent::member_join(member);
        publisher.publish(event).await;

        let r1 = receiver1.try_recv();
        let r2 = receiver2.try_recv();
        assert!(r1.is_ok());
        assert!(r2.is_ok());
        assert_eq!(r1.unwrap().change_type, MemberChangeType::MemberJoin);
        assert_eq!(r2.unwrap().change_type, MemberChangeType::MemberJoin);
    }

    #[tokio::test]
    async fn test_publisher_no_subscribers() {
        let publisher = MemberChangeEventPublisher::new(100);
        publisher.start().await;

        let member = MemberBuilder::new("127.0.0.1".to_string(), 8848).build();
        let event = MemberChangeEvent::member_join(member);
        // Should not panic when publishing with no subscribers
        publisher.publish(event).await;
    }

    #[test]
    fn test_event_timestamp_positive() {
        let member = MemberBuilder::new("127.0.0.1".to_string(), 8848).build();

        let join = MemberChangeEvent::member_join(member.clone());
        assert!(join.timestamp > 0);

        let leave = MemberChangeEvent::member_leave(member.clone());
        assert!(leave.timestamp > 0);

        let state = MemberChangeEvent::member_state_change(member.clone(), NodeState::Up);
        assert!(state.timestamp > 0);

        let meta = MemberChangeEvent::member_meta_update(member);
        assert!(meta.timestamp > 0);
    }
}
