//! Peer identity, ported from upstream's `server/peer.js`.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

use crate::ip::ClientAddr;
use crate::names;
use crate::room::{PairKey, PublicRoomId, RoomSecret};

/// What the client receives for every peer it can see.
#[derive(Debug, Clone, Serialize)]
pub struct PeerName {
    pub model: Option<String>,
    pub os: Option<String>,
    pub browser: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    #[serde(rename = "deviceName")]
    pub device_name: String,
    #[serde(rename = "displayName")]
    pub display_name: String,
}

impl PeerName {
    pub fn new(peer_id: &Uuid, user_agent: Option<&str>) -> Self {
        PeerName {
            model: None,
            os: None,
            browser: None,
            kind: None,
            device_name: names::device_name(user_agent),
            display_name: names::display_name(&peer_id.to_string()),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PeerInfo {
    pub id: Uuid,
    pub name: PeerName,
    #[serde(rename = "rtcSupported")]
    pub rtc_supported: bool,
}

/// Bytes waiting in one peer's queue, and when the writer last made progress.
struct Queue {
    queued: AtomicUsize,
    /// Milliseconds since `epoch` at which the queue last drained a message, or last went from
    /// empty to non-empty.
    last_progress: AtomicU64,
    epoch: Instant,
}

impl Queue {
    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }
}

/// The queue to one peer's socket, bounded by bytes: per peer, and across all peers together.
///
/// A peer that stops reading would otherwise make the server buffer everything sent its way.
/// Past either budget, further messages are dropped. Dropping (unlike disconnecting the
/// recipient) does not let a sender knock a recipient offline by flooding it; a recipient that
/// genuinely stops reading is caught by [`Outbox::stalled`] instead.
pub struct Outbox {
    tx: UnboundedSender<String>,
    queue: Arc<Queue>,
    budget: usize,
    global: Arc<AtomicUsize>,
    global_budget: usize,
}

/// The writer's half of an [`Outbox`]: reports each message once it has left.
pub struct Sent {
    queue: Arc<Queue>,
    global: Arc<AtomicUsize>,
}

impl Sent {
    pub fn done(&self, len: usize) {
        self.queue.queued.fetch_sub(len, Ordering::AcqRel);
        self.global.fetch_sub(len, Ordering::AcqRel);
        self.queue
            .last_progress
            .store(self.queue.now_ms(), Ordering::Release);
    }
}

/// Lets the connection loop see whether its peer is still reading.
pub struct Progress(Arc<Queue>);

impl Progress {
    /// True when bytes have been waiting for longer than `timeout` without any leaving.
    pub fn stalled(&self, timeout: Duration) -> bool {
        let queue = &self.0;
        let idle = queue
            .now_ms()
            .saturating_sub(queue.last_progress.load(Ordering::Acquire));
        queue.queued.load(Ordering::Acquire) > 0 && idle > timeout.as_millis() as u64
    }
}

impl Outbox {
    pub fn new(
        tx: UnboundedSender<String>,
        budget: usize,
        global: Arc<AtomicUsize>,
        global_budget: usize,
    ) -> (Self, Sent, Progress) {
        let queue = Arc::new(Queue {
            queued: AtomicUsize::new(0),
            last_progress: AtomicU64::new(0),
            epoch: Instant::now(),
        });
        let outbox = Outbox {
            tx,
            queue: queue.clone(),
            budget,
            global: global.clone(),
            global_budget,
        };
        let sent = Sent {
            queue: queue.clone(),
            global,
        };
        (outbox, sent, Progress(queue))
    }

    /// Returns false if the message was dropped.
    pub fn send(&self, text: String) -> bool {
        let len = text.len();
        let before = self.queue.queued.fetch_add(len, Ordering::AcqRel);
        let global_before = self.global.fetch_add(len, Ordering::AcqRel);

        let over = before + len > self.budget || global_before + len > self.global_budget;
        if over || self.tx.send(text).is_err() {
            self.queue.queued.fetch_sub(len, Ordering::AcqRel);
            self.global.fetch_sub(len, Ordering::AcqRel);
            return false;
        }

        if before == 0 {
            // The clock for "no progress" starts when there is something to make progress on.
            self.queue
                .last_progress
                .store(self.queue.now_ms(), Ordering::Release);
        }
        true
    }
}

/// A token bucket: `burst` tokens, refilled at `per_second`.
pub struct Bucket {
    tokens: f64,
    refilled: Instant,
    burst: f64,
    per_second: f64,
}

impl Bucket {
    pub fn new(burst: f64, per_second: f64) -> Self {
        Bucket {
            tokens: burst,
            refilled: Instant::now(),
            burst,
            per_second,
        }
    }

    /// Takes `cost` tokens if at least one is available. The balance may go negative, so a
    /// legitimately large request (joining every paired room on connect) goes through once and
    /// is paid off afterwards instead of being refused outright.
    pub fn take(&mut self, cost: f64) -> bool {
        let now = Instant::now();
        let elapsed = now.duration_since(self.refilled).as_secs_f64();
        self.refilled = now;
        self.tokens = (self.tokens + elapsed * self.per_second).min(self.burst);

        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= cost;
        true
    }
}

pub struct Peer {
    pub id: Uuid,
    pub addr: ClientAddr,
    pub rtc_supported: bool,
    pub name: PeerName,
    pub outbox: Outbox,
    /// Secrets of every paired room this peer is currently in.
    pub room_secrets: Vec<RoomSecret>,
    /// Set while this peer is offering a pair key for someone else to enter.
    pub pair_key: Option<PairKey>,
    pub public_room: Option<PublicRoomId>,
    /// Room changes this peer may still make; see `ws::CONTROL_BURST`.
    pub control: Bucket,
    /// Bytes this peer may still relay; see `ws::RELAY_BURST`.
    pub relay: Bucket,
}

impl Peer {
    pub fn new(
        id: Uuid,
        addr: ClientAddr,
        rtc_supported: bool,
        name: PeerName,
        outbox: Outbox,
        control: Bucket,
        relay: Bucket,
    ) -> Self {
        Peer {
            id,
            addr,
            rtc_supported,
            name,
            outbox,
            room_secrets: Vec::new(),
            pair_key: None,
            public_room: None,
            control,
            relay,
        }
    }

    pub fn add_room_secret(&mut self, room_secret: &RoomSecret) {
        if !self.room_secrets.contains(room_secret) {
            self.room_secrets.push(room_secret.clone());
        }
    }

    pub fn remove_room_secret(&mut self, room_secret: &RoomSecret) {
        self.room_secrets.retain(|s| s != room_secret);
    }

    pub fn info(&self) -> PeerInfo {
        PeerInfo {
            id: self.id,
            name: self.name.clone(),
            rtc_supported: self.rtc_supported,
        }
    }

    pub fn send(&self, message: &serde_json::Value) {
        self.send_text(message.to_string());
    }

    /// For broadcasts: serialize once, hand every recipient a copy of the text.
    pub fn send_text(&self, text: String) {
        if !self.outbox.send(text) {
            tracing::debug!(id = %self.id, "outbox full or closed, message dropped");
        }
    }
}
