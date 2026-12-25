//! Client address resolution, replacing `_setIP` / `ipIsPrivate` in upstream's `server/peer.js`.
//!
//! PairDrop groups peers into rooms by IP, and deliberately collapses every private address to
//! `127.0.0.1` so that everyone on the server's own network lands in the same room. That makes the
//! address a security boundary: whoever can choose theirs can join the LAN room.
//!
//! Upstream takes the *first* `X-Forwarded-For` entry from anyone. That is the entry the client
//! wrote itself, since proxies append, so any client could pick its room. Here forwarded headers
//! count only through `TRUSTED_PROXY_HOPS`, read from the right, where each trusted proxy vouches
//! for the entry it appended.

use std::net::{IpAddr, Ipv6Addr, SocketAddr};

use axum::http::HeaderMap;

use crate::config::Config;
use crate::room::IpRoom;

/// Who a request comes from, as far as this server can tell.
#[derive(Debug, Clone)]
pub struct ClientAddr {
    /// The client's own address, before any collapsing into rooms.
    pub addr: IpAddr,
    pub room: IpRoom,
}

impl ClientAddr {
    /// What per-client limits count against. An IPv6 host usually controls a whole /64, so
    /// counting single v6 addresses would let one host take as many slots as it likes.
    pub fn source(&self) -> IpAddr {
        match self.addr {
            IpAddr::V4(_) => self.addr,
            IpAddr::V6(v6) => {
                let s = v6.segments();
                IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveError {
    /// The connection comes from a local address and carries `X-Forwarded-For`, but no proxy is
    /// trusted. That is a reverse proxy nobody told us about: every client would appear to be
    /// the proxy, a private address, and so be put into the LAN room. Refuse instead.
    UnconfiguredProxy,
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResolveError::UnconfiguredProxy => f.write_str(
                "request arrived through a reverse proxy (X-Forwarded-For from a local address), \
                 but TRUSTED_PROXY_HOPS is 0; set it to the number of proxies in front of this \
                 server, or every client would be put into the LAN room",
            ),
        }
    }
}

pub fn resolve(
    headers: &HeaderMap,
    socket: IpAddr,
    conf: &Config,
) -> Result<ClientAddr, ResolveError> {
    let addr = client_addr(headers, canonical(socket), conf)?;
    Ok(ClientAddr {
        addr,
        room: room_for(addr, conf.ipv6_localize),
    })
}

fn client_addr(headers: &HeaderMap, socket: IpAddr, conf: &Config) -> Result<IpAddr, ResolveError> {
    if conf.trust_cf_connecting_ip {
        if let Some(ip) = headers
            .get("cf-connecting-ip")
            .and_then(|v| v.to_str().ok())
            .and_then(parse_ip)
        {
            return Ok(ip);
        }
    }

    // Repeated headers are one list, in order.
    let forwarded: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .collect();

    if conf.trusted_proxy_hops == 0 {
        if !forwarded.is_empty() && is_local(socket) {
            return Err(ResolveError::UnconfiguredProxy);
        }
        return Ok(socket);
    }

    // The proxies run beside this server. A connection from anywhere else did not come through
    // them, and what it wrote in the header is its own invention.
    if !is_local(socket) {
        return Ok(socket);
    }

    // Walk right to left through the hops we trust. Stop at anything unparsable: the hop before
    // it is the last address someone we trust vouched for.
    let mut client = socket;
    for entry in forwarded.iter().rev().take(conf.trusted_proxy_hops) {
        match parse_ip(entry) {
            Some(ip) => client = ip,
            None => break,
        }
    }
    Ok(client)
}

/// Accepts a bare address, and tolerates the `addr:port` / `[v6]:port` some proxies write.
fn parse_ip(raw: &str) -> Option<IpAddr> {
    let raw = raw.trim();
    raw.parse::<IpAddr>()
        .or_else(|_| raw.parse::<SocketAddr>().map(|s| s.ip()))
        .ok()
        .map(canonical)
}

/// IPv4-mapped IPv6 addresses are the IPv4 address.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

fn room_for(addr: IpAddr, ipv6_localize: Option<usize>) -> IpRoom {
    if is_local(addr) {
        return IpRoom::from_resolved("127.0.0.1".to_string());
    }

    let id = match (addr, ipv6_localize) {
        (IpAddr::V6(v6), Some(segments)) => v6.segments()[..segments]
            .iter()
            .map(|s| format!("{s:x}"))
            .collect::<Vec<_>>()
            .join(":"),
        _ => addr.to_string(),
    };
    IpRoom::from_resolved(id)
}

/// Addresses that are on the server's side of the internet: loopback and the private ranges
/// upstream collapses.
fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private(),
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            v6.is_loopback()
                // Unique local fc00::/7, and link local fe80::/10 plus the deprecated site
                // local fec0::/10 (together fe80::/9).
                || (first & 0xfe00) == 0xfc00
                || (first & 0xff80) == 0xfe80
                // The discard prefix, which upstream collapses as well.
                || first == 0x0100
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn conf(hops: usize, cf: bool, localize: Option<usize>) -> Config {
        let mut conf = Config::for_tests();
        conf.trusted_proxy_hops = hops;
        conf.trust_cf_connecting_ip = cf;
        conf.ipv6_localize = localize;
        conf
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_static(value));
        }
        map
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn room(headers: &HeaderMap, socket: &str, conf: &Config) -> String {
        resolve(headers, ip(socket), conf)
            .unwrap()
            .room
            .as_str()
            .to_string()
    }

