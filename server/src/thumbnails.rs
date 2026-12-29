use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use tokio::sync::{Notify, Semaphore};

use crate::media::MediaInfo;

pub const MAX_THUMBNAIL_CACHE_BYTES: usize = 20 * 1024 * 1024;
pub const HEADER_THUMBNAIL_CACHE: &str = "x-waboocast-thumbnail-cache";
const MAX_CONCURRENT_EXTRACTIONS: usize = 3;
const MAX_NEGATIVE_CACHE_ENTRIES: usize = 512;

const ATTACHED_PIC_ARGS: &[&str] = &[
    "-an",
    "-sn",
    "-dn",
    "-map",
    "0:v:disp:attached_pic",
    "-frames:v",
    "1",
    "-vf",
    "scale='min(480,iw)':-2",
    "-c:v",
    "mjpeg",
    "-q:v",
    "4",
    "-f",
    "image2pipe",
    "pipe:1",
];

const VIDEO_FRAME_ARGS: &[&str] = &[
    "-an",
    "-sn",
    "-dn",
    "-map",
    "0:v:0",
    "-frames:v",
    "1",
    "-vf",
    "scale='min(480,iw)':-2",
    "-c:v",
    "mjpeg",
    "-q:v",
    "4",
    "-f",
    "image2pipe",
    "pipe:1",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedThumbnail {
    pub bytes: Bytes,
    pub content_type: &'static str,
}

pub enum ThumbnailLookup {
    Hit(Arc<CachedThumbnail>),
    Miss(Arc<CachedThumbnail>),
    NotFound,
}

#[derive(Clone)]
pub struct ThumbnailCache {
    inner: Arc<Mutex<LruInner>>,
    in_flight: Arc<Mutex<HashMap<String, Arc<Notify>>>>,
    permits: Arc<Semaphore>,
}

struct LruInner {
    max_bytes: usize,
    total_bytes: usize,
    entries: HashMap<String, Arc<CachedThumbnail>>,
    missing: HashSet<String>,
    // Front is LRU, back is MRU.
    order: VecDeque<String>,
}

impl ThumbnailCache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(LruInner {
                max_bytes,
                total_bytes: 0,
                entries: HashMap::new(),
                missing: HashSet::new(),
                order: VecDeque::new(),
            })),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            permits: Arc::new(Semaphore::new(MAX_CONCURRENT_EXTRACTIONS)),
        }
    }

    pub fn with_default_budget() -> Self {
        Self::new(MAX_THUMBNAIL_CACHE_BYTES)
    }

    pub fn get(&self, key: &str) -> Option<Arc<CachedThumbnail>> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let value = inner.entries.get(key).cloned()?;
        if let Some(pos) = inner.order.iter().position(|k| k == key) {
            if let Some(existing_key) = inner.order.remove(pos) {
                inner.order.push_back(existing_key);
            }
        }
        Some(value)
    }

    pub fn is_known_missing(&self, key: &str) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .missing
            .contains(key)
    }

    pub fn mark_missing(&self, key: String) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.missing.len() >= MAX_NEGATIVE_CACHE_ENTRIES {
            inner.missing.clear();
        }
        inner.missing.insert(key);
    }

    pub fn insert(&self, key: String, thumb: CachedThumbnail) -> Arc<CachedThumbnail> {
        let arc = Arc::new(thumb);
        let item_bytes = arc.bytes.len();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.missing.remove(&key);

        if let Some(prev) = inner.entries.remove(&key) {
            inner.total_bytes = inner.total_bytes.saturating_sub(prev.bytes.len());
            if let Some(pos) = inner.order.iter().position(|k| k == &key) {
                inner.order.remove(pos);
            }
        }

        if item_bytes > inner.max_bytes {
            return arc;
        }

        while inner.total_bytes + item_bytes > inner.max_bytes {
            let Some(oldest_key) = inner.order.pop_front() else {
                break;
            };
            if let Some(evicted) = inner.entries.remove(&oldest_key) {
                inner.total_bytes = inner.total_bytes.saturating_sub(evicted.bytes.len());
            }
        }

        inner.entries.insert(key.clone(), Arc::clone(&arc));
        inner.order.push_back(key);
        inner.total_bytes += item_bytes;
        arc
    }

    pub fn remove(&self, key: &str) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.missing.remove(key);
        let Some(removed) = inner.entries.remove(key) else {
            return false;
        };
        inner.total_bytes = inner.total_bytes.saturating_sub(removed.bytes.len());
        if let Some(pos) = inner.order.iter().position(|k| k == key) {
            inner.order.remove(pos);
        }
        true
    }

    /// Single-flight thumbnail lookup: deduplicates concurrent extractions for the same `id`,
    /// bounds parallel `ffmpeg` processes, and caches negative misses.
    pub async fn get_or_extract<F>(
        &self,
        id: &str,
        path: &Path,
        media_info: Option<&MediaInfo>,
        is_still_queued: F,
    ) -> ThumbnailLookup
    where
        F: Fn() -> bool,
    {
        loop {
            if let Some(cached) = self.get(id) {
                return ThumbnailLookup::Hit(cached);
            }
            if self.is_known_missing(id) {
                return ThumbnailLookup::NotFound;
            }

            let wait_for = {
                let mut map = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(existing) = map.get(id) {
                    // Register before releasing the lock so completion cannot be missed.
                    Some(Arc::clone(existing).notified_owned())
                } else {
                    map.insert(id.to_string(), Arc::new(Notify::new()));
                    None
                }
            };

            if let Some(waiter) = wait_for {
                waiter.await;
                continue;
            }

            struct InFlightGuard<'a> {
                map: &'a Mutex<HashMap<String, Arc<Notify>>>,
                key: String,
            }
            impl Drop for InFlightGuard<'_> {
                fn drop(&mut self) {
                    let notify = self
                        .map
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&self.key);
                    if let Some(n) = notify {
                        n.notify_waiters();
                    }
                }
            }
            let _guard = InFlightGuard {
                map: &self.in_flight,
                key: id.to_string(),
            };

            // Another extraction may have finished between lookup and ownership.
            if let Some(cached) = self.get(id) {
                return ThumbnailLookup::Hit(cached);
            }
            if self.is_known_missing(id) {
                return ThumbnailLookup::NotFound;
            }
            let _permit = self.permits.acquire().await.ok();
            let extracted = extract_thumbnail(path, media_info).await;
            return match extracted {
                Some(thumb) => {
                    if is_still_queued() {
                        ThumbnailLookup::Miss(self.insert(id.to_string(), thumb))
                    } else {
                        ThumbnailLookup::Miss(Arc::new(thumb))
                    }
                }
                None => {
                    if is_still_queued() {
                        self.mark_missing(id.to_string());
                    }
                    ThumbnailLookup::NotFound
                }
            };
        }
    }

    #[cfg(test)]
    pub fn stats(&self) -> (usize, usize) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (inner.entries.len(), inner.total_bytes)
    }
}

