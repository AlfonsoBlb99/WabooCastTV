use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::media::MediaInfo;

pub(crate) const DEFAULT_FAILURE_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_REASON_CHARS: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct QsvDecodeKey {
    pub(crate) codec: String,
    pub(crate) bit_depth: u8,
}

impl QsvDecodeKey {
    pub(crate) fn from_media_info(info: &MediaInfo) -> Option<Self> {
        let codec = normalize_codec(info.video_codec.as_deref()?)?;
        let bit_depth = infer_bit_depth(
            info.video_pix_fmt.as_deref(),
            info.video_profile.as_deref(),
        )?;
        Some(Self { codec, bit_depth })
    }
}

fn normalize_codec(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "" => None,
        "h265" => Some("hevc".to_string()),
        "avc" => Some("h264".to_string()),
        _ => Some(lower),
    }
}

fn infer_bit_depth(pix_fmt: Option<&str>, profile: Option<&str>) -> Option<u8> {
    if let Some(fmt) = pix_fmt {
        let f = fmt.trim().to_ascii_lowercase();
        if f.contains("10le")
            || f.contains("10be")
            || f.starts_with("p010")
            || f.starts_with("p210")
            || f.starts_with("p410")
        {
            return Some(10);
        }
        if f.contains("12le")
            || f.contains("12be")
            || f.starts_with("p012")
            || f.starts_with("p212")
            || f.starts_with("p412")
        {
            return Some(12);
        }
        if f.contains("16le") || f.contains("16be") || f.starts_with("p016") {
            return Some(16);
        }
        if matches!(
            f.as_str(),
            "yuv420p"
                | "yuvj420p"
                | "yuv422p"
                | "yuvj422p"
                | "yuv444p"
                | "yuvj444p"
                | "nv12"
                | "nv21"
                | "gray"
                | "gbrp"
                | "rgb24"
                | "bgr24"
        ) {
            return Some(8);
        }
    }

    if let Some(prof) = profile {
        let p = prof.trim().to_ascii_lowercase();
        if p.contains("10") {
            return Some(10);
        }
        if p.contains("12") {
            return Some(12);
        }
    }

    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FailedEntry {
    failed_at: Instant,
    reason: String,
}

pub(crate) struct QsvDecodeCache {
    failure_ttl: Duration,
    failures: Mutex<HashMap<QsvDecodeKey, FailedEntry>>,
}

impl QsvDecodeCache {
    pub(crate) fn new(failure_ttl: Duration) -> Self {
        Self {
            failure_ttl,
            failures: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn cached_failure_reason(&self, key: &QsvDecodeKey) -> Option<String> {
        self.cached_failure_reason_at(key, Instant::now())
    }

    pub(crate) fn cached_failure_reason_at(&self, key: &QsvDecodeKey, now: Instant) -> Option<String> {
        let mut map = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        let entry = map.get(key)?;
        if now.saturating_duration_since(entry.failed_at) >= self.failure_ttl {
            map.remove(key);
            return None;
        }
        Some(entry.reason.clone())
    }

    pub(crate) fn record_failure(&self, key: QsvDecodeKey, reason: String) -> Duration {
        self.record_failure_at(key, reason, Instant::now());
        self.failure_ttl
    }

    pub(crate) fn record_failure_at(&self, key: QsvDecodeKey, reason: String, now: Instant) {
        let mut map = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        map.insert(
            key,
            FailedEntry {
                failed_at: now,
                reason,
            },
        );
    }

    pub(crate) fn record_success(&self, key: &QsvDecodeKey) {
        let mut map = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(key);
    }
}

pub(crate) fn global() -> &'static QsvDecodeCache {
    static CACHE: OnceLock<QsvDecodeCache> = OnceLock::new();
    CACHE.get_or_init(|| QsvDecodeCache::new(DEFAULT_FAILURE_TTL))
}

/// Returns a concise reason when FFmpeg stderr clearly points to a QSV decode/hwaccel failure.
/// Returns `None` for unrelated errors (missing/corrupt input, permissions, audio, pipe I/O)
/// so transient or file-specific errors cannot poison the in-memory cache.
pub(crate) fn classify_qsv_decode_failure(stderr: &str, decoder: &str) -> Option<String> {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }

    for line in &lines {
        let lower = line.to_ascii_lowercase();
        if is_unrelated_input_error(&lower) {
            return None;
        }
    }

    let decoder_lower = decoder.to_ascii_lowercase();
    for line in &lines {
        let lower = line.to_ascii_lowercase();
        if lower.contains("invalid data found when processing input") {
            continue;
        }
        // QSV also labels the scaler and H.264 encoder. Their failures do
        // not establish that the source codec cannot be decoded.
        if lower.contains("vpp_qsv") || lower.contains("encoder") || lower.contains("enc:") {
            continue;
        }
        let mentions_qsv = lower.contains(&decoder_lower)
            || (lower.contains("avhwdevicecontext") && lower.contains("mfx"));
        let indicates_failure = lower.contains("unsupported")
            || lower.contains("not supported")
            || lower.contains("unknown decoder")
            || lower.contains("no device")
            || lower.contains("function not implemented");
        if mentions_qsv && indicates_failure {
            return Some(truncate_reason(line));
        }
    }

    None
}

fn is_unrelated_input_error(lower: &str) -> bool {
    lower.contains("no such file or directory")
        || lower.contains("permission denied")
        || lower.contains("error opening input")
        || lower.contains("moov atom not found")
}

fn truncate_reason(line: &str) -> String {
    if line.chars().count() <= MAX_REASON_CHARS {
        return line.to_string();
    }
    let mut out: String = line.chars().take(MAX_REASON_CHARS.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media_with(codec: Option<&str>, profile: Option<&str>, pix_fmt: Option<&str>) -> MediaInfo {
        MediaInfo {
            duration_ms: Some(60_000),
            format_name: Some("mp4".to_string()),
            video_codec: codec.map(str::to_string),
            video_profile: profile.map(str::to_string),
            video_pix_fmt: pix_fmt.map(str::to_string),
            color_transfer: None,
            width: Some(1920),
            height: Some(1080),
            audio_tracks: Vec::new(),
            subtitle_tracks: Vec::new(),
            chapters: Vec::new(),
            direct_play: false,
        }
    }

    #[test]
    fn key_distinguishes_codec_and_bit_depth() {
        let hevc_8 = QsvDecodeKey::from_media_info(&media_with(
            Some("hevc"),
            Some("Main"),
            Some("yuv420p"),
        ))
        .expect("hevc 8-bit key");
        let hevc_10 = QsvDecodeKey::from_media_info(&media_with(
            Some("H265"),
            Some("Main 10"),
            Some("yuv420p10le"),
        ))
        .expect("hevc 10-bit key");
        let h264_nv12 = QsvDecodeKey::from_media_info(&media_with(
            Some("h264"),
            Some("High"),
            Some("nv12"),
        ))
        .expect("h264 nv12 key");

        assert_eq!(
            hevc_8,
            QsvDecodeKey {
                codec: "hevc".to_string(),
                bit_depth: 8,
            }
        );
        assert_eq!(
            hevc_10,
            QsvDecodeKey {
                codec: "hevc".to_string(),
                bit_depth: 10,
            }
        );
        assert_eq!(
            h264_nv12,
            QsvDecodeKey {
                codec: "h264".to_string(),
                bit_depth: 8,
            }
        );
        assert_ne!(hevc_8, hevc_10);
        assert_ne!(hevc_8, h264_nv12);
    }

    #[test]
    fn cache_isolates_entries_expires_after_ttl_and_clears_on_success() {
        let cache = QsvDecodeCache::new(Duration::from_secs(60));
        let t0 = Instant::now();
        let hevc_8 = QsvDecodeKey {
            codec: "hevc".to_string(),
            bit_depth: 8,
        };
        let h264_8 = QsvDecodeKey {
            codec: "h264".to_string(),
            bit_depth: 8,
        };

        assert!(cache.cached_failure_reason_at(&hevc_8, t0).is_none());

        cache.record_failure_at(
            hevc_8.clone(),
            "Error querying IO surface: unsupported (-3)".to_string(),
            t0,
        );

        assert_eq!(
            cache
                .cached_failure_reason_at(&hevc_8, t0 + Duration::from_secs(59))
                .as_deref(),
            Some("Error querying IO surface: unsupported (-3)")
        );
        assert!(cache
            .cached_failure_reason_at(&h264_8, t0 + Duration::from_secs(1))
            .is_none());

        // Expired once elapsed >= TTL.
        assert!(cache
            .cached_failure_reason_at(&hevc_8, t0 + Duration::from_secs(60))
            .is_none());

        // Recording success clears a cached failure immediately.
        cache.record_failure_at(hevc_8.clone(), "temporary".to_string(), t0);
        assert!(cache
            .cached_failure_reason_at(&hevc_8, t0 + Duration::from_secs(1))
            .is_some());
        cache.record_success(&hevc_8);
        assert!(cache
            .cached_failure_reason_at(&hevc_8, t0 + Duration::from_secs(1))
            .is_none());
    }

    #[test]
    fn classifier_accepts_qsv_decode_errors_and_rejects_unrelated_errors() {
        let io_surface =
            "[hevc_qsv @ 000001e3] Error querying IO surface: unsupported (-3)\n[hevc_qsv @ 000001e3] Invalid data found when processing input";
        assert_eq!(
            classify_qsv_decode_failure(io_surface, "hevc_qsv").as_deref(),
            Some("[hevc_qsv @ 000001e3] Error querying IO surface: unsupported (-3)")
        );

        let mfx_init =
            "[AVHWDeviceContext @ 0x1] Error initializing an internal MFX session: unsupported (-3)";
        assert!(classify_qsv_decode_failure(mfx_init, "hevc_qsv").is_some());

        let unknown_decoder = "Unknown decoder 'hevc_qsv'";
        assert!(classify_qsv_decode_failure(unknown_decoder, "hevc_qsv").is_some());

        // Unrelated errors must never poison the cache.
        assert!(classify_qsv_decode_failure("", "hevc_qsv").is_none());
        for error in [
            "[Parsed_vpp_qsv_0 @ 0x1] Unsupported scaling mode",
            "[h264_qsv @ 0x1] unsupported encoder profile",
            "[hevc_qsv @ 0x1] Error decoding corrupt packet",
        ] {
            assert!(classify_qsv_decode_failure(error, "hevc_qsv").is_none());
        }
        assert!(classify_qsv_decode_failure(
            "qsv_sample.mkv: No such file or directory",
            "hevc_qsv"
        )
        .is_none());
        assert!(classify_qsv_decode_failure(
            "[hevc_qsv @ 0x1] Invalid data found when processing input",
            "hevc_qsv"
        )
        .is_none());
        assert!(classify_qsv_decode_failure(
            "[mov,mp4 @ 0x1] moov atom not found",
            "hevc_qsv"
        )
        .is_none());
        assert!(classify_qsv_decode_failure(
            "[aac @ 0x1] channel element 0.0 is not allocated",
            "hevc_qsv"
        )
        .is_none());
        assert!(classify_qsv_decode_failure(
            "av_interleaved_write_frame(): Broken pipe",
            "hevc_qsv"
        )
        .is_none());
    }
}
