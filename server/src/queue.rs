use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::UNIX_EPOCH;

use serde::Serialize;
use tokio::sync::{broadcast, Semaphore};
use tokio::task::JoinSet;

use crate::media::{self, MediaInfo};
use crate::series;

mod probe_cache;
use probe_cache::ProbeCache;

const BROADCAST_CAPACITY: usize = 64;
const MAX_CONCURRENT_PROBES: usize = 4;

pub type ProbeCacheKey = (PathBuf, u64, u128);

#[derive(Clone, Debug)]
pub struct ValidatedFile {
    pub path: PathBuf,
    pub name: String,
    pub extension: String,
    pub size_bytes: u64,
    pub modified_ns: u128,
}

#[derive(Clone, Debug)]
struct QueueItem {
    id: String,
    name: String,
    extension: String,
    size_bytes: u64,
    path: PathBuf,
    series_key: String,
    media: Option<Arc<MediaInfo>>,
    probing: bool,
}

pub(crate) fn stream_mode(
    media: Option<&MediaInfo>,
    query: &crate::transcode::StreamQuery,
) -> &'static str {
    match crate::transcode::decide_strategy(media, query) {
        crate::transcode::StreamStrategy::Direct => "direct",
        crate::transcode::StreamStrategy::Remux { .. } => "remux",
        crate::transcode::StreamStrategy::Transcode { .. } => "transcode",
    }
}

