//! Bounded client data-channel event queue.
//!
//! Lifecycle events (`Open`/`Closed`) are never dropped. Message, error and
//! buffer events share a configurable capacity; when full the oldest such event
//! is dropped and a [`WhepDataChannelEventKind::Lagged`] marker is delivered
//! before the next buffered event.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::Notify;

use super::{WhepDataChannelEvent, WhepDataChannelEventKind};

struct QueueState {
    events: VecDeque<WhepDataChannelEvent>,
    skipped: usize,
    skipped_channel_id: usize,
    skipped_label: String,
    closed: bool,
    capacity: usize,
}

pub(crate) struct EventQueue {
    state: Mutex<QueueState>,
    notify: Notify,
}

fn is_lifecycle(kind: &WhepDataChannelEventKind) -> bool {
    matches!(
        kind,
        WhepDataChannelEventKind::Open { .. }
            | WhepDataChannelEventKind::Closing
            | WhepDataChannelEventKind::Closed
    )
}

impl EventQueue {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            state: Mutex::new(QueueState {
                events: VecDeque::new(),
                skipped: 0,
                skipped_channel_id: 0,
                skipped_label: String::new(),
                closed: false,
                capacity: capacity.max(1),
            }),
            notify: Notify::new(),
        }
    }

    pub(crate) fn push(&self, event: WhepDataChannelEvent) {
        let lifecycle = is_lifecycle(&event.kind);
        let dropped_incoming;
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.closed {
                return;
            }
            dropped_incoming = if !lifecycle {
                let buffered = state
                    .events
                    .iter()
                    .filter(|event| !is_lifecycle(&event.kind))
                    .count();
                if buffered >= state.capacity {
                    if let Some(index) = state
                        .events
                        .iter()
                        .position(|event| !is_lifecycle(&event.kind))
                    {
                        if let Some(dropped) = state.events.remove(index) {
                            state.skipped = state.skipped.saturating_add(1);
                            state.skipped_channel_id = dropped.channel_id;
                            state.skipped_label = dropped.label;
                        }
                        false
                    } else {
                        state.skipped = state.skipped.saturating_add(1);
                        state.skipped_channel_id = event.channel_id;
                        state.skipped_label = event.label.clone();
                        true
                    }
                } else {
                    false
                }
            } else {
                false
            };
            if !dropped_incoming {
                state.events.push_back(event);
            }
        }
        self.notify.notify_waiters();
    }

    pub(crate) async fn next(&self) -> Option<WhepDataChannelEvent> {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.skipped > 0 {
                    let skipped = state.skipped;
                    state.skipped = 0;
                    let channel_id = state.skipped_channel_id;
                    let label = std::mem::take(&mut state.skipped_label);
                    drop(state);
                    return Some(WhepDataChannelEvent {
                        channel_id,
                        label,
                        kind: WhepDataChannelEventKind::Lagged { skipped },
                    });
                }
                if let Some(event) = state.events.pop_front() {
                    return Some(event);
                }
                if state.closed {
                    return None;
                }
            }
            notified.await;
        }
    }

    pub(crate) async fn next_timeout(&self, timeout: Duration) -> Option<WhepDataChannelEvent> {
        tokio::time::timeout(timeout, self.next())
            .await
            .unwrap_or_default()
    }

    pub(crate) fn close(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.closed = true;
        drop(state);
        self.notify.notify_waiters();
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .closed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whep::data_channel::WhepDataChannelMessage;
    use bytes::Bytes;

    fn event(
        channel_id: usize,
        label: &str,
        kind: WhepDataChannelEventKind,
    ) -> WhepDataChannelEvent {
        WhepDataChannelEvent {
            channel_id,
            label: label.to_string(),
            kind,
        }
    }

    fn message(text: &str) -> WhepDataChannelEventKind {
        WhepDataChannelEventKind::Message(WhepDataChannelMessage {
            is_string: true,
            data: Bytes::copy_from_slice(text.as_bytes()),
        })
    }

    #[tokio::test]
    async fn full_queue_drops_oldest_message_and_reports_lagged() {
        let queue = EventQueue::new(1);
        queue.push(event(1, "a", message("one")));
        queue.push(event(1, "a", message("two")));
        let lagged = queue.next().await.expect("lagged");
        assert!(matches!(
            lagged.kind,
            WhepDataChannelEventKind::Lagged { skipped: 1 }
        ));
        assert_eq!(lagged.channel_id, 1);
        assert_eq!(lagged.label, "a");
        let next = queue.next().await.expect("remaining message");
        let WhepDataChannelEventKind::Message(message) = next.kind else {
            panic!("expected message");
        };
        assert_eq!(message.text().as_deref(), Some("two"));
    }

    #[tokio::test]
    async fn lifecycle_events_are_preserved_when_messages_overflow() {
        let queue = EventQueue::new(1);
        queue.push(event(
            1,
            "a",
            WhepDataChannelEventKind::Open {
                protocol: "p".into(),
            },
        ));
        queue.push(event(1, "a", message("one")));
        queue.push(event(1, "a", message("two")));
        let lagged = queue.next().await.expect("lagged");
        assert!(matches!(
            lagged.kind,
            WhepDataChannelEventKind::Lagged { skipped: 1 }
        ));
        assert!(matches!(
            queue.next().await.expect("open").kind,
            WhepDataChannelEventKind::Open { .. }
        ));
        assert!(matches!(
            queue.next().await.expect("message").kind,
            WhepDataChannelEventKind::Message(_)
        ));
    }

    #[tokio::test]
    async fn close_drains_buffered_events_then_returns_none() {
        let queue = EventQueue::new(4);
        queue.push(event(
            1,
            "a",
            WhepDataChannelEventKind::Open {
                protocol: String::new(),
            },
        ));
        queue.push(event(1, "a", WhepDataChannelEventKind::Closed));
        queue.close();
        assert!(queue.is_closed());
        assert!(matches!(
            queue.next().await.expect("open").kind,
            WhepDataChannelEventKind::Open { .. }
        ));
        assert!(matches!(
            queue.next().await.expect("closed").kind,
            WhepDataChannelEventKind::Closed
        ));
        assert!(queue.next().await.is_none());
        queue.push(event(1, "a", message("ignored")));
        assert!(queue.next().await.is_none());
    }

    #[tokio::test]
    async fn waiting_consumer_wakes_on_push_and_close() {
        let queue = std::sync::Arc::new(EventQueue::new(4));
        let waiting = {
            let queue = queue.clone();
            tokio::spawn(async move { queue.next().await })
        };
        tokio::task::yield_now().await;
        queue.push(event(2, "b", message("wake")));
        let received = waiting.await.unwrap().expect("event");
        assert_eq!(received.label, "b");

        let waiting = {
            let queue = queue.clone();
            tokio::spawn(async move { queue.next().await })
        };
        tokio::task::yield_now().await;
        queue.close();
        assert!(waiting.await.unwrap().is_none());
    }

    #[tokio::test]
    async fn timeout_returns_none_for_idle_queue() {
        let queue = EventQueue::new(4);
        assert!(
            queue
                .next_timeout(Duration::from_millis(10))
                .await
                .is_none()
        );
    }
}
