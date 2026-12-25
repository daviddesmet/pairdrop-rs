//! Signaling WebSocket, ported from upstream's `server/ws-server.js`.
//!
//! The wire protocol is upstream's, but the server no longer believes what it is told:
//!
//! * Every control message is parsed into [`Control`], and every room id into its own type (see
//!   [`crate::room`]). Rooms are keyed by kind *and* id, so naming someone's IP as a public room,
//!   or the LAN room as a secret to delete, addresses nothing.
//! * A message is relayed only between two peers that are both in the room it names.
//! * Resources are bounded: connections per client, control messages per second, key guesses per
//!   client, message size, paired rooms per peer, and the bytes queued for each peer.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use rand::Rng;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha512};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::config::Config;
use crate::ip::{self, ClientAddr};
use crate::peer::{Outbox, Peer, PeerName};
use crate::room::{PairKey, PublicRoomId, RoomKey, RoomSecret, RoomType};

/// Upstream pings every second and drops a peer that has not ponged for five.
const PING_INTERVAL: Duration = Duration::from_secs(1);
const PING_TIMEOUT: Duration = Duration::from_secs(5);

/// Signaling messages (SDP offers, ICE candidates, room lists) are a few KiB at most.
const MAX_MESSAGE_BYTES: usize = 64 * 1024;
/// Under WS_FALLBACK, transfers travel through the server: 64 KB file chunks grow by a third in
/// base64, and a text message is sent whole.
const FALLBACK_MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;

/// Simultaneous connections per client address (per /64 for IPv6). Every browser tab is one.
const MAX_CONNECTIONS_PER_SOURCE: usize = 32;
const MAX_CONNECTIONS: usize = 10_000;

/// Room changes are broadcast to everyone in the room, so they are what a flood would amplify.
/// A client sends a handful when it connects and one per user action after that.
const CONTROL_BURST: f64 = 40.0;
const CONTROL_PER_SECOND: f64 = 5.0;

/// `rateLimitReached` in peer.js allows 10 key attempts per 10 seconds per *connection*, which
/// a second connection resets. Counted per client address here.
const KEY_ATTEMPTS: usize = 10;
const KEY_ATTEMPT_WINDOW: Duration = Duration::from_secs(10);

/// A pair key unlocks a pairing for whoever types it first, so it should not stay guessable
/// forever. Upstream keeps it until the offering device disconnects.
const PAIR_KEY_TTL: Duration = Duration::from_secs(10 * 60);

/// A device joins every room it is paired into on connect.
const MAX_ROOM_SECRETS_PER_PEER: usize = 256;

/// Transfer traffic that normally rides the WebRTC data channel. Relayed only under WS_FALLBACK.
const RELAYED_ON_FALLBACK: [&str; 11] = [
    "request",
    "header",
    "partition",
    "partition-received",
    "progress",
    "files-transfer-response",
    "file-transfer-complete",
    "message-transfer-complete",
    "text",
    "display-name-changed",
    "ws-chunk",
];

/// Every message a client may send that the server acts on itself.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum Control {
    JoinIpRoom,
    RoomSecrets {
        #[serde(rename = "roomSecrets")]
        room_secrets: Vec<String>,
    },
    RoomSecretsDeleted {
        #[serde(rename = "roomSecrets")]
        room_secrets: Vec<String>,
    },
    PairDeviceInitiate,
    PairDeviceJoin {
        #[serde(rename = "pairKey")]
        pair_key: String,
    },
    PairDeviceCancel,
    RegenerateRoomSecret {
        #[serde(rename = "roomSecret")]
        room_secret: String,
    },
    CreatePublicRoom,
    JoinPublicRoom {
        #[serde(rename = "publicRoomId")]
        public_room_id: String,
        #[serde(rename = "createIfInvalid", default)]
        create_if_invalid: Option<bool>,
    },
    LeavePublicRoom,
}

/// Where a relayed message is going. The rest of it is the peers' business and passes through.
#[derive(Debug, Deserialize)]
struct RelayTarget {
    to: Uuid,
    #[serde(rename = "roomType")]
    room_type: RoomType,
    #[serde(rename = "roomId")]
    room_id: Option<String>,
}

/// What the connection loop should do after a message.
#[derive(Debug, PartialEq, Eq)]
pub enum Flow {
    Continue,
    Pong,
    Disconnect,
}

/// Membership keeps join order so `peers` arrives in the order upstream's JS object iterated.
#[derive(Default)]
struct HubState {
    peers: HashMap<Uuid, Peer>,
    rooms: HashMap<RoomKey, Vec<Uuid>>,
    /// Pair key -> the secret it unlocks and the peer offering it.
    pair_keys: HashMap<PairKey, PairOffer>,
    connections: HashMap<IpAddr, usize>,
    total_connections: usize,
    key_attempts: HashMap<IpAddr, Vec<Instant>>,
}

struct PairOffer {
    room_secret: RoomSecret,
    creator: Uuid,
    created: Instant,
}

pub struct Hub {
    pub conf: Arc<Config>,
    /// Salts the peer-id hashes. Regenerated per process, as upstream's `hasher` password is.
    secret: [u8; 64],
    state: Mutex<HubState>,
}

/// Holds one of a client's connection slots until dropped, upgraded or not.
pub struct ConnectionSlot {
    hub: Arc<Hub>,
    source: IpAddr,
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        let mut state = self.hub.lock();
        state.total_connections -= 1;
        if let Some(count) = state.connections.get_mut(&self.source) {
            *count -= 1;
            if *count == 0 {
                state.connections.remove(&self.source);
            }
        }
    }
}

