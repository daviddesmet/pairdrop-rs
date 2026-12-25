//! Room identifiers, parsed from what clients send.
//!
//! Upstream keeps every room in one map keyed by a bare string, so an IP address, a pairing secret
//! and a public room id are interchangeable: a client could "join the public room" named after
//! someone's IP address and land in their IP room, or "delete the secret room" called
//! `127.0.0.1` and empty the LAN room. Here each kind of id is its own type that can only be built
//! by its parser (IP rooms: only by the server), and rooms are keyed by [`RoomKey`], so ids of
//! different kinds can never be confused, whatever a client sends.

use serde::{Deserialize, Serialize};

use crate::random;

/// The `roomType` a client names on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RoomType {
    #[serde(rename = "ip")]
    Ip,
    #[serde(rename = "secret")]
    Secret,
    #[serde(rename = "public-id")]
    Public,
}

impl RoomType {
    pub fn as_str(self) -> &'static str {
        match self {
            RoomType::Ip => "ip",
            RoomType::Secret => "secret",
            RoomType::Public => "public-id",
        }
    }
}

/// The room everyone behind one address shares. Only [`crate::ip`] creates these, from the
/// connection itself, never from anything in a message.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IpRoom(String);

impl IpRoom {
    pub(crate) fn from_resolved(id: String) -> Self {
        IpRoom(id)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The shared secret of two paired devices.
///
/// The server issues 256 characters; devices paired before v1.7 still hold 64. Both come from a
/// printable ASCII alphabet, so anything else is not a secret this server could have issued.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RoomSecret(String);

impl RoomSecret {
    pub fn parse(raw: &str) -> Option<Self> {
        let printable = raw.bytes().all(|b| b.is_ascii_graphic());
        ((64..=256).contains(&raw.len()) && printable).then(|| RoomSecret(raw.to_owned()))
    }

    pub fn generate() -> Self {
        RoomSecret(random::room_secret())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Five letters, case-insensitive: people read these off one screen and type them on another.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PublicRoomId(String);

impl PublicRoomId {
    pub fn parse(raw: &str) -> Option<Self> {
        (raw.len() == 5 && raw.bytes().all(|b| b.is_ascii_alphabetic()))
            .then(|| PublicRoomId(raw.to_ascii_lowercase()))
    }

    pub fn generate() -> Self {
        PublicRoomId(random::public_room_id())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Six digits, leading zeros included.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PairKey(String);

impl PairKey {
    pub fn parse(raw: &str) -> Option<Self> {
        (raw.len() == 6 && raw.bytes().all(|b| b.is_ascii_digit())).then(|| PairKey(raw.to_owned()))
    }

    pub fn generate() -> Self {
        PairKey(random::pair_key())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What the server keys rooms by: the kind of room together with its id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RoomKey {
    Ip(IpRoom),
    Secret(RoomSecret),
    Public(PublicRoomId),
}

impl RoomKey {
    pub fn room_type(&self) -> RoomType {
        match self {
            RoomKey::Ip(_) => RoomType::Ip,
            RoomKey::Secret(_) => RoomType::Secret,
            RoomKey::Public(_) => RoomType::Public,
        }
    }

    /// The `roomId` clients see.
    pub fn id(&self) -> &str {
        match self {
            RoomKey::Ip(room) => room.as_str(),
            RoomKey::Secret(secret) => secret.as_str(),
            RoomKey::Public(id) => id.as_str(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_secrets_must_look_issued() {
        assert!(RoomSecret::parse(&"a".repeat(64)).is_some());
        assert!(RoomSecret::parse(&"/@-9".repeat(64)).is_some());
        assert!(RoomSecret::parse(&RoomSecret::generate().0).is_some());

        assert!(RoomSecret::parse(&"a".repeat(63)).is_none());
        assert!(RoomSecret::parse(&"a".repeat(257)).is_none());
        assert!(RoomSecret::parse(&format!("{} ", "a".repeat(63))).is_none());
        assert!(RoomSecret::parse(&format!("{}\n", "a".repeat(63))).is_none());
        assert!(RoomSecret::parse("127.0.0.1").is_none());
        assert!(RoomSecret::parse("abcde").is_none());
    }

    #[test]
    fn public_room_ids_are_five_letters_in_any_case() {
        assert_eq!(PublicRoomId::parse("AbCdE").unwrap().as_str(), "abcde");
        assert!(PublicRoomId::parse(PublicRoomId::generate().as_str()).is_some());

        assert!(PublicRoomId::parse("abcd").is_none());
        assert!(PublicRoomId::parse("abcdef").is_none());
        assert!(PublicRoomId::parse("abcd1").is_none());
        assert!(PublicRoomId::parse("127.0.0.1").is_none());
        assert!(PublicRoomId::parse("__proto__").is_none());
        assert!(PublicRoomId::parse("äbcd").is_none());
    }

    #[test]
    fn pair_keys_are_six_digits() {
        assert!(PairKey::parse("012345").is_some());
        assert!(PairKey::parse(PairKey::generate().as_str()).is_some());

        assert!(PairKey::parse("12345").is_none());
        assert!(PairKey::parse("1234567").is_none());
        assert!(PairKey::parse("12345a").is_none());
        assert!(PairKey::parse("__proto__").is_none());
    }

    #[test]
    fn keys_of_different_kinds_never_collide() {
        let ip = RoomKey::Ip(IpRoom::from_resolved("abcde".into()));
        let public = RoomKey::Public(PublicRoomId::parse("abcde").unwrap());
        assert_ne!(ip, public);
        assert_eq!(ip.id(), public.id());
    }
}