    #[test]
    fn without_trusted_proxies_only_the_socket_counts() {
        let c = conf(0, false, None);
        let h = headers(&[
            ("x-forwarded-for", "10.0.0.1"),
            ("cf-connecting-ip", "10.0.0.1"),
        ]);
        assert_eq!(room(&h, "198.51.100.7", &c), "198.51.100.7");
        assert_eq!(room(&HeaderMap::new(), "192.168.1.4", &c), "127.0.0.1");
    }

    #[test]
    fn an_unconfigured_proxy_is_refused() {
        let c = conf(0, false, None);
        let h = headers(&[("x-forwarded-for", "198.51.100.7")]);
        assert_eq!(
            resolve(&h, ip("127.0.0.1"), &c).unwrap_err(),
            ResolveError::UnconfiguredProxy
        );
        assert!(resolve(&h, ip("172.17.0.1"), &c).is_err());
    }

    #[test]
    fn trusted_hops_are_read_from_the_right() {
        // nginx with `$proxy_add_x_forwarded_for` appends the real client after whatever the
        // client sent; only that last entry is trustworthy.
        let h = headers(&[("x-forwarded-for", "10.0.0.1, 198.51.100.7")]);
        assert_eq!(room(&h, "127.0.0.1", &conf(1, false, None)), "198.51.100.7");

        // Two proxies: the client's entry is the second from the right.
        let h = headers(&[("x-forwarded-for", "10.0.0.1, 198.51.100.7, 203.0.113.9")]);
        assert_eq!(room(&h, "127.0.0.1", &conf(2, false, None)), "198.51.100.7");

        // Split across repeated headers, it is still one list.
        let mut h = headers(&[("x-forwarded-for", "10.0.0.1")]);
        h.append("x-forwarded-for", HeaderValue::from_static("198.51.100.7"));
        assert_eq!(room(&h, "127.0.0.1", &conf(1, false, None)), "198.51.100.7");
    }

    #[test]
    fn forwarded_headers_only_count_from_local_sockets() {
        let h = headers(&[("x-forwarded-for", "10.0.0.1")]);
        assert_eq!(
            room(&h, "203.0.113.9", &conf(1, false, None)),
            "203.0.113.9"
        );
        assert_eq!(room(&h, "172.17.0.1", &conf(1, false, None)), "127.0.0.1");
    }

    #[test]
    fn fewer_entries_than_hops_uses_the_leftmost() {
        let h = headers(&[("x-forwarded-for", "198.51.100.7")]);
        assert_eq!(room(&h, "127.0.0.1", &conf(3, false, None)), "198.51.100.7");
        assert_eq!(
            room(&HeaderMap::new(), "127.0.0.1", &conf(1, false, None)),
            "127.0.0.1"
        );
    }

    #[test]
    fn garbage_stops_the_walk() {
        let h = headers(&[("x-forwarded-for", "198.51.100.7, pizza, 203.0.113.9")]);
        assert_eq!(room(&h, "127.0.0.1", &conf(3, false, None)), "203.0.113.9");
        let h = headers(&[("x-forwarded-for", "pizza")]);
        assert_eq!(room(&h, "127.0.0.1", &conf(1, false, None)), "127.0.0.1");
    }

    #[test]
    fn ports_and_mapped_addresses_are_normalised() {
        let h = headers(&[("x-forwarded-for", "198.51.100.7:4711")]);
        assert_eq!(room(&h, "127.0.0.1", &conf(1, false, None)), "198.51.100.7");
        let h = headers(&[("x-forwarded-for", "[2001:db8::1]:4711")]);
        assert_eq!(room(&h, "127.0.0.1", &conf(1, false, None)), "2001:db8::1");
        assert_eq!(
            room(
                &HeaderMap::new(),
                "::ffff:198.51.100.7",
                &conf(0, false, None)
            ),
            "198.51.100.7"
        );
    }

    #[test]
    fn cf_connecting_ip_only_when_opted_in() {
        let h = headers(&[("cf-connecting-ip", "198.51.100.7")]);
        assert_eq!(
            room(&h, "203.0.113.9", &conf(0, false, None)),
            "203.0.113.9"
        );
        assert_eq!(
            room(&h, "203.0.113.9", &conf(0, true, None)),
            "198.51.100.7"
        );
    }

    #[test]
    fn local_ranges_collapse() {
        let c = conf(0, false, None);
        for local in [
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.83",
            "127.0.0.1",
            "::1",
            "fe80::1",
            "fec0::1",
            "fd00::1",
            "fc00::1",
            "100::1",
        ] {
            assert_eq!(room(&HeaderMap::new(), local, &c), "127.0.0.1", "{local}");
        }
        for public in ["172.15.0.1", "172.32.0.1", "8.8.8.8", "2001:db8::1"] {
            assert_eq!(room(&HeaderMap::new(), public, &c), public, "{public}");
        }
    }

    #[test]
    fn ipv6_localisation_is_independent_of_notation() {
        let c = conf(0, false, Some(4));
        assert_eq!(room(&HeaderMap::new(), "2001:db8::1", &c), "2001:db8:0:0");
        assert_eq!(
            room(&HeaderMap::new(), "2001:db8:0:0:5:6:7:8", &c),
            "2001:db8:0:0"
        );
    }

    #[test]
    fn limits_count_v6_hosts_by_their_64() {
        let a = resolve(&HeaderMap::new(), ip("2001:db8::1"), &conf(0, false, None)).unwrap();
        let b = resolve(
            &HeaderMap::new(),
            ip("2001:db8::ffff:2"),
            &conf(0, false, None),
        )
        .unwrap();
        assert_eq!(a.source(), b.source());
    }
}