impl Hub {
    pub fn new(conf: Arc<Config>) -> Self {
        let mut secret = [0u8; 64];
        rand::rng().fill(&mut secret);
        Hub {
            conf,
            secret,
            state: Mutex::new(HubState::default()),
        }
    }

    /// The state is plain data, consistent after every statement that could panic, so a panic
    /// elsewhere must not take every later connection down with a poisoned lock.
    fn lock(&self) -> MutexGuard<'_, HubState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn max_message_bytes(&self) -> usize {
        if self.conf.ws_fallback {
            FALLBACK_MAX_MESSAGE_BYTES
        } else {
            MAX_MESSAGE_BYTES
        }
    }

    /// Enough for several maximal messages in flight, and for the room lists of a busy room.
    fn outbox_budget(&self) -> usize {
        (4 * self.max_message_bytes()).max(1024 * 1024)
    }

    /// Lets a reconnecting client keep its peer id without letting anyone claim an arbitrary one.
    fn peer_id_hash(&self, peer_id: &Uuid) -> String {
        let mut hasher = Sha512::new();
        hasher.update(self.secret);
        hasher.update(peer_id.as_bytes());
        hex::encode(hasher.finalize())
    }

    fn peer_id_hash_matches(&self, peer_id: &Uuid, claimed: &str) -> bool {
        let expected = self.peer_id_hash(peer_id);
        expected.len() == claimed.len()
            && expected
                .bytes()
                .zip(claimed.bytes())
                .fold(0u8, |diff, (a, b)| diff | (a ^ b))
                == 0
    }

    pub fn admit(self: &Arc<Self>, source: IpAddr) -> Option<ConnectionSlot> {
        let mut state = self.lock();
        let count = state.connections.get(&source).copied().unwrap_or(0);
        if count >= MAX_CONNECTIONS_PER_SOURCE || state.total_connections >= MAX_CONNECTIONS {
            return None;
        }
        state.connections.insert(source, count + 1);
        state.total_connections += 1;
        Some(ConnectionSlot {
            hub: self.clone(),
            source,
        })
    }

    /// Adds a connected peer. A peer id that is already connected is not shared: the newcomer
    /// gets a fresh one, so one connection's departure can never remove another's state.
    fn register(
        &self,
        requested: Uuid,
        addr: ClientAddr,
        rtc_supported: bool,
        user_agent: Option<&str>,
        outbox: Outbox,
    ) -> (Uuid, PeerName) {
        let mut state = self.lock();
        let mut id = requested;
        while state.peers.contains_key(&id) {
            id = Uuid::new_v4();
        }
        let name = PeerName::new(&id, user_agent);
        state.peers.insert(
            id,
            Peer::new(id, addr, rtc_supported, name.clone(), outbox, CONTROL_BURST),
        );
        (id, name)
    }

    fn send_to(&self, peer_id: &Uuid, message: &Value) {
        self.lock().send(peer_id, message);
    }

    pub fn handle_text(&self, peer_id: &Uuid, text: &str) -> Flow {
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            tracing::debug!(%peer_id, "ignoring malformed JSON");
            return Flow::Continue;
        };
        let Some(kind) = value.get("type").and_then(Value::as_str) else {
            tracing::debug!(%peer_id, "ignoring message without a type");
            return Flow::Continue;
        };

        match kind {
            "pong" => return Flow::Pong,
            "disconnect" => return Flow::Disconnect,
            "signal" => {
                self.relay(peer_id, value);
                return Flow::Continue;
            }
            kind if RELAYED_ON_FALLBACK.contains(&kind) => {
                if self.conf.ws_fallback {
                    self.relay(peer_id, value);
                } else {
                    tracing::debug!(kind, "websocket fallback is not activated on this instance");
                }
                return Flow::Continue;
            }
            _ => {}
        }

        let control = match Control::deserialize(&value) {
            Ok(control) => control,
            Err(err) => {
                tracing::debug!(%peer_id, %err, "ignoring unknown or malformed message");
                return Flow::Continue;
            }
        };

        let mut state = self.lock();
        let allowed = state
            .peers
            .get_mut(peer_id)
            .is_some_and(|peer| peer.take_control_token(CONTROL_BURST, CONTROL_PER_SECOND));
        if !allowed {
            tracing::debug!(%peer_id, "control message rate exceeded, message dropped");
            return Flow::Continue;
        }

        state.control(peer_id, control);
        Flow::Continue
    }

    /// `_signalAndRelay`: hand the message to `to`, stamped with the sender's identity, if and
    /// only if both are in the room the message names.
    fn relay(&self, sender_id: &Uuid, mut message: Value) {
        let Ok(target) = RelayTarget::deserialize(&message) else {
            tracing::debug!(%sender_id, "ignoring relay without a valid target");
            return;
        };
        if target.to == *sender_id {
            return;
        }

        let state = self.lock();
        let Some(sender) = state.peers.get(sender_id) else {
            return;
        };

        let room_id = target.room_id.as_deref().unwrap_or_default();
        let key = match target.room_type {
            // The sender's own IP room; whatever `roomId` says is irrelevant.
            RoomType::Ip => Some(RoomKey::Ip(sender.addr.room.clone())),
            RoomType::Secret => RoomSecret::parse(room_id).map(RoomKey::Secret),
            RoomType::Public => PublicRoomId::parse(room_id).map(RoomKey::Public),
        };
        let shared = key
            .and_then(|key| state.rooms.get(&key))
            .is_some_and(|members| members.contains(sender_id) && members.contains(&target.to));
        if !shared {
            tracing::debug!(%sender_id, "relay between peers that share no such room refused");
            return;
        }

        let sender_info = json!({ "id": sender.id, "rtcSupported": sender.rtc_supported });
        if let Some(object) = message.as_object_mut() {
            object.remove("to");
            object.insert("sender".into(), sender_info);
        }
        state.send(&target.to, &message);
    }

    /// Everything a peer is part of falls away together when the socket closes.
    fn disconnect(&self, peer_id: &Uuid) {
        let mut state = self.lock();

        if let Some(pair_key) = state.peers.get(peer_id).and_then(|p| p.pair_key.clone()) {
            state.remove_pair_key(&pair_key);
        }

        if let Some(room) = state.peers.get(peer_id).map(|p| p.addr.room.clone()) {
            state.leave_room(peer_id, &RoomKey::Ip(room), true);
        }

        for secret in state
            .peers
            .get(peer_id)
            .map(|p| p.room_secrets.clone())
            .unwrap_or_default()
        {
            state.leave_secret_room(peer_id, &secret, true);
        }

        state.leave_public_room(peer_id, true);
        state.peers.remove(peer_id);
    }
}

