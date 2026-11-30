//! Security helpers: rate limiting, failed-login lockout, an API-key cache,
//! and hiding personal data in logs.
//!
//! WHY RATE LIMITING?
//!   * One buggy or malicious client must not slow the platform for everyone.
//!   * Attackers guessing API keys must be stopped after a few tries.
//!
//! These limits live in memory, so each copy of the app counts on its own.
//! That's fine as a first line of defence. In production, ALSO put a firewall
//! or load-balancer rate limit (e.g. Cloudflare, AWS WAF, Nginx) in front.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::auth::{ClientPrincipal, StaffPrincipal};
use crate::config::Config;
use axum::extract::ConnectInfo;
use axum::http::request::Parts;
use tokio::sync::watch;

/// How many separate locks each map is split into. With one lock, thousands
/// of requests per second would queue up behind each other. With 64, they
/// rarely touch the same lock. ("Sharding" = splitting into pieces.)
const SHARDS: usize = 64;

fn shard_for(key: &str) -> usize {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    (hasher.finish() as usize) % SHARDS
}

/// Locks a mutex. If another thread panicked while holding it, we still
/// carry on — a rate-limit counter isn't worth crashing the server over.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// Token-bucket rate limiter
// ---------------------------------------------------------------------------
//
// Imagine each client has a bucket that holds up to `burst` tokens. Every
// request takes one token. Tokens refill at `rate` per second. Empty bucket =
// "429 Too Many Requests". This allows short bursts but limits the average.

struct Bucket {
    tokens: f64,
    last_refill: Instant,
}

pub struct RateLimiter {
    shards: Vec<Mutex<HashMap<String, Bucket>>>,
    rate_per_second: f64,
    burst: f64,
}

impl RateLimiter {
    pub fn new(rate_per_second: f64, burst: f64) -> Self {
        RateLimiter {
            shards: (0..SHARDS).map(|_| Mutex::new(HashMap::new())).collect(),
            rate_per_second,
            burst,
        }
    }

    /// Takes one token. Returns `false` if the bucket is empty (= reject).
    pub fn check(&self, key: &str) -> bool {
        let mut map = lock(&self.shards[shard_for(key)]);
        let now = Instant::now();
        let bucket = map.entry(key.to_string()).or_insert(Bucket {
            tokens: self.burst,
            last_refill: now,
        });
        self.refill(bucket, now);
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Looks without taking a token. Used to reject locked-out IPs early,
    /// before we spend any database work on them.
    pub fn has_tokens(&self, key: &str) -> bool {
        let mut map = lock(&self.shards[shard_for(key)]);
        match map.get_mut(key) {
            None => true,
            Some(bucket) => {
                self.refill(bucket, Instant::now());
                bucket.tokens >= 1.0
            }
        }
    }

    fn refill(&self, bucket: &mut Bucket, now: Instant) {
        let elapsed = now.duration_since(bucket.last_refill).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * self.rate_per_second).min(self.burst);
        bucket.last_refill = now;
    }

