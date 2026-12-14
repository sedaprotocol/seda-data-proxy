//! Node's `NODE_TLS_REJECT_UNAUTHORIZED=0`: disables certificate verification
//! for every outbound TLS connection (fetch and WebSockets).

use std::sync::LazyLock;

pub const NODE_TLS_REJECT_UNAUTHORIZED_ENV_KEY: &str = "NODE_TLS_REJECT_UNAUTHORIZED";

const INSECURE_WARNING: &str = "Warning: Setting the NODE_TLS_REJECT_UNAUTHORIZED environment variable to '0' makes TLS connections and HTTPS requests insecure by disabling certificate verification.";

/// Read once, on first use (after dotenvx populated the environment). Like
/// Node, only the exact value `0` disables verification, and the warning is
/// printed to stderr the first time it takes effect.
static REJECT_UNAUTHORIZED: LazyLock<bool> = LazyLock::new(|| {
    let reject = std::env::var(NODE_TLS_REJECT_UNAUTHORIZED_ENV_KEY).map_or(true, |value| value != "0");
    if !reject {
        eprintln!("{INSECURE_WARNING}");
    }
    reject
});

pub fn reject_unauthorized() -> bool {
    *REJECT_UNAUTHORIZED
}

pub fn apply_to_reqwest(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    builder.danger_accept_invalid_certs(!reject_unauthorized())
}