impl HubState {
    fn send(&self, peer_id: &Uuid, message: &Value) {
        if let Some(peer) = self.peers.get(peer_id) {
            peer.send(message);
        }
    }

    fn control(&mut self, peer_id: &Uuid, control: Control) {
        match control {
            Control::JoinIpRoom => {
                if let Some(room) = self.peers.get(peer_id).map(|p| p.addr.room.clone()) {
                    self.join_room(peer_id, RoomKey::Ip(room));
                }
            }
            Control::RoomSecrets { room_secrets } => self.on_room_secrets(peer_id, &room_secrets),
            Control::RoomSecretsDeleted { room_secrets } => {
                // Knowing a 256 character secret is what being paired means, so knowing it is
                // enough to unpair. What matters is that only secret rooms can be named here.
                for secret in room_secrets.iter().filter_map(|s| RoomSecret::parse(s)) {
                    self.delete_secret_room(&secret);
                }
            }
            Control::PairDeviceInitiate => self.on_pair_device_initiate(peer_id),
            Control::PairDeviceJoin { pair_key } => self.on_pair_device_join(peer_id, &pair_key),
            Control::PairDeviceCancel => self.on_pair_device_cancel(peer_id),
            Control::RegenerateRoomSecret { room_secret } => {
                self.on_regenerate_room_secret(peer_id, &room_secret)
            }
            Control::CreatePublicRoom => self.on_create_public_room(peer_id),
            Control::JoinPublicRoom {
                public_room_id,
                create_if_invalid,
            } => self.on_join_public_room(
                peer_id,
                &public_room_id,
                create_if_invalid.unwrap_or(false),
            ),
            Control::LeavePublicRoom => {
                self.leave_public_room(peer_id, true);
                self.send(peer_id, &json!({ "type": "public-room-left" }));
            }
        }
    }

    /// Counts a guess at a pair key or public room id against the client's address, across all
    /// of its connections.
    fn key_attempt_allowed(&mut self, peer_id: &Uuid) -> bool {
        let Some(source) = self.peers.get(peer_id).map(|p| p.addr.source()) else {
            return false;
        };
        let now = Instant::now();
        let fresh = |at: &Instant| now.duration_since(*at) < KEY_ATTEMPT_WINDOW;

        if self.key_attempts.len() > 1024 {
            self.key_attempts
                .retain(|_, attempts| attempts.iter().any(fresh));
        }

        let attempts = self.key_attempts.entry(source).or_default();
        attempts.retain(fresh);
        if attempts.len() >= KEY_ATTEMPTS {
            return false;
        }
        attempts.push(now);
        true
    }

    fn on_room_secrets(&mut self, peer_id: &Uuid, raw: &[String]) {
        for secret in raw.iter().filter_map(|s| RoomSecret::parse(s)) {
            let Some(peer) = self.peers.get(peer_id) else {
                return;
            };
            if peer.room_secrets.len() >= MAX_ROOM_SECRETS_PER_PEER
                && !peer.room_secrets.contains(&secret)
            {
                tracing::debug!(%peer_id, "paired room limit reached");
                return;
            }
            self.join_secret_room(peer_id, &secret);
        }
    }

    fn on_pair_device_initiate(&mut self, peer_id: &Uuid) {
        let room_secret = RoomSecret::generate();
        let pair_key = self.create_pair_key(peer_id, &room_secret);

        if let Some(previous) = self.peers.get(peer_id).and_then(|p| p.pair_key.clone()) {
            self.remove_pair_key(&previous);
        }
        if let Some(peer) = self.peers.get_mut(peer_id) {
            peer.pair_key = Some(pair_key.clone());
            peer.send(&json!({
                "type": "pair-device-initiated",
                "roomSecret": room_secret.as_str(),
                "pairKey": pair_key.as_str(),
            }));
        }

        self.join_secret_room(peer_id, &room_secret);
    }

