use std::path::PathBuf;

use serde::Serialize;

/// Mirrors `conf` in upstream's `server/index.js`.
#[derive(Debug, Clone)]
pub struct Config {
    pub port: u16,
    pub localhost_only: bool,
    pub debug_mode: bool,
    pub ws_fallback: bool,
    pub rate_limit: Option<u32>,
    pub ipv6_localize: Option<usize>,
    /// How many reverse proxies in front of this server append to `X-Forwarded-For`. Their
    /// entries, read from the right, are the only ones believed. 0 ignores the header.
    pub trusted_proxy_hops: usize,
    /// Believe `cf-connecting-ip`; only safe when Cloudflare is the sole way in.
    pub trust_cf_connecting_ip: bool,
    /// Origins, besides this server's own, whose pages may open a signaling connection
    /// (lowercase, no trailing slash). See `origin.rs`.
    pub allowed_origins: Vec<String>,
    /// Accept incoming transfers without the confirmation dialog and download them without
    /// the file received dialog.
    pub skip_receive_dialogs: bool,
    pub signaling_server: SignalingServer,
    pub rtc_config: serde_json::Value,
    pub buttons: Buttons,
    pub public_dir: PathBuf,
    /// Pre-rendered body of `GET /config`, built once at startup.
    pub client_config: serde_json::Value,
    /// Sent with every response. See [`content_security_policy`].
    pub content_security_policy: String,
}

/// `false` when this instance signals for itself, otherwise a host without a protocol prefix.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum SignalingServer {
    Disabled(bool),
    Url(String),
}

impl SignalingServer {
    pub fn is_enabled(&self) -> bool {
        matches!(self, SignalingServer::Url(_))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Buttons {
    pub donation_button: Button,
    pub twitter_button: Button,
    pub mastodon_button: Button,
    pub bluesky_button: Button,
    pub custom_button: Button,
    pub privacypolicy_button: Button,
}

/// Unset fields are omitted entirely, the way Express drops `undefined` on serialization.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Button {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

const DEFAULT_RTC_CONFIG: &str = r#"{
    "sdpSemantics": "unified-plan",
    "iceServers": [{ "urls": "stun:stun.l.google.com:19302" }]
}"#;

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let args: Vec<String> = std::env::args().collect();
        let has_arg = |name: &str| args.iter().any(|a| a == name);

        let port = match env("PORT") {
            Some(p) => p
                .parse()
                .map_err(|_| format!("PORT must be a port number, got {p:?}"))?,
            None => 3000,
        };

        let rtc_config = match env("RTC_CONFIG").filter(|v| v != "false") {
            Some(path) => {
                let raw = std::fs::read_to_string(&path)
                    .map_err(|e| format!("could not read RTC_CONFIG at {path}: {e}"))?;
                serde_json::from_str(&raw)
                    .map_err(|e| format!("RTC_CONFIG at {path} is not valid JSON: {e}"))?
            }
            None => serde_json::from_str(DEFAULT_RTC_CONFIG).expect("default rtc config is valid"),
        };

