//! Which web pages may open a signaling connection.
//!
//! Browsers attach `Origin` to every WebSocket handshake but do not stop cross-origin ones. Without
//! this check, any website a user visits could connect to this server from the user's browser,
//! land in the user's IP room (their home network, or the LAN room) and see and contact every
//! device there. Clients that are not browsers send no `Origin`; they could connect from their
//! own address anyway, so they are let through.

use axum::http::header::{HOST, ORIGIN};
use axum::http::HeaderMap;

use crate::config::Config;

pub fn allowed(headers: &HeaderMap, conf: &Config) -> bool {
    let Some(origin) = headers.get(ORIGIN) else {
        return true;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    let origin = origin.trim_end_matches('/').to_ascii_lowercase();

    if conf.allowed_origins.contains(&origin) {
        return true;
    }

    let Some(authority) = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
    else {
        return false;
    };

    let host = headers.get(HOST).and_then(|v| v.to_str().ok());
    // Only a proxy we trust gets to say which host the browser asked for.
    let forwarded_host = (conf.trusted_proxy_hops > 0)
        .then(|| {
            headers
                .get_all("x-forwarded-host")
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|v| v.split(','))
                .map(str::trim)
                .next_back()
        })
        .flatten();

    [host, forwarded_host]
        .into_iter()
        .flatten()
        .any(|candidate| candidate.eq_ignore_ascii_case(authority))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_static(value));
        }
        map
    }

    #[test]
    fn same_origin_and_non_browsers_are_allowed() {
        let conf = Config::for_tests();
        assert!(allowed(&headers(&[]), &conf));
        assert!(allowed(
            &headers(&[
                ("origin", "https://drop.example.com"),
                ("host", "drop.example.com")
            ]),
            &conf
        ));
        assert!(allowed(
            &headers(&[
                ("origin", "http://LOCALHOST:3000"),
                ("host", "localhost:3000")
            ]),
            &conf
        ));
    }

    #[test]
    fn other_origins_are_refused() {
        let conf = Config::for_tests();
        for origin in [
            "https://evil.example",
            "null",
            "https://drop.example.com.evil.example",
        ] {
            let h = headers(&[("origin", origin), ("host", "drop.example.com")]);
            assert!(!allowed(&h, &conf), "{origin}");
        }
    }

    #[test]
    fn forwarded_host_counts_only_behind_trusted_proxies() {
        let h = headers(&[
            ("origin", "https://drop.example.com"),
            ("host", "127.0.0.1:3000"),
            ("x-forwarded-host", "drop.example.com"),
        ]);
        let mut conf = Config::for_tests();
        assert!(!allowed(&h, &conf));
        conf.trusted_proxy_hops = 1;
        assert!(allowed(&h, &conf));
    }

    #[test]
    fn configured_origins_are_allowed() {
        let mut conf = Config::for_tests();
        conf.allowed_origins = vec!["https://other.example".into()];
        let h = headers(&[
            ("origin", "https://other.example/"),
            ("host", "drop.example.com"),
        ]);
        assert!(allowed(&h, &conf));
    }
}