    fn on_pair_device_join(&mut self, peer_id: &Uuid, raw_key: &str) {
        if !self.key_attempt_allowed(peer_id) {
            self.send(peer_id, &json!({ "type": "join-key-rate-limit" }));
            return;
        }

        let offer = PairKey::parse(raw_key).and_then(|key| {
            let offer = self.pair_keys.get(&key)?;
            Some((key, offer.room_secret.clone(), offer.creator, offer.created))
        });
        let Some((key, room_secret, creator, created)) = offer else {
            self.send(peer_id, &json!({ "type": "pair-device-join-key-invalid" }));
            return;
        };
        if created.elapsed() > PAIR_KEY_TTL {
            self.remove_pair_key(&key);
        }
        if created.elapsed() > PAIR_KEY_TTL || creator == *peer_id {
            self.send(peer_id, &json!({ "type": "pair-device-join-key-invalid" }));
            return;
        }

        self.remove_pair_key(&key);

        self.send(
            peer_id,
            &json!({
                "type": "pair-device-joined",
                "roomSecret": room_secret.as_str(),
                "peerId": creator,
            }),
        );
        self.send(
            &creator,
            &json!({
                "type": "pair-device-joined",
                "roomSecret": room_secret.as_str(),
                "peerId": peer_id,
            }),
        );

        self.join_secret_room(peer_id, &room_secret);

        // A device that was itself offering a key stops offering it once it pairs.
        if let Some(own_key) = self.peers.get(peer_id).and_then(|p| p.pair_key.clone()) {
            self.remove_pair_key(&own_key);
        }
    }

    fn on_pair_device_cancel(&mut self, peer_id: &Uuid) {
        let Some(pair_key) = self.peers.get(peer_id).and_then(|p| p.pair_key.clone()) else {
            return;
        };

        self.remove_pair_key(&pair_key);
        self.send(
            peer_id,
            &json!({ "type": "pair-device-canceled", "pairKey": pair_key.as_str() }),
        );
    }

    /// Replaces a pair's secret. Only a member of that paired room may ask, which the client
    /// always is: it regenerates legacy 64 character secrets while connected to its peer.
    fn on_regenerate_room_secret(&mut self, peer_id: &Uuid, raw: &str) {
        let Some(old_secret) = RoomSecret::parse(raw) else {
            return;
        };
        let key = RoomKey::Secret(old_secret.clone());
        let is_member = self
            .rooms
            .get(&key)
            .is_some_and(|members| members.contains(peer_id));
        if !is_member {
            tracing::debug!(%peer_id, "regeneration of a room the peer is not in refused");
            return;
        }

        let Some(members) = self.rooms.remove(&key) else {
            return;
        };
        let new_secret = RoomSecret::generate();
        let notice = json!({
            "type": "room-secret-regenerated",
            "oldRoomSecret": old_secret.as_str(),
            "newRoomSecret": new_secret.as_str(),
        });

        for member_id in members {
            if let Some(peer) = self.peers.get_mut(&member_id) {
                peer.send(&notice);
                peer.remove_room_secret(&old_secret);
            }
        }
    }

    fn on_create_public_room(&mut self, peer_id: &Uuid) {
        let mut room_id = PublicRoomId::generate();
        while self.rooms.contains_key(&RoomKey::Public(room_id.clone())) {
            room_id = PublicRoomId::generate();
        }

        self.send(
            peer_id,
            &json!({ "type": "public-room-created", "roomId": room_id.as_str() }),
        );
        self.join_public_room(peer_id, room_id);
    }

    fn on_join_public_room(&mut self, peer_id: &Uuid, raw: &str, create_if_invalid: bool) {
        if !self.key_attempt_allowed(peer_id) {
            self.send(peer_id, &json!({ "type": "join-key-rate-limit" }));
            return;
        }

        let room_id = PublicRoomId::parse(raw).filter(|id| {
            create_if_invalid || self.rooms.contains_key(&RoomKey::Public(id.clone()))
        });
        let Some(room_id) = room_id else {
            self.send(
                peer_id,
                &json!({ "type": "public-room-id-invalid", "publicRoomId": raw }),
            );
            return;
        };

        self.join_public_room(peer_id, room_id);
    }

    fn join_secret_room(&mut self, peer_id: &Uuid, room_secret: &RoomSecret) {
        self.join_room(peer_id, RoomKey::Secret(room_secret.clone()));
        if let Some(peer) = self.peers.get_mut(peer_id) {
            peer.add_room_secret(room_secret);
        }
    }

    fn leave_secret_room(&mut self, peer_id: &Uuid, room_secret: &RoomSecret, disconnect: bool) {
        self.leave_room(peer_id, &RoomKey::Secret(room_secret.clone()), disconnect);
        if let Some(peer) = self.peers.get_mut(peer_id) {
            peer.remove_room_secret(room_secret);
        }
    }

    fn delete_secret_room(&mut self, room_secret: &RoomSecret) {
        let Some(members) = self
            .rooms
            .get(&RoomKey::Secret(room_secret.clone()))
            .cloned()
        else {
            return;
        };

        let notice = json!({ "type": "secret-room-deleted", "roomSecret": room_secret.as_str() });
        for member_id in members {
            self.leave_secret_room(&member_id, room_secret, true);
            self.send(&member_id, &notice);
        }
    }

    /// A peer is only ever in one public room.
    fn join_public_room(&mut self, peer_id: &Uuid, room_id: PublicRoomId) {
        self.leave_public_room(peer_id, false);
        self.join_room(peer_id, RoomKey::Public(room_id.clone()));
        if let Some(peer) = self.peers.get_mut(peer_id) {
            peer.public_room = Some(room_id);
        }
    }

    fn leave_public_room(&mut self, peer_id: &Uuid, disconnect: bool) {
        let Some(room_id) = self.peers.get(peer_id).and_then(|p| p.public_room.clone()) else {
            return;
        };

        self.leave_room(peer_id, &RoomKey::Public(room_id), disconnect);
        if let Some(peer) = self.peers.get_mut(peer_id) {
            peer.public_room = None;
        }
    }