        let signaling_server = match env("SIGNALING_SERVER").filter(|v| v != "false") {
            Some(url) => {
                // It ends up in the CSP header, so nothing that could start another directive.
                let plain = url
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || ".-_~:/".contains(c));
                if url.contains("://") || !plain {
                    return Err(
                        "SIGNALING_SERVER must be a valid url without the protocol prefix.\n\
                         Examples of valid values: `pairdrop.net`, `pairdrop.example.com:3000`"
                            .into(),
                    );
                }
                SignalingServer::Url(if url.ends_with('/') {
                    url
                } else {
                    format!("{url}/")
                })
            }
            None => SignalingServer::Disabled(false),
        };

        let ipv6_localize = match env("IPV6_LOCALIZE").and_then(|v| v.parse::<usize>().ok()) {
            Some(0) | None => None,
            Some(n) if n < 8 => Some(n),
            Some(_) => return Err("IPV6_LOCALIZE must be an integer between 1 and 7".into()),
        };

        // `--rate-limit` / `RATE_LIMIT=true` mean "5 proxy hops"; a bare number sets the hop count.
        let rate_limit = if has_arg("--rate-limit") || env("RATE_LIMIT").as_deref() == Some("true")
        {
            Some(5)
        } else {
            env("RATE_LIMIT").and_then(|v| v.parse().ok())
        };

        let ws_fallback =
            has_arg("--include-ws-fallback") || env("WS_FALLBACK").as_deref() == Some("true");

        let trusted_proxy_hops = match env("TRUSTED_PROXY_HOPS") {
            Some(v) => v.parse().ok().filter(|hops| *hops <= 16).ok_or_else(|| {
                format!("TRUSTED_PROXY_HOPS must be a number from 0 to 16, got {v:?}")
            })?,
            None => 0,
        };

        let allowed_origins = env("ALLOWED_ORIGINS")
            .map(|v| {
                v.split(',')
                    .map(|o| o.trim().trim_end_matches('/').to_ascii_lowercase())
                    .filter(|o| !o.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let config = Config {
            port,
            localhost_only: has_arg("--localhost-only"),
            debug_mode: env("DEBUG_MODE").as_deref() == Some("true"),
            ws_fallback,
            rate_limit,
            ipv6_localize,
            trusted_proxy_hops,
            trust_cf_connecting_ip: env("TRUST_CF_CONNECTING_IP").as_deref() == Some("true"),
            allowed_origins,
            skip_receive_dialogs: env("SKIP_RECEIVE_DIALOGS").as_deref() == Some("true"),
            signaling_server,
            rtc_config,
            buttons: Buttons {
                donation_button: button("DONATION"),
                twitter_button: button("TWITTER"),
                mastodon_button: button("MASTODON"),
                bluesky_button: button("BLUESKY"),
                custom_button: button("CUSTOM"),
                privacypolicy_button: button("PRIVACYPOLICY"),
            },
            public_dir: env("PUBLIC_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| "public".into()),
            client_config: serde_json::Value::Null,
            content_security_policy: String::new(),
        };

        if config.signaling_server.is_enabled()
            && (config.ws_fallback || config.ipv6_localize.is_some() || env("RTC_CONFIG").is_some())
        {
            return Err(
                "SIGNALING_SERVER cannot be used alongside WS_FALLBACK, RTC_CONFIG or \
                        IPV6_LOCALIZE as these are specified by the signaling server."
                    .into(),
            );
        }

        let mut config = config;
        config.client_config = serde_json::json!({
            "signalingServer": config.signaling_server,
            "buttons": config.buttons,
            "skipReceiveDialogs": config.skip_receive_dialogs,
        });
        config.content_security_policy = content_security_policy(&config.signaling_server);

        Ok(config)
    }

    /// A configuration that reads nothing from the environment.
    #[cfg(test)]
    pub fn for_tests() -> Self {
        Config {
            port: 3000,
            localhost_only: false,
            debug_mode: false,
            ws_fallback: false,
            rate_limit: None,
            ipv6_localize: None,
            trusted_proxy_hops: 0,
            trust_cf_connecting_ip: false,
            allowed_origins: Vec::new(),
            skip_receive_dialogs: false,
            signaling_server: SignalingServer::Disabled(false),
            rtc_config: serde_json::Value::Null,
            buttons: Buttons {
                donation_button: Button::default(),
                twitter_button: Button::default(),
                mastodon_button: Button::default(),
                bluesky_button: Button::default(),
                custom_button: Button::default(),
                privacypolicy_button: Button::default(),
            },
            public_dir: "public".into(),
            client_config: serde_json::Value::Null,
            content_security_policy: content_security_policy(&SignalingServer::Disabled(false)),
        }
    }
}

/// The client loads nothing from elsewhere, so it can be locked to its own origin.
///
/// * No inline script, no `eval`: injected markup cannot run code even if it reaches the page.
/// * Trusted Types: assigning a string to `innerHTML` (or any other sink that parses markup or
///   code) throws, so a string can never become markup by accident. The page's only policy,
///   `default` in `scripts/trusted-types.js`, allows same-origin script URLs and nothing else.
/// * Images and media also from `data:`/`blob:` (thumbnails, previews, the no-sleep video), but
///   from no other host, so a peer cannot make the page fetch an outside URL.
/// * Inline styles stay allowed: `index.html` uses style attributes.
fn content_security_policy(signaling_server: &SignalingServer) -> String {
    let mut connect = String::from("'self'");
    if let SignalingServer::Url(url) = signaling_server {
        let host = url.split('/').next().unwrap_or_default();
        connect.push_str(&format!(" wss://{host} ws://{host}"));
    }

    [
        "default-src 'self'".to_string(),
        "script-src 'self'".to_string(),
        "worker-src 'self' blob:".to_string(),
        format!("connect-src {connect}"),
        "img-src 'self' data: blob:".to_string(),
        "media-src 'self' data: blob:".to_string(),
        "style-src 'self' 'unsafe-inline'".to_string(),
        "object-src 'none'".to_string(),
        "base-uri 'none'".to_string(),
        "form-action 'self'".to_string(),
        "frame-ancestors 'none'".to_string(),
        "require-trusted-types-for 'script'".to_string(),
        "trusted-types default".to_string(),
    ]
    .join("; ")
}

fn env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

fn button(prefix: &str) -> Button {
    Button {
        active: env(&format!("{prefix}_BUTTON_ACTIVE")),
        link: env(&format!("{prefix}_BUTTON_LINK")),
        title: env(&format!("{prefix}_BUTTON_TITLE")),
    }
}
