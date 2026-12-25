//! Peer identity, ported from upstream's `server/peer.js`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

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

/// The queue to one peer's socket, bounded by the bytes waiting in it.
///
/// A peer that stops reading would otherwise make the server buffer everything sent its way for
/// as long as the connection lives. Past the budget, further messages are dropped: the peer is
/// either gone or too slow to use them, and dropping (unlike disconnecting it) does not let a
/// sender knock a recipient offline by flooding it.
pub struct Outbox {
    tx: UnboundedSender<String>,
    queued: Arc<AtomicUsize>,
    budget: usize,
}

/// The writer's half of an [`Outbox`]: reports each message once it has left.
pub struct Sent(Arc<AtomicUsize>);

impl Sent {
    pub fn done(&self, len: usize) {
        self.0.fetch_sub(len, Ordering::AcqRel);
    }
}

impl Outbox {
    pub fn new(tx: UnboundedSender<String>, budget: usize) -> (Self, Sent) {
        let queued = Arc::new(AtomicUsize::new(0));
        let outbox = Outbox {
            tx,
            queued: queued.clone(),
            budget,
        };
        (outbox, Sent(queued))
    }

    /// Returns false if the message was dropped.
    pub fn send(&self, text: String) -> bool {
        let len = text.len();
        let before = self.queued.fetch_add(len, Ordering::AcqRel);
        if before + len > self.budget || self.tx.send(text).is_err() {
            self.queued.fetch_sub(len, Ordering::AcqRel);
            return false;
        }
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
    /// Token bucket for control messages; see `ws::CONTROL_BURST`.
    control_tokens: f64,
    control_refilled: Instant,
}

impl Peer {
    pub fn new(
        id: Uuid,
        addr: ClientAddr,
        rtc_supported: bool,
        name: PeerName,
        outbox: Outbox,
        control_burst: f64,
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
            control_tokens: control_burst,
            control_refilled: Instant::now(),
        }
    }

    /// Takes one token, refilling at `per_second` up to `burst`.
    pub fn take_control_token(&mut self, burst: f64, per_second: f64) -> bool {
        let now = Instant::now();
        let elapsed = now.duration_since(self.control_refilled).as_secs_f64();
        self.control_refilled = now;
        self.control_tokens = (self.control_tokens + elapsed * per_second).min(burst);

        if self.control_tokens < 1.0 {
            return false;
        }
        self.control_tokens -= 1.0;
        true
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
        if !self.outbox.send(message.to_string()) {
            tracing::debug!(id = %self.id, "outbox full or closed, message dropped");
        }
    }
}
