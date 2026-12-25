//! Per-IP request limiting, replacing `express-rate-limit` in upstream's `server/server.js`.
//!
//! The key is the client address as `ip::resolve` determines it: forwarded headers count only
//! through `TRUSTED_PROXY_HOPS`. Requests from an unconfigured proxy are counted against the
//! proxy itself.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::config::Config;
use crate::ip;

const WINDOW: Duration = Duration::from_secs(5 * 60);
const MAX_REQUESTS: u32 = 1000;
const MESSAGE: &str = "Too many requests from this IP Address, please try again after 5 minutes.";

#[derive(Clone)]
pub struct RateLimiter {
    conf: Arc<Config>,
    windows: Arc<Mutex<Windows>>,
}

#[derive(Default)]
struct Windows {
    by_ip: HashMap<IpAddr, Window>,
    purged: Option<Instant>,
}

struct Window {
    started: Instant,
    count: u32,
}

impl RateLimiter {
    pub fn new(conf: Arc<Config>) -> Self {
        RateLimiter {
            conf,
            windows: Arc::new(Mutex::new(Windows::default())),
        }
    }

    /// Returns how many requests remain, or `None` once the window is exhausted.
    fn take(&self, client_ip: IpAddr) -> Option<u32> {
        let now = Instant::now();
        let mut windows = self.windows.lock().unwrap_or_else(|p| p.into_inner());

        // Expired windows go once a minute, not on every request.
        if windows
            .purged
            .is_none_or(|at| now.duration_since(at) > Duration::from_secs(60))
        {
            windows
                .by_ip
                .retain(|_, window| now.duration_since(window.started) < WINDOW);
            windows.purged = Some(now);
        }

        let window = windows.by_ip.entry(client_ip).or_insert(Window {
            started: now,
            count: 0,
        });
        // A window that ran out but was not purged yet starts over.
        if now.duration_since(window.started) >= WINDOW {
            *window = Window {
                started: now,
                count: 0,
            };
        }

        if window.count >= MAX_REQUESTS {
            return None;
        }

        window.count += 1;
        Some(MAX_REQUESTS - window.count)
    }
}

pub async fn layer(
    State(limiter): State<RateLimiter>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    let client_ip = ip::resolve(request.headers(), addr.ip(), &limiter.conf)
        .map(|client| client.source())
        .unwrap_or(addr.ip());

    let Some(remaining) = limiter.take(client_ip) else {
        return (StatusCode::TOO_MANY_REQUESTS, MESSAGE).into_response();
    };

    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert("ratelimit-limit", HeaderValue::from(MAX_REQUESTS));
    headers.insert("ratelimit-remaining", HeaderValue::from(remaining));
    headers.insert("ratelimit-reset", HeaderValue::from(WINDOW.as_secs()));
    response
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{RateLimiter, MAX_REQUESTS};
    use crate::config::Config;

    #[test]
    fn exhausts_one_ip_without_touching_another() {
        let limiter = RateLimiter::new(Arc::new(Config::for_tests()));
        let one = "198.51.100.4".parse().unwrap();

        for _ in 0..MAX_REQUESTS {
            assert!(limiter.take(one).is_some());
        }

        assert!(limiter.take(one).is_none());
        assert!(limiter.take("198.51.100.5".parse().unwrap()).is_some());
    }
}