    fn create_pair_key(&mut self, creator: &Uuid, room_secret: &RoomSecret) -> PairKey {
        self.pair_keys
            .retain(|_, offer| offer.created.elapsed() <= PAIR_KEY_TTL);

        let mut key = PairKey::generate();
        while self.pair_keys.contains_key(&key) {
            key = PairKey::generate();
        }

        self.pair_keys.insert(
            key.clone(),
            PairOffer {
                room_secret: room_secret.clone(),
                creator: *creator,
                created: Instant::now(),
            },
        );
        key
    }

    fn remove_pair_key(&mut self, pair_key: &PairKey) {
        if let Some(offer) = self.pair_keys.remove(pair_key) {
            if let Some(creator) = self.peers.get_mut(&offer.creator) {
                if creator.pair_key.as_ref() == Some(pair_key) {
                    creator.pair_key = None;
                }
            }
        }
    }

    fn join_room(&mut self, peer_id: &Uuid, key: RoomKey) {
        // Re-joining leaves first, so other peers never see `peer-left` after `peer-joined`.
        if self.rooms.get(&key).is_some_and(|m| m.contains(peer_id)) {
            self.leave_room(peer_id, &key, false);
        }

        // The first peer in still gets `peers: []`.
        self.notify_peers(peer_id, &key);
        self.rooms.entry(key).or_default().push(*peer_id);
    }

    fn leave_room(&mut self, peer_id: &Uuid, key: &RoomKey, disconnect: bool) {
        let Some(members) = self.rooms.get_mut(key) else {
            return;
        };
        let Some(index) = members.iter().position(|id| id == peer_id) else {
            return;
        };
        members.remove(index);

        if members.is_empty() {
            self.rooms.remove(key);
            return;
        }

        let message = json!({
            "type": "peer-left",
            "peerId": peer_id,
            "roomType": key.room_type().as_str(),
            "roomId": key.id(),
            "disconnect": disconnect,
        });

        for other_id in &self.rooms[key] {
            self.send(other_id, &message);
        }
    }

    /// Tells the room about the newcomer, then tells the newcomer about the room.
    fn notify_peers(&self, peer_id: &Uuid, key: &RoomKey) {
        let Some(peer) = self.peers.get(peer_id) else {
            return;
        };

        let joined = json!({
            "type": "peer-joined",
            "peer": peer.info(),
            "roomType": key.room_type().as_str(),
            "roomId": key.id(),
        });

        let mut others = Vec::new();
        for other_id in self.rooms.get(key).into_iter().flatten() {
            if other_id == peer_id {
                continue;
            }
            if let Some(other) = self.peers.get(other_id) {
                other.send(&joined);
                others.push(other.info());
            }
        }

        peer.send(&json!({
            "type": "peers",
            "peers": others,
            "roomType": key.room_type().as_str(),
            "roomId": key.id(),
        }));
    }
}

#[derive(Debug, Deserialize)]
pub struct WsQuery {
    peer_id: Option<String>,
    peer_id_hash: Option<String>,
    webrtc_supported: Option<String>,
}

