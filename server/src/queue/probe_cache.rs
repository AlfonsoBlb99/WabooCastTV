use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Once};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::ProbeCacheKey;
use crate::media::MediaInfo;

/// Bump whenever `MediaInfo`, the ffprobe arguments or the direct-play rules change.
const CACHE_VERSION: u32 = 1;
const MAX_ENTRIES: usize = 2048;
const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
const SAVE_DELAY: Duration = Duration::from_millis(500);

#[derive(Serialize, Deserialize)]
struct Header {
    version: u32,
}

#[derive(Clone, Serialize, Deserialize)]
struct Record {
    path: PathBuf,
    size_bytes: u64,
    modified_ns: u128,
    info: Arc<MediaInfo>,
}

struct Entry {
    size_bytes: u64,
    modified_ns: u128,
    info: Arc<MediaInfo>,
    last_used: u64,
}

#[derive(Default)]
struct Entries {
    by_path: HashMap<PathBuf, Entry>,
    clock: u64,
    dirty: bool,
    saving: bool,
}

impl Entries {
    fn get(&mut self, (path, size_bytes, modified_ns): &ProbeCacheKey) -> Option<Arc<MediaInfo>> {
        self.clock += 1;
        let entry = self.by_path.get_mut(path)?;
        if entry.size_bytes != *size_bytes || entry.modified_ns != *modified_ns {
            return None;
        }
        entry.last_used = self.clock;
        Some(Arc::clone(&entry.info))
    }

    fn insert(&mut self, (path, size_bytes, modified_ns): ProbeCacheKey, info: Arc<MediaInfo>) {
        if self.by_path.len() >= MAX_ENTRIES && !self.by_path.contains_key(&path) {
            let oldest = self
                .by_path
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(path, _)| path.clone());
            if let Some(oldest) = oldest {
                self.by_path.remove(&oldest);
            }
        }
        self.clock += 1;
        self.by_path.insert(
            path,
            Entry {
                size_bytes,
                modified_ns,
                info,
                last_used: self.clock,
            },
        );
    }

    fn newest_first(&self) -> Vec<Record> {
        let mut entries: Vec<_> = self.by_path.iter().collect();
        entries.sort_unstable_by_key(|(_, entry)| std::cmp::Reverse(entry.last_used));
        entries
            .into_iter()
            .map(|(path, entry)| Record {
                path: path.clone(),
                size_bytes: entry.size_bytes,
                modified_ns: entry.modified_ns,
                info: Arc::clone(&entry.info),
            })
            .collect()
    }
}

/// LRU cache of ffprobe results, one entry per path, persisted as JSON lines.
/// Disk problems only cost a new probe, so they never fail a queue operation.
pub(super) struct ProbeCache {
    entries: Mutex<Entries>,
    file: Option<PathBuf>,
    loaded: Once,
}

