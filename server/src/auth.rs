pub mod tv;
use std::collections::{HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};

pub const MAX_ACTIVE_TOKENS: usize = 32;
pub const MAX_FAILED_PIN_ATTEMPTS: u32 = 5;
pub const PIN_LOCKOUT_DURATION: Duration = Duration::from_secs(30);
pub const MAX_PAIR_BODY_BYTES: usize = 1024;
const TOKEN_BYTES: usize = 32;

#[derive(Clone)]
pub struct AuthState {
    inner: Arc<AuthInner>,
}

struct Ticket {
    key: String,
    owner: String,
    path: String,
    expires: Instant,
}

struct AuthInner {
    tv: tv::TrustedTv,
    shutdown: tokio::sync::watch::Sender<bool>,
    tickets: Mutex<VecDeque<Ticket>>,
    pin: String,
    tokens: RwLock<HashSet<String>>,
    attempts: Mutex<PinAttempts>,
    lockout_duration: Duration,
}

struct PinAttempts {
    failures: u32,
    locked_until: Option<Instant>,
}

#[derive(Deserialize)]
pub struct PairRequest {
    tv_key: Option<Vec<u8>>,
    pin: String,
}

#[derive(Serialize)]
pub struct PairResponse {
    remembered: bool,
    token: String,
}

#[derive(Serialize)]
pub struct LocalPairResponse {
    token: String,
    pin: String,
}

#[derive(Serialize)]
struct ErrorResponse {
    error: &'static str,
}

impl AuthState {
    pub fn shutdown_listener(&self) -> tokio::sync::watch::Receiver<bool> {
        self.inner.shutdown.subscribe()
    }

    pub fn new(pin: String) -> Self {
        Self::with_lockout(pin, PIN_LOCKOUT_DURATION)
    }

    pub fn pin(&self) -> &str {
        &self.inner.pin
    }

    pub fn with_lockout(pin: String, lockout_duration: Duration) -> Self {
        Self {
            inner: Arc::new(AuthInner {
                tv: tv::TrustedTv::default(),
                shutdown: tokio::sync::watch::channel(false).0,
                tickets: Mutex::new(VecDeque::new()),
                pin,
                tokens: RwLock::new(HashSet::new()),
                attempts: Mutex::new(PinAttempts {
                    failures: 0,
                    locked_until: None,
                }),
                lockout_duration,
            }),
        }
    }

    pub fn verify_token(&self, candidate: &str) -> bool {
        if candidate.is_empty() {
            return false;
        }
        let tokens = self.inner.tokens.read().unwrap_or_else(|e| e.into_inner());
        let mut matched = false;
        for token in tokens.iter() {
            matched |= constant_time_eq(candidate.as_bytes(), token.as_bytes());
        }
        matched
    }

    fn issue_token(&self) -> Result<(String, usize), getrandom::Error> {
        let token = generate_token()?;
        let mut tokens = self.inner.tokens.write().unwrap_or_else(|e| e.into_inner());
        if tokens.len() >= MAX_ACTIVE_TOKENS {
            if let Some(evict) = tokens.iter().next().cloned() {
                tokens.remove(&evict);
            }
        }
        tokens.insert(token.clone());
        Ok((token, tokens.len()))
    }

    pub fn revoke_token(&self, candidate: &str) -> (bool, usize) {
        let mut tokens = self.inner.tokens.write().unwrap_or_else(|e| e.into_inner());
        let matched = tokens
            .iter()
            .find(|t| constant_time_eq(candidate.as_bytes(), t.as_bytes()))
            .cloned();
        let removed = match matched {
            Some(tok) => tokens.remove(&tok),
            None => false,
        };
        (removed, tokens.len())
    }
}

pub fn validate_pin(pin: &str) -> Result<String, String> {
    if (4..=6).contains(&pin.len()) && pin.bytes().all(|b| b.is_ascii_digit()) {
        Ok(pin.to_string())
    } else {
        Err("PIN must be 4 to 6 ASCII digits".to_string())
    }
}

pub fn generate_pin() -> Result<String, getrandom::Error> {
    const PIN_SPACE: u32 = 1_000_000;
    const REJECT_THRESHOLD: u32 = u32::MAX - (u32::MAX % PIN_SPACE);
    loop {
        let mut buf = [0u8; 4];
        getrandom::fill(&mut buf)?;
        let n = u32::from_ne_bytes(buf);
        if n < REJECT_THRESHOLD {
            return Ok(format!("{:06}", n % PIN_SPACE));
        }
    }
}

fn generate_token() -> Result<String, getrandom::Error> {
    let mut buf = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut buf)?;
    let mut hex = String::with_capacity(TOKEN_BYTES * 2);
    for byte in buf {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    let max_len = a.len().max(b.len());
    for i in 0..max_len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= (x ^ y) as usize;
    }
    std::hint::black_box(diff) == 0
}

fn extract_bearer_token(req: &Request) -> Option<&str> {
    let value = req.headers().get(header::AUTHORIZATION)?.to_str().ok()?;
    let token = value.strip_prefix("Bearer ")?;
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

fn extract_query_token(req: &Request) -> Option<&str> {
    let query = req.uri().query()?;
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix("token="))
        .filter(|t| !t.is_empty())
}

