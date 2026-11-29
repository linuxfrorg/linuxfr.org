use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use tokio::sync::{broadcast, RwLock};

const HISTORY_PER_CHAN: usize = 100;
const BROADCAST_CAP: usize = 256;

#[derive(Clone, Debug)]
pub struct SseEvent {
    pub id: String,
    pub data: String,
}

struct ChannelState {
    tx: broadcast::Sender<SseEvent>,
    history: VecDeque<SseEvent>,
}

impl ChannelState {
    fn new() -> Self {
        let (tx, _) = broadcast::channel(BROADCAST_CAP);
        Self {
            tx,
            history: VecDeque::with_capacity(HISTORY_PER_CHAN),
        }
    }
}

#[derive(Clone, Default)]
pub struct Hub {
    channels: Arc<RwLock<HashMap<String, ChannelState>>>,
}

impl Hub {
    pub async fn subscribe(
        &self,
        chan: &str,
        last_event_id: Option<&str>,
    ) -> (Vec<SseEvent>, broadcast::Receiver<SseEvent>) {
        let mut map = self.channels.write().await;
        let state = map.entry(chan.to_owned()).or_insert_with(ChannelState::new);
        let rx = state.tx.subscribe();
        let replay = match last_event_id {
            Some(last_id) => replay_after(&state.history, last_id),
            None => Vec::new(),
        };
        (replay, rx)
    }

    pub async fn publish(&self, chan: &str, id: String, data: String) {
        let ev = SseEvent { id, data };
        let mut map = self.channels.write().await;
        let state = map.entry(chan.to_owned()).or_insert_with(ChannelState::new);
        if state.history.len() == HISTORY_PER_CHAN {
            state.history.pop_front();
        }
        state.history.push_back(ev.clone());
        let _ = state.tx.send(ev);
    }
}

// Match the exact ID first, then fall back to numeric order if that event fell off the ring buffer.
fn replay_after(history: &VecDeque<SseEvent>, last_id: &str) -> Vec<SseEvent> {
    if let Some(pos) = history.iter().position(|e| e.id == last_id) {
        return history.iter().skip(pos + 1).cloned().collect();
    }
    if let Ok(last_num) = last_id.parse::<u64>() {
        return history
            .iter()
            .filter(|e| e.id.parse::<u64>().map(|n| n > last_num).unwrap_or(false))
            .cloned()
            .collect();
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn replays_missed_events_after_last_event_id() {
        let hub = Hub::default();
        hub.publish("free", "10".into(), "{\"n\":1}".into()).await;
        hub.publish("free", "11".into(), "{\"n\":2}".into()).await;
        hub.publish("free", "12".into(), "{\"n\":3}".into()).await;

        let (missed, _rx) = hub.subscribe("free", Some("10")).await;
        let ids: Vec<&str> = missed.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["11", "12"]);
    }
}