impl ProbeCache {
    pub(super) fn new(file: Option<PathBuf>) -> Self {
        Self {
            entries: Mutex::default(),
            file,
            loaded: Once::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Entries> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reads the file on first use. Blocking: call it from `spawn_blocking`, before any insert.
    pub(super) fn ensure_loaded(&self) {
        self.loaded.call_once(|| {
            let Some(file) = &self.file else { return };
            let records = read_records(file);
            let mut entries = self.lock();
            for record in records.into_iter().rev() {
                entries.insert(
                    (record.path, record.size_bytes, record.modified_ns),
                    record.info,
                );
            }
        });
    }

    pub(super) fn get(&self, key: &ProbeCacheKey) -> Option<Arc<MediaInfo>> {
        self.lock().get(key)
    }

    pub(super) fn insert(self: &Arc<Self>, key: ProbeCacheKey, info: Arc<MediaInfo>) {
        let mut entries = self.lock();
        entries.insert(key, info);
        if self.file.is_none() {
            return;
        }
        entries.dirty = true;
        if !entries.saving {
            entries.saving = true;
            let cache = Arc::clone(self);
            // A started blocking task finishes before the runtime shuts down, so a clean exit
            // keeps the last results.
            tokio::task::spawn_blocking(move || cache.save_until_clean());
        }
    }

    /// Only one writer runs at a time. The delay groups a burst of probes into one write.
    fn save_until_clean(&self) {
        let Some(file) = &self.file else { return };
        loop {
            std::thread::sleep(SAVE_DELAY);
            let records = {
                let mut entries = self.lock();
                entries.dirty = false;
                entries.newest_first()
            };
            if let Err(err) = write_records(file, &records) {
                eprintln!("warning: cannot save media metadata cache: {err}");
            }
            let mut entries = self.lock();
            if !entries.dirty {
                entries.saving = false;
                return;
            }
        }
    }
}

fn read_records(file: &Path) -> Vec<Record> {
    let mut raw = Vec::new();
    let read = File::open(file)
        .and_then(|f| f.take(MAX_FILE_BYTES as u64 + 1).read_to_end(&mut raw));
    if read.is_err() || raw.len() > MAX_FILE_BYTES {
        return Vec::new();
    }
    let mut lines = raw.split(|byte| *byte == b'\n');
    let version = lines
        .next()
        .and_then(|line| serde_json::from_slice::<Header>(line).ok())
        .map(|header| header.version);
    if version != Some(CACHE_VERSION) {
        return Vec::new();
    }
    lines
        .filter_map(|line| serde_json::from_slice(line).ok())
        .take(MAX_ENTRIES)
        .collect()
}

/// Replaces the file atomically, dropping the least recent records that exceed the size limit.
// shortcut: with two servers running the last writer wins, merge on save if that becomes common.
fn write_records(file: &Path, records: &[Record]) -> io::Result<()> {
    let mut out = serde_json::to_vec(&Header {
        version: CACHE_VERSION,
    })?;
    for record in records {
        // Paths that are not valid Unicode cannot be stored as JSON.
        let Ok(line) = serde_json::to_vec(record) else {
            continue;
        };
        if out.len() + 1 + line.len() > MAX_FILE_BYTES {
            break;
        }
        out.push(b'\n');
        out.extend_from_slice(&line);
    }

    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = file.with_extension(format!("{}.tmp", std::process::id()));
    let result = fs::write(&temp, out).and_then(|()| fs::rename(&temp, file));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

pub(super) fn default_file() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    #[cfg(windows)]
    let dir = std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join("WabooCast"));
    #[cfg(not(windows))]
    let dir = std::env::var_os("HOME").map(|dir| PathBuf::from(dir).join(".cache/waboocast"));
    dir.map(|dir| dir.join("media_probes.jsonl"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(title: &str) -> Arc<MediaInfo> {
        let json = format!(
            r#"{{"format":{{"format_name":"mp4","duration":"1.5"}},
                "streams":[{{"codec_type":"audio","codec_name":"aac","tags":{{"title":"{title}"}}}}],
                "chapters":[{{"start_time":"0","end_time":"1"}}]}}"#
        );
        Arc::new(crate::media::parse_ffprobe_json(&json).unwrap())
    }

    fn key(name: &str) -> ProbeCacheKey {
        (PathBuf::from(name), 10, 1_800_000_000_123_456_789)
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let id = crate::queue::generate_uuid_v4().unwrap();
            let dir = std::env::temp_dir().join(format!("waboocast_probe_cache_{id}"));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn reopen(file: &Path) -> Arc<ProbeCache> {
        let cache = Arc::new(ProbeCache::new(Some(file.to_path_buf())));
        cache.ensure_loaded();
        cache
    }

    #[test]
    fn changed_size_or_mtime_misses_and_the_new_probe_replaces_the_old_entry() {
        let mut entries = Entries::default();
        let old = key("a.mp4");
        entries.insert(old.clone(), info("old"));

        let resized = (old.0.clone(), old.1 + 1, old.2);
        let touched = (old.0.clone(), old.1, old.2 + 1);
        assert!(entries.get(&resized).is_none());
        assert!(entries.get(&touched).is_none());
        assert!(entries.get(&old).is_some());

        entries.insert(touched.clone(), info("new"));
        assert_eq!(entries.by_path.len(), 1);
        assert_eq!(entries.get(&touched), Some(info("new")));
        assert!(entries.get(&old).is_none());
    }

    #[test]
    fn full_cache_evicts_only_the_least_recently_used_entry() {
        let mut entries = Entries::default();
        let shared = info("x");
        for i in 0..MAX_ENTRIES {
            entries.insert(key(&i.to_string()), Arc::clone(&shared));
        }
        assert!(entries.get(&key("0")).is_some());
        entries.insert(key("new"), shared);

        assert_eq!(entries.by_path.len(), MAX_ENTRIES);
        assert!(entries.get(&key("1")).is_none());
        for kept in ["0", "2", "new"] {
            assert!(entries.get(&key(kept)).is_some(), "{kept} was evicted");
        }
    }

    #[test]
    fn inserts_survive_a_clean_shutdown_and_keep_their_recency() {
        let dir = TempDir::new();
        let file = dir.0.join("nested").join("cache.jsonl");
        let runtime = tokio::runtime::Builder::new_multi_thread().build().unwrap();
        runtime.block_on(async {
            let cache = reopen(&file);
            cache.insert(key("a.mp4"), info("a"));
            cache.insert(key("b.mp4"), info("b"));
            cache.get(&key("a.mp4"));
        });
        drop(runtime);

        let cache = reopen(&file);
        let order: Vec<_> = cache.lock().newest_first().into_iter().map(|r| r.path).collect();
        assert_eq!(order, [PathBuf::from("a.mp4"), PathBuf::from("b.mp4")]);
        assert_eq!(cache.get(&key("a.mp4")), Some(info("a")));
        let files = fs::read_dir(file.parent().unwrap()).unwrap().count();
        assert_eq!(files, 1, "temporary file left behind");
    }

    #[test]
    fn insert_during_a_write_is_saved_by_the_same_writer() {
        let dir = TempDir::new();
        let file = dir.0.join("cache.jsonl");
        let runtime = tokio::runtime::Builder::new_multi_thread().build().unwrap();
        runtime.block_on(async {
            let cache = reopen(&file);
            cache.insert(key("a.mp4"), info("a"));
            while !file.exists() {
                std::thread::sleep(Duration::from_millis(5));
            }
            cache.insert(key("b.mp4"), info("b"));
        });
        drop(runtime);

        let cache = reopen(&file);
        assert!(cache.get(&key("a.mp4")).is_some());
        assert!(cache.get(&key("b.mp4")).is_some());
    }

    #[test]
    fn other_versions_oversized_and_damaged_files_are_tolerated() {
        let dir = TempDir::new();
        let file = dir.0.join("cache.jsonl");
        let (path, size_bytes, modified_ns) = key("a.mp4");
        let record = Record { path, size_bytes, modified_ns, info: info("a") };
        write_records(&file, &[record]).unwrap();
        let valid = fs::read_to_string(&file).unwrap();
        assert_eq!(read_records(&file).len(), 1);

        fs::write(&file, format!("{valid}\n{{\"path\":\"cut")).unwrap();
        assert_eq!(read_records(&file).len(), 1);

        let current = format!("\"version\":{CACHE_VERSION}");
        fs::write(&file, valid.replace(&current, "\"version\":999")).unwrap();
        assert!(read_records(&file).is_empty());

        fs::write(&file, b"\xff\x00 not json").unwrap();
        assert!(read_records(&file).is_empty());

        fs::write(&file, valid + &"\n".repeat(MAX_FILE_BYTES)).unwrap();
        assert!(read_records(&file).is_empty());
    }

    #[test]
    fn size_limit_drops_the_oldest_records() {
        let dir = TempDir::new();
        let file = dir.0.join("cache.jsonl");
        let big = info(&"x".repeat(MAX_FILE_BYTES / 3));
        let records: Vec<_> = ["newest", "middle", "oldest"]
            .map(|name| {
                let (path, size_bytes, modified_ns) = key(name);
                Record { path, size_bytes, modified_ns, info: Arc::clone(&big) }
            })
            .into();
        write_records(&file, &records).unwrap();

        let kept: Vec<_> = read_records(&file).into_iter().map(|r| r.path).collect();
        assert_eq!(kept, [PathBuf::from("newest"), PathBuf::from("middle")]);
    }
}