impl QueueItem {
    fn to_public(&self) -> PublicQueueItem {
        PublicQueueItem {
            id: self.id.clone(),
            name: self.name.clone(),
            extension: self.extension.clone(),
            size_bytes: self.size_bytes,
            media: self.media.clone(),
            thumbnail_url: format!("/api/media/{}/thumbnail", self.id),
            stream_mode: stream_mode(self.media.as_deref(), &Default::default()),
            probing: self.probing,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PublicQueueItem {
    pub id: String,
    pub name: String,
    pub extension: String,
    pub size_bytes: u64,
    pub media: Option<Arc<MediaInfo>>,
    pub thumbnail_url: String,
    pub stream_mode: &'static str,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub probing: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct QueueSnapshot {
    pub items: Arc<[PublicQueueItem]>,
    pub current_id: Option<String>,
    pub revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_track: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum QueueEvent {
    QueueState { queue: QueueSnapshot },
}

#[derive(Clone)]
pub struct QueueState {
    inner: Arc<QueueInner>,
}

struct QueueInner {
    data: RwLock<QueueData>,
    probe_cache: Arc<ProbeCache>,
    probe_permits: Arc<Semaphore>,
    tx: broadcast::Sender<QueueSnapshot>,
}

struct QueueData {
    items: Vec<QueueItem>,
    current_id: Option<String>,
    revision: u64,
}

impl QueueData {
    fn snapshot(&self) -> QueueSnapshot {
        QueueSnapshot {
            items: self.items.iter().map(QueueItem::to_public).collect(),
            current_id: self.current_id.clone(),
            revision: self.revision,
            audio_track: None,
        }
    }

    fn bump_revision(&mut self) {
        self.revision = self.revision.saturating_add(1);
    }

    fn commit(&mut self) -> QueueSnapshot {
        self.bump_revision();
        self.snapshot()
    }
}

impl QueueState {
    pub fn new() -> Self {
        Self::with_cache_file(probe_cache::default_file())
    }

    fn with_cache_file(cache_file: Option<PathBuf>) -> Self {
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            inner: Arc::new(QueueInner {
                data: RwLock::new(QueueData {
                    items: Vec::new(),
                    current_id: None,
                    revision: 0,
                }),
                probe_cache: Arc::new(ProbeCache::new(cache_file)),
                probe_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_PROBES)),
                tx,
            }),
        }
    }

    pub async fn from_paths(paths: &[PathBuf]) -> Result<Self, String> {
        let state = Self::new();
        if !paths.is_empty() {
            state.add_files(paths).await?;
        }
        Ok(state)
    }

    pub fn len(&self) -> usize {
        self.inner
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .items
            .len()
    }

    pub fn snapshot(&self) -> QueueSnapshot {
        self.inner
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot()
    }

    pub fn current_id(&self) -> Option<String> {
        self.inner
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .current_id
            .clone()
    }

    pub fn paths_for_scan(&self) -> Vec<(String, PathBuf)> {
        let data = self.inner.data.read().unwrap_or_else(|e| e.into_inner());
        data.items
            .iter()
            .map(|item| (item.id.clone(), item.path.clone()))
            .collect()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<QueueSnapshot> {
        self.inner.tx.subscribe()
    }

    pub fn resolve_item(&self, id: &str) -> Option<(PathBuf, Option<Arc<MediaInfo>>)> {
        if !is_valid_uuid(id) {
            return None;
        }
        let data = self.inner.data.read().unwrap_or_else(|e| e.into_inner());
        data.items
            .iter()
            .find(|item| item.id == id)
            .map(|item| (item.path.clone(), item.media.clone()))
    }

    pub fn series_key_for(&self, id: &str) -> Option<String> {
        if !is_valid_uuid(id) {
            return None;
        }
        let data = self.inner.data.read().unwrap_or_else(|e| e.into_inner());
        data.items
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.series_key.clone())
    }

    pub fn probe_permits(&self) -> Arc<Semaphore> {
        Arc::clone(&self.inner.probe_permits)
    }

    pub fn broadcast_snapshot(&self) {
        if self.inner.tx.receiver_count() > 0 {
            let _ = self.inner.tx.send(self.snapshot());
        }
    }

    pub async fn enqueue_files_fast(
        &self,
        paths: &[PathBuf],
    ) -> Result<(QueueSnapshot, Vec<(String, PathBuf, ProbeCacheKey)>, Vec<(String, PathBuf)>), String> {
        let paths_owned = paths.to_vec();
        let cache = Arc::clone(&self.inner.probe_cache);
        let validated_files = tokio::task::spawn_blocking(move || {
            cache.ensure_loaded();
            let mut out = Vec::with_capacity(paths_owned.len());
            for path in &paths_owned {
                out.push(validate_and_canonicalize(path)?);
            }
            Ok::<Vec<ValidatedFile>, String>(out)
        })
        .await
        .map_err(|err| format!("file validation task failed: {err}"))??;

        let mut new_items = Vec::with_capacity(validated_files.len());
        let mut pending_probes = Vec::new();
        let mut added_pairs = Vec::with_capacity(validated_files.len());

        {
            let cache = &self.inner.probe_cache;
            for validated in validated_files {
                let id = generate_uuid_v4()
                    .map_err(|err| format!("failed to generate UUID: {err}"))?;
                let key = (
                    validated.path.clone(),
                    validated.size_bytes,
                    validated.modified_ns,
                );
                let (media, probing) = match cache.get(&key) {
                    Some(cached) => (Some(cached), false),
                    None => {
                        pending_probes.push((id.clone(), validated.path.clone(), key));
                        (None, true)
                    }
                };
                let series_key = series::series_key_for_path(&validated.path);
                added_pairs.push((id.clone(), validated.path.clone()));
                new_items.push(QueueItem {
                    id,
                    name: validated.name,
                    extension: validated.extension,
                    size_bytes: validated.size_bytes,
                    path: validated.path,
                    series_key,
                    media,
                    probing,
                });
            }
        }

        let snapshot = {
            let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
            let mut existing: HashSet<PathBuf> =
                data.items.iter().map(|item| item.path.clone()).collect();
            let mut deduped = Vec::with_capacity(new_items.len());
            for item in new_items {
                if existing.insert(item.path.clone()) {
                    deduped.push(item);
                }
            }
            let added_ids: HashSet<String> = deduped.iter().map(|it| it.id.clone()).collect();
            pending_probes.retain(|(id, _, _)| added_ids.contains(id));
            added_pairs.retain(|(id, _)| added_ids.contains(id));
            let first_new_id = deduped.first().map(|item| item.id.clone());
            let added_any = !deduped.is_empty();
            data.items.extend(deduped);
            if data.current_id.is_none() && first_new_id.is_some() {
                data.current_id = first_new_id;
            }
            let snap = if added_any { data.commit() } else { data.snapshot() };
            if added_any {
                let _ = self.inner.tx.send(snap.clone());
            }
            snap
        };
        Ok((snapshot, pending_probes, added_pairs))
    }

    pub fn update_probed_item(
        &self,
        id: &str,
        key: ProbeCacheKey,
        info: Option<MediaInfo>,
        broadcast: bool,
    ) -> bool {
        let info = info.map(Arc::new);
        if let Some(info) = &info {
            self.inner.probe_cache.insert(key, Arc::clone(info));
        }
        let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
        let mut found = false;
        if let Some(item) = data.items.iter_mut().find(|it| it.id == id) {
            item.media = info;
            item.probing = false;
            found = true;
        }
        let is_current = found && data.current_id.as_deref() == Some(id);
        if found {
            data.bump_revision();
            if (broadcast || is_current) && self.inner.tx.receiver_count() > 0 {
                let _ = self.inner.tx.send(data.snapshot());
            }
        }
        is_current
    }

    pub async fn add_files(&self, paths: &[PathBuf]) -> Result<QueueSnapshot, String> {
        let paths_owned = paths.to_vec();
        let cache = Arc::clone(&self.inner.probe_cache);
        let validated_files = tokio::task::spawn_blocking(move || {
            cache.ensure_loaded();
            let mut out = Vec::with_capacity(paths_owned.len());
            for path in &paths_owned {
                out.push(validate_and_canonicalize(path)?);
            }
            Ok::<Vec<ValidatedFile>, String>(out)
        })
        .await
        .map_err(|err| format!("file validation task failed: {err}"))??;

        let mut probed = vec![None; validated_files.len()];
        let mut to_probe: Vec<(usize, ProbeCacheKey)> = Vec::new();
        {
            let cache = &self.inner.probe_cache;
            for (idx, validated) in validated_files.iter().enumerate() {
                let key = (
                    validated.path.clone(),
                    validated.size_bytes,
                    validated.modified_ns,
                );
                if let Some(cached) = cache.get(&key) {
                    probed[idx] = Some(cached);
                } else {
                    to_probe.push((idx, key));
                }
            }
        }

        if !to_probe.is_empty() {
            let mut join_set = JoinSet::new();
            for (idx, key) in to_probe {
                let permits = Arc::clone(&self.inner.probe_permits);
                join_set.spawn(async move {
                    let _permit = permits.acquire_owned().await.ok();
                    let info = media::probe_file(&key.0).await.map(Arc::new);
                    (idx, key, info)
                });
            }

            while let Some(joined) = join_set.join_next().await {
                if let Ok((idx, key, info)) = joined {
                    if let Some(info) = &info {
                        self.inner.probe_cache.insert(key, Arc::clone(info));
                    }
                    probed[idx] = info;
                }
            }
        }

        let mut new_items = Vec::with_capacity(validated_files.len());
        for (validated, media) in validated_files.into_iter().zip(probed.into_iter()) {
            let id = generate_uuid_v4()
                .map_err(|err| format!("failed to generate UUID: {err}"))?;
            let series_key = series::series_key_for_path(&validated.path);
            new_items.push(QueueItem {
                id,
                name: validated.name,
                extension: validated.extension,
                size_bytes: validated.size_bytes,
                path: validated.path,
                series_key,
                media,
                probing: false,
            });
        }

        let snapshot = {
            let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
            let mut existing: HashSet<PathBuf> =
                data.items.iter().map(|item| item.path.clone()).collect();
            let mut deduped = Vec::with_capacity(new_items.len());
            for item in new_items {
                if existing.insert(item.path.clone()) {
                    deduped.push(item);
                }
            }
            let first_new_id = deduped.first().map(|item| item.id.clone());
            let added_any = !deduped.is_empty();
            data.items.extend(deduped);
            if data.current_id.is_none() && first_new_id.is_some() {
                data.current_id = first_new_id;
            }
            let snap = if added_any { data.commit() } else { data.snapshot() };
            if added_any {
                let _ = self.inner.tx.send(snap.clone());
            }
            snap
        };
        Ok(snapshot)
    }

    pub fn reorder_by_ids(&self, ids: &[String]) -> Result<QueueSnapshot, String> {
        let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
        if ids.len() != data.items.len() {
            return Err("ids must match the exact number of queue items".to_string());
        }

        let mut seen = HashSet::with_capacity(ids.len());
        for id in ids {
            if !is_valid_uuid(id) || !seen.insert(id.as_str()) {
                return Err(
                    "ids must be a unique permutation of current queue items".to_string(),
                );
            }
        }
        if !data.items.iter().all(|item| seen.contains(item.id.as_str())) {
            return Err("ids must be an exact permutation of current queue items".to_string());
        }

        let mut by_id: HashMap<String, QueueItem> = data
            .items
            .drain(..)
            .map(|item| (item.id.clone(), item))
            .collect();

        data.items = ids
            .iter()
            .filter_map(|id| by_id.remove(id))
            .collect();
        let snapshot = data.commit();
        let _ = self.inner.tx.send(snapshot.clone());
        Ok(snapshot)
    }

    pub fn clear(&self) -> (QueueSnapshot, Vec<String>) {
        let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
        let removed = data.items.drain(..).map(|item| item.id).collect();
        data.current_id = None;
        let snapshot = data.commit();
        let _ = self.inner.tx.send(snapshot.clone());
        (snapshot, removed)
    }

    pub fn remove(&self, id: &str) -> Option<QueueSnapshot> {
        if !is_valid_uuid(id) {
            return None;
        }

        let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
        let pos = data.items.iter().position(|item| item.id == id)?;
        data.items.remove(pos);

        if data.current_id.as_deref() == Some(id) {
            data.current_id = if pos < data.items.len() {
                Some(data.items[pos].id.clone())
            } else {
                data.items.last().map(|item| item.id.clone())
            };
        }
        let snapshot = data.commit();
        let _ = self.inner.tx.send(snapshot.clone());
        Some(snapshot)
    }

    pub fn select_removing_prev(
        &self,
        id: &str,
        remove_prev: Option<&str>,
    ) -> Option<(QueueSnapshot, Option<String>)> {
        if !is_valid_uuid(id) {
            return None;
        }

        let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
        if !data.items.iter().any(|item| item.id == id) {
            return None;
        }
        let removed = if remove_prev.is_some() && data.current_id.as_deref() == remove_prev {
            if let Some(prev) = data.current_id.clone().filter(|p| p != id) {
                if let Some(pos) = data.items.iter().position(|item| item.id == prev) {
                    data.items.remove(pos);
                    Some(prev)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        data.current_id = Some(id.to_string());
        let snapshot = data.commit();
        let _ = self.inner.tx.send(snapshot.clone());
        Some((snapshot, removed))
    }

    /// Advances `current_id` to the next item. Moving past the last item sets `current_id` to `None`.
    pub fn advance_removing_if(&self, remove_current: Option<&str>) -> (QueueSnapshot, Option<String>) {
        let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
        let mut removed = None;
        data.current_id = match (data.current_id.clone(), data.items.is_empty()) {
            (_, true) => None,
            (None, false) => Some(data.items[0].id.clone()),
            (Some(cur), false) => match data.items.iter().position(|item| item.id == cur) {
                Some(pos) => {
                    let next_id = data.items.get(pos + 1).map(|item| item.id.clone());
                    if remove_current == Some(cur.as_str()) {
                        data.items.remove(pos);
                        removed = Some(cur);
                    }
                    next_id
                }
                _ => None,
            },
        };
        let snapshot = data.commit();
        let _ = self.inner.tx.send(snapshot.clone());
        (snapshot, removed)
    }

    /// Moves `current_id` to the previous item, clamping at index 0.
    pub fn previous(&self) -> QueueSnapshot {
        let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
        data.current_id = match (&data.current_id, data.items.is_empty()) {
            (_, true) => None,
            (None, false) => data.items.last().map(|item| item.id.clone()),
            (Some(cur), false) => match data.items.iter().position(|item| &item.id == cur) {
                Some(pos) if pos > 0 => Some(data.items[pos - 1].id.clone()),
                _ => Some(data.items[0].id.clone()),
            },
        };
        let snapshot = data.commit();
        let _ = self.inner.tx.send(snapshot.clone());
        snapshot
    }

    /// Auto-advances when playback of `id` ends, only if `id` is still `current_id`.
    pub fn handle_ended_removing(
        &self,
        id: &str,
        remove_ended: bool,
    ) -> Option<(QueueSnapshot, Option<String>)> {
        if !is_valid_uuid(id) {
            return None;
        }

        let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
        if data.current_id.as_deref() != Some(id) {
            return None;
        }
        let pos = data.items.iter().position(|item| item.id == id)?;
        let mut removed = None;
        data.current_id = data.items.get(pos + 1).map(|item| item.id.clone());
        if remove_ended {
            data.items.remove(pos);
            removed = Some(id.to_string());
        }
        let snapshot = data.commit();
        let _ = self.inner.tx.send(snapshot.clone());
        Some((snapshot, removed))
    }
}

pub fn validate_and_canonicalize(path: &Path) -> Result<ValidatedFile, String> {
    if path.as_os_str().is_empty() {
        return Err("path cannot be empty".to_string());
    }
    if path.to_string_lossy().contains('\0') {
        return Err("path contains NUL byte".to_string());
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(format!("path traversal rejected: '{}'", path.display()));
    }

    let canonical = fs::canonicalize(path)
        .map_err(|err| format!("cannot access '{}': {err}", path.display()))?;
    let canonical_meta = fs::metadata(&canonical)
        .map_err(|err| format!("cannot access '{}': {err}", canonical.display()))?;
    if !canonical_meta.is_file() {
        return Err(format!("not a regular file: '{}'", path.display()));
    }

    let name = canonical
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let extension = canonical
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let modified_ns = canonical_meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    Ok(ValidatedFile {
        path: canonical,
        name,
        extension,
        size_bytes: canonical_meta.len(),
        modified_ns,
    })
}

pub fn generate_uuid_v4() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    let mut out = String::with_capacity(36);
    for (i, b) in bytes.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

pub fn is_valid_uuid(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !matches!(b, b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[tokio::test]
    async fn add_deduplicates_tracks_revision_and_selects_new_item_when_exhausted() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("waboocast_queue_test_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let ep1 = dir.join("ep1.mp4");
        let ep2 = dir.join("ep2.mp4");
        fs::write(&ep1, b"ep1").unwrap();
        fs::write(&ep2, b"ep2").unwrap();

        let q = QueueState::new();
        let snap1 = q.add_files(&[ep1.clone()]).await.unwrap();
        assert_eq!(snap1.items.len(), 1);
        let ep1_id = snap1.items[0].id.clone();
        assert_eq!(snap1.current_id.as_deref(), Some(ep1_id.as_str()));
        let rev1 = snap1.revision;
        assert!(rev1 > 0);

        // Re-adding the same file is deduplicated and does not duplicate items.
        let snap_dup = q.add_files(&[ep1.clone()]).await.unwrap();
        assert_eq!(snap_dup.items.len(), 1);
        assert_eq!(snap_dup.current_id.as_deref(), Some(ep1_id.as_str()));

        // Exhaust queue so current_id becomes None.
        let (snap_end, _) = q.advance_removing_if(None);
        assert!(snap_end.current_id.is_none());
        assert!(snap_end.revision > rev1);

        // Adding a new episode to an exhausted queue selects the new episode, not ep1.
        let snap2 = q.add_files(&[ep2.clone()]).await.unwrap();
        assert_eq!(snap2.items.len(), 2);
        let ep2_id = snap2.items[1].id.clone();
        assert_eq!(snap2.current_id.as_deref(), Some(ep2_id.as_str()));
        assert!(snap2.revision > snap_end.revision);

        // A delayed decision about ep1 must never remove ep2.
        let (_, removed) = q.select_removing_prev(&ep1_id, Some(&ep1_id)).unwrap();
        assert_eq!(removed, None);
        let (next, removed) = q.advance_removing_if(Some(&ep2_id));
        assert_eq!(removed, None);
        assert_eq!(next.items.len(), 2);
        let (last, removed) = q.handle_ended_removing(&ep2_id, true).unwrap();
        assert_eq!(removed, Some(ep2_id));
        assert_eq!(last.items.len(), 1);
        assert!(last.current_id.is_none());
        assert!(ep2.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn update_probed_item_without_broadcast_still_advances_revision() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("waboocast_probe_rev_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let ep1 = dir.join("ep1.mp4");
        let ep2 = dir.join("ep2.mp4");
        fs::write(&ep1, b"ep1").unwrap();
        fs::write(&ep2, b"ep2").unwrap();

        let q = QueueState::new();
        let (snap0, pending, _) = q.enqueue_files_fast(&[ep1, ep2]).await.unwrap();
        assert_eq!(pending.len(), 2);
        assert!(snap0.items.iter().all(|it| it.probing));

        // Probe the non-current item with broadcast=false (simulating N % 4 != 0).
        let (id2, _, key2) = pending[1].clone();
        q.update_probed_item(&id2, key2, None, false);

        let snap1 = q.snapshot();
        assert!(
            snap1.revision > snap0.revision,
            "probing completion must advance revision so final broadcast_snapshot is not dropped"
        );
        assert!(!snap1.items[1].probing);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn probe_results_are_emitted_only_on_request_and_with_the_latest_revision() {
        let dir = std::env::temp_dir().join(format!("waboocast_emit_{}", generate_uuid_v4().unwrap()));
        fs::create_dir_all(&dir).unwrap();
        let files = ["1.mp4", "2.mp4", "3.mp4"].map(|name| dir.join(name));
        for file in &files {
            fs::write(file, b"x").unwrap();
        }
        let q = QueueState::new();
        let (start, pending, _) = q.enqueue_files_fast(&files).await.unwrap();
        let mut rx = q.subscribe();

        let probe = |i: usize, broadcast| {
            let (id, _, key) = pending[i].clone();
            q.update_probed_item(&id, key, None, broadcast)
        };
        assert!(!probe(1, false));
        assert!(rx.try_recv().is_err());

        assert!(!probe(2, true));
        let sent = rx.try_recv().unwrap();
        assert_eq!(sent.revision, start.revision + 2);
        assert!(sent.items[0].probing && !sent.items[1].probing && !sent.items[2].probing);

        // The current item is always emitted.
        assert!(probe(0, false));
        assert_eq!(rx.try_recv().unwrap(), q.snapshot());

        // A removed item changes nothing.
        q.remove(&pending[1].0).unwrap();
        let _ = rx.try_recv();
        let before = q.snapshot();
        assert!(!probe(1, true));
        assert_eq!(q.snapshot(), before);
        assert!(rx.try_recv().is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn metadata_is_reused_after_a_restart_until_the_file_changes() {
        let dir = std::env::temp_dir().join(format!("waboocast_restart_{}", generate_uuid_v4().unwrap()));
        fs::create_dir_all(&dir).unwrap();
        let video = dir.join("ep1.mp4");
        let cache_file = dir.join("cache.jsonl");
        fs::write(&video, b"one").unwrap();
        let info = media::parse_ffprobe_json(r#"{"format":{"format_name":"mp4"}}"#).unwrap();

        let session = |expect_cached: bool| {
            let runtime = tokio::runtime::Builder::new_multi_thread().build().unwrap();
            runtime.block_on(async {
                let q = QueueState::with_cache_file(Some(cache_file.clone()));
                let (snap, mut pending, _) =
                    q.enqueue_files_fast(std::slice::from_ref(&video)).await.unwrap();
                assert_eq!(pending.is_empty(), expect_cached);
                assert_eq!(snap.items[0].probing, !expect_cached);
                assert_eq!(snap.items[0].media.as_deref(), expect_cached.then_some(&info));
                if let Some((id, _, key)) = pending.pop() {
                    q.update_probed_item(&id, key, Some(info.clone()), false);
                }
            });
        };
        session(false);
        session(true);
        fs::write(&video, b"changed").unwrap();
        session(false);
        session(true);

        let _ = fs::remove_dir_all(&dir);
    }
}
