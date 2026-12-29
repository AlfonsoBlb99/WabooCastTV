use axum::http::StatusCode;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;

pub(super) type Job = Option<watch::Receiver<()>>;
type Sessions = HashMap<String, (u64, Instant, watch::Sender<()>)>;

const SESSION_TTL: Duration = Duration::from_secs(30);

pub(super) fn register(session: Option<(&str, u64)>) -> Result<Job, StatusCode> {
    static ACTIVE: LazyLock<Mutex<Sessions>> = LazyLock::new(Default::default);
    let Some((id, generation)) = session else {
        return Ok(None);
    };
    let now = Instant::now();
    let mut active = ACTIVE.lock().unwrap();
    // Retain recently seen generations briefly even after receivers drop so late stale requests are rejected.
    active.retain(|_, (_, seen, sender)| {
        sender.receiver_count() > 0 || now.duration_since(*seen) < SESSION_TTL
    });
    if let Some((current, seen, sender)) = active.get_mut(id) {
        if generation < *current {
            return Err(StatusCode::CONFLICT);
        }
        *seen = now;
        if generation == *current {
            return Ok(Some(sender.subscribe()));
        }
    }
    // Dropping the previous sender wakes every request for that generation.
    let (sender, receiver) = watch::channel(());
    active.insert(id.into(), (generation, now, sender));
    Ok(Some(receiver))
}

pub(super) async fn cancelled(job: &mut Job) {
    match job {
        Some(receiver) => {
            let _ = receiver.changed().await;
        }
        None => std::future::pending().await,
    }
}

#[test]
fn newer_generation_only_interrupts_its_own_session() {
    let get = |id, generation| register(Some((id, generation))).unwrap().unwrap();
    let first = get("tv", 1);
    let retry = get("tv", 1);
    let other = get("phone", 1);
    assert!(first.has_changed().is_ok());
    let latest = get("tv", 2);
    assert!(first.has_changed().is_err() && retry.has_changed().is_err());
    assert!(register(Some(("tv", 1))).is_err());
    assert!(latest.has_changed().is_ok() && other.has_changed().is_ok());
}