    /// Forgets buckets that are full again, so memory doesn't grow forever.
    pub fn cleanup(&self) {
        let now = Instant::now();
        for shard in &self.shards {
            let mut map = lock(shard);
            map.retain(|_, bucket| {
                let elapsed = now.duration_since(bucket.last_refill).as_secs_f64();
                bucket.tokens + elapsed * self.rate_per_second < self.burst
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Login cache (API keys, user sessions, staff sessions)
// ---------------------------------------------------------------------------
//
// Without a cache, EVERY request does a database lookup just to check who is
// calling. At tens of thousands of requests per second that's a lot of wasted
// work. We remember successful lookups for a few seconds.
//
// Trade-off: if an admin suspends someone, OTHER copies of the app may keep
// accepting their token for up to AUTH_CACHE_SECONDS. The copy that handled
// the change forgets it immediately. Keep the TTL short (default 10 s).
//
// `TtlCache<V>` is GENERIC: the same code caches company principals and staff
// principals. `V: Clone` means "any type that can be copied".

pub struct TtlCache<V: Clone> {
    shards: Vec<Mutex<HashMap<String, (V, Instant)>>>,
    ttl: Duration,
}

impl<V: Clone> TtlCache<V> {
    pub fn new(ttl: Duration) -> Self {
        TtlCache {
            shards: (0..SHARDS).map(|_| Mutex::new(HashMap::new())).collect(),
            ttl,
        }
    }

    pub fn get(&self, token_hash: &str) -> Option<V> {
        if self.ttl.is_zero() {
            return None;
        }
        let map = lock(&self.shards[shard_for(token_hash)]);
        match map.get(token_hash) {
            Some((value, stored_at)) if stored_at.elapsed() < self.ttl => Some(value.clone()),
            _ => None,
        }
    }

    pub fn insert(&self, token_hash: String, value: V) {
        if self.ttl.is_zero() {
            return;
        }
        lock(&self.shards[shard_for(&token_hash)]).insert(token_hash, (value, Instant::now()));
    }

    /// Forget one token (logout, key revoked).
    pub fn remove(&self, token_hash: &str) {
        lock(&self.shards[shard_for(token_hash)]).remove(token_hash);
    }

    /// Forget every entry matching a condition, e.g. "all tokens of this user"
    /// after they are deactivated or their role changes.
    pub fn remove_where(&self, condition: impl Fn(&V) -> bool) {
        for shard in &self.shards {
            lock(shard).retain(|_, (value, _)| !condition(value));
        }
    }

    pub fn cleanup(&self) {
        for shard in &self.shards {
            lock(shard).retain(|_, (_, stored_at)| stored_at.elapsed() < self.ttl);
        }
    }
}

// ---------------------------------------------------------------------------
// Everything security-related, shared by all requests
// ---------------------------------------------------------------------------

pub struct SecurityState {
    /// Requests per second allowed per client (after login).
    pub client_limiter: RateLimiter,
    /// Failed logins allowed per IP address. Stops API-key guessing.
    pub failed_auth_limiter: RateLimiter,
    /// Who is behind each company token (API key or user session).
    pub client_cache: TtlCache<ClientPrincipal>,
    /// Who is behind each staff session token.
    pub staff_cache: TtlCache<StaffPrincipal>,
}

impl SecurityState {
    pub fn from_config(config: &Config) -> Self {
        SecurityState {
            client_limiter: RateLimiter::new(config.rate_limit_per_second, config.rate_limit_burst),
            failed_auth_limiter: RateLimiter::new(
                config.failed_auth_per_minute / 60.0,
                config.failed_auth_per_minute,
            ),
            client_cache: TtlCache::new(Duration::from_secs(config.auth_cache_seconds)),
            staff_cache: TtlCache::new(Duration::from_secs(config.auth_cache_seconds)),
        }
    }
}

/// Works out the caller's IP address.
///
/// Behind a load balancer, every request seems to come from the load balancer.
/// The real address is in the `X-Forwarded-For` header — but anyone can FAKE
/// that header, so we only trust it when TRUST_PROXY_HEADERS=true (meaning:
/// "the app is only reachable through our own load balancer"). We take the
/// LAST address, which is the one our load balancer added.
pub fn client_ip(parts: &Parts, trust_proxy_headers: bool) -> String {
    if trust_proxy_headers {
        if let Some(forwarded) = parts
            .headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
        {
            if let Some(last) = forwarded.rsplit(',').next() {
                let ip = last.trim();
                if !ip.is_empty() {
                    return ip.to_string();
                }
            }
        }
    }
    parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Extractor giving a handler the caller's IP (used by the login endpoints).
pub struct ClientIp(pub String);

impl axum::extract::FromRequestParts<crate::AppState> for ClientIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &crate::AppState,
    ) -> Result<Self, Self::Rejection> {
        Ok(ClientIp(client_ip(parts, state.config.trust_proxy_headers)))
    }
}

/// Hides most of a phone number or email so logs don't leak personal data.
///   "+447700900123"     -> "+447*******23"
///   "jane@example.com"  -> "ja***@example.com"
pub fn mask_recipient(recipient: &str) -> String {
    if let Some((local, domain)) = recipient.split_once('@') {
        let visible: String = local.chars().take(2).collect();
        return format!("{visible}***@{domain}");
    }
    let chars: Vec<char> = recipient.chars().collect();
    if chars.len() <= 6 {
        return "*".repeat(chars.len());
    }
    let start: String = chars[..4].iter().collect();
    let end: String = chars[chars.len() - 2..].iter().collect();
    format!("{start}{}{end}", "*".repeat(chars.len() - 6))
}

/// Every minute: clear old rate-limit/cache entries and delete expired logins.
pub async fn run_maintenance(state: crate::AppState, mut stop: watch::Receiver<bool>) {
    loop {
        if *stop.borrow() {
            break;
        }
        let security = &state.security;
        security.client_limiter.cleanup();
        security.failed_auth_limiter.cleanup();
        security.client_cache.cleanup();
        security.staff_cache.cleanup();

        for sql in [
            "DELETE FROM user_sessions WHERE expires_at < now()",
            "DELETE FROM staff_sessions WHERE expires_at < now()",
        ] {
            if let Err(err) = sqlx::query(sql).execute(&state.db).await {
                tracing::warn!("session cleanup failed: {err}");
            }
        }

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(60)) => {},
            _ = stop.changed() => {},
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limiter_allows_burst_then_blocks() {
        let limiter = RateLimiter::new(1.0, 3.0);
        assert!(limiter.check("a"));
        assert!(limiter.check("a"));
        assert!(limiter.check("a"));
        assert!(
            !limiter.check("a"),
            "4th request in the same instant must be rejected"
        );
        assert!(limiter.check("b"), "other clients are not affected");
    }

    #[test]
    fn has_tokens_does_not_consume() {
        let limiter = RateLimiter::new(1.0, 1.0);
        assert!(limiter.has_tokens("x"));
        assert!(limiter.has_tokens("x"));
        assert!(limiter.check("x"));
        assert!(!limiter.has_tokens("x"));
    }

    #[test]
    fn ttl_cache_get_remove_and_disable() {
        let cache: TtlCache<u32> = TtlCache::new(Duration::from_secs(60));
        cache.insert("h1".into(), 1);
        cache.insert("h2".into(), 2);
        cache.insert("h3".into(), 2);
        assert_eq!(cache.get("h1"), Some(1));
        cache.remove("h1");
        assert_eq!(cache.get("h1"), None);
        cache.remove_where(|v| *v == 2);
        assert_eq!(cache.get("h2"), None);
        assert_eq!(cache.get("h3"), None);

        let disabled: TtlCache<u32> = TtlCache::new(Duration::ZERO);
        disabled.insert("h".into(), 1);
        assert_eq!(disabled.get("h"), None);
    }

    #[test]
    fn masking() {
        assert_eq!(mask_recipient("+447700900123"), "+447*******23");
        assert_eq!(mask_recipient("jane@example.com"), "ja***@example.com");
        assert_eq!(mask_recipient("12345"), "*****");
    }
}