pub fn representative_seek_secs(duration_ms: Option<u64>) -> u64 {
    match duration_ms {
        Some(ms) if ms >= 2_000 => (ms / 10_000).clamp(1, 60),
        _ => 0,
    }
}

fn is_valid_jpeg(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xD8
}

async fn run_ffmpeg_jpeg(
    path: &Path,
    seek_secs: Option<u64>,
    output_args: &[&str],
) -> Option<Bytes> {
    let mut cmd = tokio::process::Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-loglevel", "error"]);
    if let Some(secs) = seek_secs.filter(|&s| s > 0) {
        cmd.args(["-noaccurate_seek", "-ss", &secs.to_string()]);
    }
    cmd.args(["-protocol_whitelist", "file,pipe", "-i"])
        .arg(path)
        .args(output_args)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null());

    let output = tokio::time::timeout(std::time::Duration::from_secs(15), cmd.output())
        .await.ok()?.ok()?;
    if !output.status.success() || !is_valid_jpeg(&output.stdout) {
        return None;
    }
    Some(Bytes::from(output.stdout))
}

pub async fn extract_thumbnail(
    path: &Path,
    media_info: Option<&MediaInfo>,
) -> Option<CachedThumbnail> {
    let is_known_video = media_info.is_some_and(|info| info.video_codec.is_some());

    if is_known_video {
        // Video files: extract a video frame directly first to avoid spawning a failing attached_pic ffmpeg process.
        let seek_secs = representative_seek_secs(media_info.and_then(|info| info.duration_ms));
        if seek_secs > 0 {
            if let Some(bytes) = run_ffmpeg_jpeg(path, Some(seek_secs), VIDEO_FRAME_ARGS).await {
                return Some(CachedThumbnail {
                    bytes,
                    content_type: "image/jpeg",
                });
            }
        }
        if let Some(bytes) = run_ffmpeg_jpeg(path, None, VIDEO_FRAME_ARGS).await {
            return Some(CachedThumbnail {
                bytes,
                content_type: "image/jpeg",
            });
        }
        return run_ffmpeg_jpeg(path, None, ATTACHED_PIC_ARGS)
            .await
            .map(|bytes| CachedThumbnail {
                bytes,
                content_type: "image/jpeg",
            });
    }

    if let Some(bytes) = run_ffmpeg_jpeg(path, None, ATTACHED_PIC_ARGS).await {
        return Some(CachedThumbnail {
            bytes,
            content_type: "image/jpeg",
        });
    }

    // Audio-only file with no attached cover art: skip video frame extraction.
    if media_info.is_some() {
        return None;
    }

    run_ffmpeg_jpeg(path, None, VIDEO_FRAME_ARGS)
        .await
        .map(|bytes| CachedThumbnail {
            bytes,
            content_type: "image/jpeg",
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thumb(size: usize, fill: u8) -> CachedThumbnail {
        CachedThumbnail {
            bytes: Bytes::from(vec![fill; size]),
            content_type: "image/jpeg",
        }
    }

    #[test]
    fn cache_evicts_lru_and_respects_budget() {
        let cache = ThumbnailCache::new(100);
        cache.insert("a".into(), thumb(40, 1));
        cache.insert("b".into(), thumb(40, 2));
        assert_eq!(cache.stats(), (2, 80));

        // Touch "a" so "b" becomes LRU.
        assert_eq!(cache.get("a").unwrap().bytes[0], 1);

        // Inserting "c" (40 bytes) must evict "b", not "a".
        cache.insert("c".into(), thumb(40, 3));
        assert_eq!(cache.stats(), (2, 80));
        assert!(cache.get("b").is_none());
        assert!(cache.get("a").is_some());
        assert!(cache.get("c").is_some());

        // Removing "a" frees its bytes.
        assert!(cache.remove("a"));
        assert!(!cache.remove("a"));
        assert_eq!(cache.stats(), (1, 40));

        // Oversized single item is returned to caller without blowing cache budget.
        let huge = cache.insert("huge".into(), thumb(200, 9));
        assert_eq!(huge.bytes.len(), 200);
        assert!(cache.get("huge").is_none());
        assert_eq!(cache.stats(), (1, 40));

        // Updating existing key replaces its bytes and keeps budget accurate.
        cache.insert("c".into(), thumb(60, 4));
        assert_eq!(cache.stats(), (1, 60));
        assert_eq!(cache.get("c").unwrap().bytes[0], 4);

        // Negative cache remembers missing IDs and clears on remove or insert.
        cache.mark_missing("no-art".into());
        assert!(cache.is_known_missing("no-art"));
        cache.remove("no-art");
        assert!(!cache.is_known_missing("no-art"));
    }

    #[test]
    fn representative_seek_secs_clamps_expected_durations() {
        assert_eq!(representative_seek_secs(None), 0);
        assert_eq!(representative_seek_secs(Some(0)), 0);
        assert_eq!(representative_seek_secs(Some(1_999)), 0);
        assert_eq!(representative_seek_secs(Some(2_000)), 1);
        assert_eq!(representative_seek_secs(Some(10_000)), 1);
        assert_eq!(representative_seek_secs(Some(150_000)), 15);
        assert_eq!(representative_seek_secs(Some(7_200_000)), 60);
    }
}