pub async fn handler(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Query(query): Query<WsQuery>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let client = match ip::resolve(&headers, addr.ip(), &hub.conf) {
        Ok(client) => client,
        Err(err) => {
            static REPORTED: AtomicBool = AtomicBool::new(false);
            if !REPORTED.swap(true, Ordering::Relaxed) {
                tracing::error!("refusing connections: {err}");
            }
            return (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response();
        }
    };

    let Some(slot) = hub.admit(client.source()) else {
        tracing::debug!(source = %client.source(), "connection limit reached");
        return (StatusCode::TOO_MANY_REQUESTS, "too many connections").into_response();
    };

    let user_agent = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    // Reuse the client's peer id only when it can prove the server issued it.
    let id = query
        .peer_id
        .as_deref()
        .and_then(|id| Uuid::parse_str(id).ok())
        .filter(|id| {
            query
                .peer_id_hash
                .as_deref()
                .is_some_and(|hash| hub.peer_id_hash_matches(id, hash))
        })
        .unwrap_or_else(Uuid::new_v4);

    let rtc_supported = query.webrtc_supported.as_deref() == Some("true");
    let max = hub.max_message_bytes();

    upgrade
        .max_message_size(max)
        .max_frame_size(max)
        .on_upgrade(move |socket| {
            connection(hub, slot, socket, id, client, rtc_supported, user_agent)
        })
}

async fn connection(
    hub: Arc<Hub>,
    _slot: ConnectionSlot,
    socket: WebSocket,
    requested_id: Uuid,
    client: ClientAddr,
    rtc_supported: bool,
    user_agent: Option<String>,
) {
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let (outbox, sent) = Outbox::new(tx, hub.outbox_budget());

    let (id, name) = hub.register(
        requested_id,
        client,
        rtc_supported,
        user_agent.as_deref(),
        outbox,
    );
    tracing::debug!(%id, display_name = %name.display_name, "peer connected");

    // One task owns the sink; everything else queues through the peer's outbox.
    let writer = tokio::spawn(async move {
        while let Some(text) = rx.recv().await {
            let len = text.len();
            let result = sink.send(Message::Text(text.into())).await;
            sent.done(len);
            if result.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });

    hub.send_to(
        &id,
        &json!({
            "type": "ws-config",
            "wsConfig": {
                "rtcConfig": hub.conf.rtc_config,
                "wsFallback": hub.conf.ws_fallback,
            }
        }),
    );

    hub.send_to(
        &id,
        &json!({
            "type": "display-name",
            "displayName": name.display_name,
            "deviceName": name.device_name,
            "peerId": id,
            "peerIdHash": hub.peer_id_hash(&id),
        }),
    );

    let mut ping = tokio::time::interval(PING_INTERVAL);
    let mut last_pong = tokio::time::Instant::now();

    loop {
        tokio::select! {
            _ = ping.tick() => {
                if last_pong.elapsed() > PING_TIMEOUT {
                    tracing::debug!(%id, "peer unresponsive, disconnecting");
                    break;
                }
                hub.send_to(&id, &json!({ "type": "ping" }));
            }
            incoming = stream.next() => {
                let Some(Ok(message)) = incoming else { break };
                match message {
                    Message::Text(text) => match hub.handle_text(&id, &text) {
                        Flow::Continue => {}
                        Flow::Pong => last_pong = tokio::time::Instant::now(),
                        Flow::Disconnect => break,
                    },
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }

    hub.disconnect(&id);
    writer.abort();
    tracing::debug!(%id, "peer disconnected");
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderMap;
    use tokio::sync::mpsc::UnboundedReceiver;

    fn hub_with(conf: Config) -> Arc<Hub> {
        Arc::new(Hub::new(Arc::new(conf)))
    }

    fn hub() -> Arc<Hub> {
        hub_with(Config::for_tests())
    }

    struct TestPeer {
        id: Uuid,
        rx: UnboundedReceiver<String>,
    }

    impl TestPeer {
        fn received(&mut self) -> Vec<Value> {
            let mut messages = Vec::new();
            while let Ok(text) = self.rx.try_recv() {
                messages.push(serde_json::from_str(&text).unwrap());
            }
            messages
        }

        fn received_types(&mut self) -> Vec<String> {
            self.received()
                .iter()
                .map(|m| m["type"].as_str().unwrap().to_string())
                .collect()
        }
    }

    fn connect(hub: &Hub, socket_ip: &str) -> TestPeer {
        connect_as(hub, socket_ip, Uuid::new_v4())
    }

    fn connect_as(hub: &Hub, socket_ip: &str, requested: Uuid) -> TestPeer {
        let addr = ip::resolve(&HeaderMap::new(), socket_ip.parse().unwrap(), &hub.conf).unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        let (outbox, _sent) = Outbox::new(tx, hub.outbox_budget());
        let (id, _) = hub.register(requested, addr, true, None, outbox);
        TestPeer { id, rx }
    }

    fn send(hub: &Hub, peer: &TestPeer, message: Value) -> Flow {
        hub.handle_text(&peer.id, &message.to_string())
    }

    fn secret(c: char) -> String {
        c.to_string().repeat(256)
    }

    #[test]
    fn control_messages_tolerate_extra_fields() {
        let parsed: Control =
            serde_json::from_value(json!({ "type": "pair-device-initiate", "x": 1 })).unwrap();
        assert!(matches!(parsed, Control::PairDeviceInitiate));
        let parsed: Control =
            serde_json::from_value(json!({ "type": "join-public-room", "publicRoomId": "abcde" }))
                .unwrap();
        assert!(matches!(
            parsed,
            Control::JoinPublicRoom {
                create_if_invalid: None,
                ..
            }
        ));
    }

    #[test]
    fn malformed_input_is_ignored() {
        let hub = hub();
        let mut a = connect(&hub, "198.51.100.7");
        for text in [
            "",
            "null",
            "[]",
            "42",
            r#"{"type":null}"#,
            r#"{"type":"room-secrets"}"#,
            r#"{"type":"room-secrets","roomSecrets":"abc"}"#,
            r#"{"type":"room-secrets-deleted","roomSecrets":[1,{}]}"#,
            r#"{"type":"pair-device-join","pairKey":"__proto__"}"#,
            r#"{"type":"join-public-room","publicRoomId":{"__proto__":1}}"#,
            r#"{"type":"regenerate-room-secret"}"#,
            r#"{"type":"signal","to":"nope"}"#,
        ] {
            assert_eq!(hub.handle_text(&a.id, text), Flow::Continue, "{text}");
        }
        let types = a.received_types();
        assert!(
            types
                .iter()
                .all(|t| t == "pair-device-join-key-invalid" || t == "public-room-id-invalid"),
            "{types:?}"
        );
    }

    #[test]
    fn a_public_room_cannot_be_named_after_an_ip_room() {
        let hub = hub();
        let mut victim = connect(&hub, "198.51.100.7");
        let mut lan = connect(&hub, "192.168.1.5");
        let mut outsider = connect(&hub, "203.0.113.9");
        send(&hub, &victim, json!({ "type": "join-ip-room" }));
        send(&hub, &lan, json!({ "type": "join-ip-room" }));
        victim.received();
        lan.received();

        for name in ["198.51.100.7", "127.0.0.1"] {
            send(
                &hub,
                &outsider,
                json!({ "type": "join-public-room", "publicRoomId": name, "createIfInvalid": true }),
            );
        }

        assert_eq!(
            outsider.received_types(),
            ["public-room-id-invalid", "public-room-id-invalid"]
        );
        assert!(victim.received().is_empty());
        assert!(lan.received().is_empty());
    }

    #[test]
    fn non_secret_rooms_cannot_be_deleted_or_regenerated() {
        let hub = hub();
        let mut a = connect(&hub, "192.168.1.5");
        let mut b = connect(&hub, "10.0.0.2");
        let outsider = connect(&hub, "203.0.113.9");
        send(&hub, &a, json!({ "type": "join-ip-room" }));
        send(&hub, &b, json!({ "type": "join-ip-room" }));
        send(&hub, &a, json!({ "type": "create-public-room" }));
        let room_id = a.received().last().unwrap()["roomId"]
            .as_str()
            .unwrap()
            .to_string();
        b.received();

        for target in ["127.0.0.1", room_id.as_str()] {
            send(
                &hub,
                &outsider,
                json!({ "type": "room-secrets-deleted", "roomSecrets": [target] }),
            );
            send(
                &hub,
                &outsider,
                json!({ "type": "regenerate-room-secret", "roomSecret": target }),
            );
        }

        assert!(a.received().is_empty());
        assert!(b.received().is_empty());
        let lan = RoomKey::Ip(a_room(&hub, &a));
        assert_eq!(hub.lock().rooms[&lan], vec![a.id, b.id]);
    }

    fn a_room(hub: &Hub, peer: &TestPeer) -> crate::room::IpRoom {
        hub.lock().peers[&peer.id].addr.room.clone()
    }

    #[test]
    fn regeneration_needs_membership() {
        let hub = hub();
        let mut a = connect(&hub, "198.51.100.7");
        let mut b = connect(&hub, "203.0.113.9");
        let mut stranger = connect(&hub, "192.0.2.1");
        let s = secret('s');
        send(
            &hub,
            &a,
            json!({ "type": "room-secrets", "roomSecrets": [s] }),
        );
        send(
            &hub,
            &b,
            json!({ "type": "room-secrets", "roomSecrets": [s] }),
        );
        a.received();
        b.received();

        send(
            &hub,
            &stranger,
            json!({ "type": "regenerate-room-secret", "roomSecret": s }),
        );
        assert!(a.received().is_empty());
        assert!(stranger.received().is_empty());

        send(
            &hub,
            &a,
            json!({ "type": "regenerate-room-secret", "roomSecret": s }),
        );
        assert_eq!(a.received_types(), ["room-secret-regenerated"]);
        assert_eq!(b.received_types(), ["room-secret-regenerated"]);
    }

    #[test]
    fn relay_needs_sender_and_recipient_in_the_named_room() {
        let hub = hub();
        let mut a = connect(&hub, "198.51.100.7");
        let b = connect(&hub, "203.0.113.9");
        send(&hub, &a, json!({ "type": "join-ip-room" }));
        send(
            &hub,
            &a,
            json!({ "type": "join-public-room", "publicRoomId": "abcde", "createIfInvalid": true }),
        );
        a.received();

        // b is in neither of a's rooms.
        for (room_type, room_id) in [("public-id", "abcde"), ("ip", "198.51.100.7")] {
            send(
                &hub,
                &b,
                json!({ "type": "signal", "to": a.id, "roomType": room_type, "roomId": room_id }),
            );
        }
        assert!(a.received().is_empty());

        // Once b joins the public room, the relay goes through, stamped with b's identity.
        send(
            &hub,
            &b,
            json!({ "type": "join-public-room", "publicRoomId": "ABCDE" }),
        );
        a.received();
        send(
            &hub,
            &b,
            json!({
                "type": "signal", "to": a.id, "roomType": "public-id", "roomId": "abcde",
                "sender": { "id": "forged" }, "sdp": "x",
            }),
        );
        let relayed = a.received();
        assert_eq!(relayed.len(), 1);
        assert_eq!(relayed[0]["sender"]["id"], json!(b.id));
        assert_eq!(relayed[0]["sdp"], "x");
        assert!(relayed[0].get("to").is_none());
    }

    #[test]
    fn fallback_traffic_is_only_relayed_when_enabled() {
        let hub = hub();
        let mut a = connect(&hub, "198.51.100.7");
        let b = connect(&hub, "198.51.100.7");
        send(&hub, &a, json!({ "type": "join-ip-room" }));
        send(&hub, &b, json!({ "type": "join-ip-room" }));
        a.received();
        send(
            &hub,
            &b,
            json!({ "type": "ws-chunk", "to": a.id, "roomType": "ip", "chunk": "x" }),
        );
        assert!(a.received().is_empty());

        let mut conf = Config::for_tests();
        conf.ws_fallback = true;
        let hub = hub_with(conf);
        let mut a = connect(&hub, "198.51.100.7");
        let b = connect(&hub, "198.51.100.7");
        send(&hub, &a, json!({ "type": "join-ip-room" }));
        send(&hub, &b, json!({ "type": "join-ip-room" }));
        a.received();
        send(
            &hub,
            &b,
            json!({ "type": "ws-chunk", "to": a.id, "roomType": "ip", "chunk": "x" }),
        );
        assert_eq!(a.received_types(), ["ws-chunk"]);
    }

    #[test]
    fn pairing_works_and_keys_expire() {
        let hub = hub();
        let mut a = connect(&hub, "198.51.100.7");
        let mut b = connect(&hub, "203.0.113.9");

        send(&hub, &a, json!({ "type": "pair-device-initiate" }));
        let initiated = a
            .received()
            .into_iter()
            .find(|m| m["type"] == "pair-device-initiated")
            .unwrap();
        let key = initiated["pairKey"].as_str().unwrap().to_string();

        send(
            &hub,
            &b,
            json!({ "type": "pair-device-join", "pairKey": key }),
        );
        let joined: Vec<_> = b
            .received()
            .into_iter()
            .filter(|m| m["type"] == "pair-device-joined")
            .collect();
        assert_eq!(joined[0]["roomSecret"], initiated["roomSecret"]);
        assert!(a
            .received_types()
            .contains(&"pair-device-joined".to_string()));

        // A key is single use.
        let mut c = connect(&hub, "192.0.2.1");
        send(
            &hub,
            &c,
            json!({ "type": "pair-device-join", "pairKey": key }),
        );
        assert_eq!(c.received_types(), ["pair-device-join-key-invalid"]);

        // And it expires.
        send(&hub, &a, json!({ "type": "pair-device-initiate" }));
        let initiated = a
            .received()
            .into_iter()
            .find(|m| m["type"] == "pair-device-initiated")
            .unwrap();
        let key = PairKey::parse(initiated["pairKey"].as_str().unwrap()).unwrap();
        hub.lock().pair_keys.get_mut(&key).unwrap().created -=
            PAIR_KEY_TTL + Duration::from_secs(1);
        send(
            &hub,
            &c,
            json!({ "type": "pair-device-join", "pairKey": key.as_str() }),
        );
        assert_eq!(c.received_types(), ["pair-device-join-key-invalid"]);
        assert!(hub.lock().pair_keys.is_empty());
    }

    #[test]
    fn key_guesses_are_limited_per_address_across_connections() {
        let hub = hub();
        let mut first = connect(&hub, "203.0.113.9");
        let mut second = connect(&hub, "203.0.113.9");
        for _ in 0..KEY_ATTEMPTS {
            send(
                &hub,
                &first,
                json!({ "type": "pair-device-join", "pairKey": "000000" }),
            );
        }
        assert!(!first
            .received_types()
            .contains(&"join-key-rate-limit".to_string()));

        send(
            &hub,
            &second,
            json!({ "type": "pair-device-join", "pairKey": "000000" }),
        );
        send(
            &hub,
            &second,
            json!({ "type": "join-public-room", "publicRoomId": "abcde" }),
        );
        assert_eq!(
            second.received_types(),
            ["join-key-rate-limit", "join-key-rate-limit"]
        );

        // Somebody else is unaffected.
        let mut other = connect(&hub, "198.51.100.7");
        send(
            &hub,
            &other,
            json!({ "type": "pair-device-join", "pairKey": "000000" }),
        );
        assert_eq!(other.received_types(), ["pair-device-join-key-invalid"]);
    }

    #[test]
    fn control_floods_are_throttled() {
        let hub = hub();
        let a = connect(&hub, "198.51.100.7");
        let mut b = connect(&hub, "198.51.100.7");
        send(&hub, &b, json!({ "type": "join-ip-room" }));
        b.received();

        for _ in 0..1000 {
            send(&hub, &a, json!({ "type": "join-ip-room" }));
        }
        // Each accepted re-join costs b a peer-left and a peer-joined.
        let seen = b.received().len();
        assert!(seen <= 2 * (CONTROL_BURST as usize + 1), "{seen}");
    }

    #[test]
    fn paired_rooms_per_peer_are_capped() {
        let hub = hub();
        let a = connect(&hub, "198.51.100.7");
        let secrets: Vec<String> = (0..MAX_ROOM_SECRETS_PER_PEER + 10)
            .map(|i| format!("{i:0>64}"))
            .collect();
        send(
            &hub,
            &a,
            json!({ "type": "room-secrets", "roomSecrets": secrets }),
        );
        assert_eq!(
            hub.lock().peers[&a.id].room_secrets.len(),
            MAX_ROOM_SECRETS_PER_PEER
        );
    }

    #[test]
    fn a_connected_peer_id_is_not_shared() {
        let hub = hub();
        let a = connect(&hub, "198.51.100.7");
        let b = connect_as(&hub, "198.51.100.7", a.id);
        assert_ne!(a.id, b.id);

        hub.disconnect(&b.id);
        assert!(hub.lock().peers.contains_key(&a.id));
    }

    #[test]
    fn connections_are_limited_per_source() {
        let hub = hub();
        let source: IpAddr = "203.0.113.9".parse().unwrap();
        let slots: Vec<_> = (0..MAX_CONNECTIONS_PER_SOURCE)
            .map(|_| hub.admit(source).unwrap())
            .collect();
        assert!(hub.admit(source).is_none());
        assert!(hub.admit("198.51.100.7".parse().unwrap()).is_some());

        drop(slots);
        let slot = hub.admit(source);
        assert!(slot.is_some());
        assert_eq!(hub.lock().total_connections, 1);
        drop(slot);
        assert_eq!(hub.lock().total_connections, 0);
        assert!(hub.lock().connections.is_empty());
    }

    #[test]
    fn outboxes_drop_past_their_budget() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (outbox, sent) = Outbox::new(tx, 10);
        assert!(outbox.send("12345".into()));
        assert!(outbox.send("12345".into()));
        assert!(!outbox.send("1".into()));

        let first = rx.try_recv().unwrap();
        sent.done(first.len());
        assert!(outbox.send("12345".into()));
    }

    #[test]
    fn peer_id_hashes_must_match_exactly() {
        let hub = hub();
        let id = Uuid::new_v4();
        let hash = hub.peer_id_hash(&id);
        assert!(hub.peer_id_hash_matches(&id, &hash));
        assert!(!hub.peer_id_hash_matches(&id, &hash[1..]));
        assert!(!hub.peer_id_hash_matches(&Uuid::new_v4(), &hash));
    }
}