pub async fn pair_handler(
    State(auth): State<AuthState>,
    Json(payload): Json<PairRequest>,
) -> Response {
    {
        let mut attempts = auth
            .inner
            .attempts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if let Some(until) = attempts.locked_until {
            if now < until {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(ErrorResponse {
                        error: "too many failed PIN attempts, try again later",
                    }),
                )
                    .into_response();
            }
            attempts.failures = 0;
            attempts.locked_until = None;
        }

        if !constant_time_eq(payload.pin.as_bytes(), auth.inner.pin.as_bytes()) {
            attempts.failures += 1;
            if attempts.failures >= MAX_FAILED_PIN_ATTEMPTS {
                attempts.locked_until = Some(now + auth.inner.lockout_duration);
                eprintln!(
                    "Pairing blocked for {}s after {} failed attempts",
                    auth.inner.lockout_duration.as_secs(),
                    attempts.failures
                );
            } else {
                eprintln!(
                    "Pairing failed: invalid PIN ({}/{})",
                    attempts.failures, MAX_FAILED_PIN_ATTEMPTS
                );
            }
            return (
                StatusCode::UNAUTHORIZED,
                Json(ErrorResponse {
                    error: "invalid PIN",
                }),
            )
                .into_response();
        }

        attempts.failures = 0;
        attempts.locked_until = None;
    }

    match auth.issue_token() {
        Ok((token, active)) => {
            println!("Client paired successfully (active sessions: {active})");
            let remembered = if let Some(key) = payload.tv_key {
                match tv::remember(&key).await {
                    Ok(()) => true,
                    Err(err) => {
                        eprintln!("Could not remember TV: {err}");
                        false
                    }
                }
            } else {
                false
            };
            (StatusCode::OK, Json(PairResponse { token, remembered })).into_response()
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: "failed to generate session token",
            }),
        )
            .into_response(),
    }
}

pub fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

pub async fn pair_local_handler(
    State(auth): State<AuthState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Response {
    if !is_loopback_ip(addr.ip()) {
        return (
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: "local auto-pairing is only allowed from localhost",
            }),
        )
            .into_response();
    }

    match auth.issue_token() {
        Ok((token, active)) => {
            println!("Local host browser paired automatically (active sessions: {active})");
            (
                StatusCode::OK,
                Json(LocalPairResponse {
                    token,
                    pin: auth.inner.pin.clone(),
                }),
            )
                .into_response()
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: "failed to generate session token",
            }),
        )
            .into_response(),
    }
}

#[derive(Serialize)]
struct LogoutResponse {
    ok: bool,
}

pub async fn logout_handler(State(auth): State<AuthState>, req: Request) -> Response {
    if let Some(token) = extract_bearer_token(&req) {
        let (removed, active) = auth.revoke_token(token);
        if removed {
            println!("Client disconnected (active sessions: {active})");
        }
    }
    (StatusCode::OK, Json(LogoutResponse { ok: true })).into_response()
}

// Browser media elements and WebSockets cannot attach an Authorization header.
// Only the bearer-authenticated client can mint these narrowly scoped grants.
pub async fn issue_ticket(
    State(auth): State<AuthState>,
    axum::extract::Path(resource): axum::extract::Path<String>,
    req: Request,
) -> Response {
    let Some(owner) = extract_bearer_token(&req) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let (path, ttl) = if resource == "ws" {
        ("/ws".to_owned(), 30)
    } else if crate::queue::is_valid_uuid(&resource) {
        (format!("/api/media/{resource}"), 4 * 3600)
    } else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(key) = generate_token() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut tickets = auth.inner.tickets.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    tickets.retain(|t| t.expires > now);
    if tickets.len() >= 512 {
        tickets.pop_front();
    }
    tickets.push_back(Ticket {
        key: key.clone(),
        owner: owner.to_owned(),
        path,
        expires: now + Duration::from_secs(ttl),
    });
    ([(header::CACHE_CONTROL, "no-store")], key).into_response()
}

fn valid_ticket(auth: &AuthState, req: &Request) -> bool {
    if req.method() != axum::http::Method::GET {
        return false;
    }
    let Some(key) = extract_query_token(req) else {
        return false;
    };
    if key.len() != TOKEN_BYTES * 2 {
        return false;
    }
    let mut tickets = auth.inner.tickets.lock().unwrap_or_else(|e| e.into_inner());
    let Some(i) = tickets.iter().position(|t| {
        t.path == req.uri().path()
            && t.expires > Instant::now()
            && constant_time_eq(t.key.as_bytes(), key.as_bytes())
    }) else {
        return false;
    };
    if !auth.verify_token(&tickets[i].owner) {
        return false;
    }
    if req.uri().path() == "/ws" {
        tickets.remove(i);
    }
    true
}

pub async fn require_auth(State(auth): State<AuthState>, req: Request, next: Next) -> Response {
    match extract_bearer_token(&req) {
        Some(t) if auth.verify_token(t) => next.run(req).await,
        None if valid_ticket(&auth, &req) => next.run(req).await,
        _ => (
            StatusCode::UNAUTHORIZED,
            Json(ErrorResponse {
                error: "unauthorized",
            }),
        )
            .into_response(),
    }
}

pub async fn shutdown_handler(
    State(auth): State<AuthState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
) -> StatusCode {
    if !is_loopback_ip(peer.ip())
        || !headers
            .get("x-waboo-shutdown")
            .is_some_and(|v| v == "confirmed")
    {
        return StatusCode::FORBIDDEN;
    }
    auth.inner.shutdown.send_replace(true);
    StatusCode::ACCEPTED
}
