use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, RwLock};

use axum::body::Bytes;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::sync::{broadcast, Notify, Semaphore};

use crate::media::SubtitleTrack;
use crate::queue::{generate_uuid_v4, is_valid_uuid, QueueState};

pub const MAX_EXTERNAL_SUBTITLES: usize = 32;
const MAX_EMBEDDED_CACHE_ENTRIES: usize = 16;
const MAX_EMBEDDED_CACHE_BYTES: usize = 8 * 1024 * 1024;
const MAX_CONCURRENT_SUB_EXTRACTIONS: usize = 2;
const BROADCAST_CAPACITY: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubtitleFormat {
    Srt,
    Ass,
}

fn language_hint(label: &str, content: &str) -> Option<String> {
    let languages = [
        (
            "es",
            "es spa esp spanish español castellano latino",
            " que los las una pero por para como está con del eso",
        ),
        (
            "en",
            "en eng english inglés",
            " the and you your that this what have with are it's",
        ),
        (
            "de",
            "deu ger german deutsch alemán",
            " ich das der die und ist nicht sie wir ein",
        ),
        (
            "fr",
            "fr fra fre french français",
            " les des une pour vous dans est pas avec",
        ),
        (
            "it",
            "it ita italian italiano",
            " che gli non sono della per questo anche",
        ),
        (
            "pt",
            "pt por portuguese português",
            " não para uma com você isso estou",
        ),
    ];
    let name = label.to_lowercase();
    for token in name.split(|c: char| !c.is_alphabetic()).rev() {
        if token == "de" && (name.ends_with(".de.srt") || name.starts_with("de.")) {
            return Some("de".into());
        }
        for (code, aliases, _) in languages {
            if aliases.split_whitespace().any(|a| a == token) {
                return Some(code.into());
            }
        }
    }
    let sample: String = content
        .chars()
        .take(24000)
        .collect::<String>()
        .to_lowercase();
    let mut scores = [0usize; 6];
    for word in sample
        .split(|c: char| !c.is_alphabetic() && c != '\'')
        .filter(|w| !w.is_empty())
    {
        for (i, (_, _, words)) in languages.iter().enumerate() {
            if words.split_whitespace().any(|w| w == word) {
                scores[i] += 1;
            }
        }
    }
    let best = (0..scores.len()).max_by_key(|&i| scores[i])?;
    (scores[best] >= 5
        && scores
            .iter()
            .enumerate()
            .all(|(i, &n)| i == best || scores[best] > n * 2))
    .then(|| languages[best].0.to_string())
}

fn timestamp(t: &str) -> Option<i64> {
    let b = t.as_bytes();
    if b.len() != 12 || b[2] != b':' || b[5] != b':' || !matches!(b[8], b',' | b'.') {
        return None;
    }
    let n = |a, b| t.get(a..b)?.parse::<u32>().ok().map(i64::from);
    Some(((n(0, 2)? * 60 + n(3, 5)?) * 60 + n(6, 8)?) * 1000 + n(9, 12)?)
}

fn timing(line: &str) -> Option<(i64, i64)> {
    let (a, b) = line.split_once("-->")?;
    Some((
        timestamp(a.trim())?,
        timestamp(b.split_whitespace().next()?)?,
    ))
}

fn shifted_srt(original: &str, offset: i64) -> String {
    if offset == 0 {
        return original.to_owned();
    }
    let stamp = |ms: i64| {
        format!(
            "{:02}:{:02}:{:02},{:03}",
            ms / 3600000,
            ms / 60000 % 60,
            ms / 1000 % 60,
            ms % 1000
        )
    };
    let mut out = String::with_capacity(original.len());
    for block in original.replace("\r\n", "\n").split("\n\n") {
        let times = block.lines().find_map(timing);
        if times.is_some_and(|(_, end)| end + offset <= 0) {
            continue;
        }
        for line in block.lines() {
            if let Some((a, b)) = timing(line) {
                let suffix = &line.split_once("-->").unwrap().1.trim_start()[12..];
                out.push_str(&format!(
                    "{} --> {}{}",
                    stamp((a + offset).max(0)),
                    stamp((b + offset).max(0)),
                    suffix
                ));
            } else {
                out.push_str(line);
            }
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

fn ass_timestamp(t: &str) -> Option<i64> {
    let mut parts = t.trim().splitn(3, ':');
    let hours: u32 = parts.next()?.parse().ok()?;
    let minutes: u32 = parts.next()?.parse().ok()?;
    let (seconds, centis) = parts.next()?.split_once('.')?;
    if centis.len() != 2 {
        return None;
    }
    let seconds: u32 = seconds.parse().ok()?;
    let centis: u32 = centis.parse().ok()?;
    let total_seconds = (i64::from(hours) * 60 + i64::from(minutes)) * 60 + i64::from(seconds);
    Some(total_seconds * 1000 + i64::from(centis) * 10)
}

fn shifted_ass(original: &str, offset: i64) -> String {
    let stamp = |ms: i64| {
        format!(
            "{}:{:02}:{:02}.{:02}",
            ms / 3600000,
            ms / 60000 % 60,
            ms / 1000 % 60,
            ms / 10 % 100
        )
    };
    let mut out = String::with_capacity(original.len());
    for line in original.lines() {
        let mut columns = line.splitn(4, ',');
        let times = line.starts_with("Dialogue:").then(|| {
            let layer = columns.next()?;
            let start = ass_timestamp(columns.next()?)?;
            let end = ass_timestamp(columns.next()?)?;
            Some((layer, start + offset, end + offset, columns.next()?))
        });
        match times.flatten() {
            Some((_, _, end, _)) if end <= 0 => continue,
            Some((layer, start, end, rest)) => out.push_str(&format!(
                "{layer},{},{},{rest}",
                stamp(start.max(0)),
                stamp(end)
            )),
            None => out.push_str(line),
        }
        out.push('\n');
    }
    out
}

/// Rebases a sidecar onto an FFmpeg segment that starts at `start_ms`.
pub fn segment_content(format: SubtitleFormat, content: &str, start_ms: u64) -> String {
    let offset = -i64::try_from(start_ms).unwrap_or(i64::MAX);
    match format {
        _ if offset == 0 => content.to_owned(),
        SubtitleFormat::Srt => shifted_srt(content, offset),
        SubtitleFormat::Ass => shifted_ass(content, offset),
    }
}

impl ExternalSubtitle {
    pub fn timed_content(&self) -> String {
        shifted_srt(&self.content, self.offset_ms)
    }
}

impl SubtitleFormat {
    pub fn content_type(self) -> &'static str {
        match self {
            Self::Srt => "application/x-subrip; charset=utf-8",
            Self::Ass => "text/x-ssa; charset=utf-8",
        }
    }

    pub fn ffmpeg_format(self) -> &'static str {
        match self {
            Self::Srt => "srt",
            Self::Ass => "ass",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Srt => "srt",
            Self::Ass => "ass",
        }
    }

    pub fn from_codec_name(codec: &str) -> Option<Self> {
        match codec.to_ascii_lowercase().as_str() {
            "ass" | "ssa" => Some(Self::Ass),
            "subrip" | "srt" | "webvtt" | "mov_text" | "text" | "utf8" => Some(Self::Srt),
            _ => None,
        }
    }
}

const WIN1252_80_9F: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

fn has_binary_control_chars(s: &str) -> bool {
    s.bytes()
        .any(|b| b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r'))
}

/// Normalizes subtitle bytes (UTF-8 with/without BOM, UTF-16 LE/BE with BOM, or
/// Windows-1252 / ISO-8859-1) into clean UTF-8 without BOM or Matroska NUL padding.
pub fn normalize_subtitle_to_utf8(raw: &[u8]) -> Result<String, String> {
    if raw.is_empty() {
        return Err("subtitle payload cannot be empty".to_string());
    }

    let decoded = if let Some(rest) = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        std::str::from_utf8(rest)
            .map(str::to_string)
            .map_err(|_| "invalid UTF-8 subtitle payload".to_string())?
    } else if let Some(rest) = raw.strip_prefix(&[0xFF, 0xFE]) {
        if rest.len() % 2 != 0 {
            return Err("invalid UTF-16LE subtitle payload".to_string());
        }
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16(&units).map_err(|_| "invalid UTF-16LE subtitle payload".to_string())?
    } else if let Some(rest) = raw.strip_prefix(&[0xFE, 0xFF]) {
        if rest.len() % 2 != 0 {
            return Err("invalid UTF-16BE subtitle payload".to_string());
        }
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16(&units).map_err(|_| "invalid UTF-16BE subtitle payload".to_string())?
    } else if let Ok(text) = std::str::from_utf8(raw) {
        text.to_string()
    } else {
        // Fallback: decode as Windows-1252 (superset of ISO-8859-1 / Latin-1) so Spanish
        // subtitles with accents, ñ, ¿, ¡, and typographic quotes normalize cleanly to UTF-8.
        let mut out = String::with_capacity(raw.len() + raw.len() / 8);
        for &b in raw {
            let ch = match b {
                0x80..=0x9F => WIN1252_80_9F[(b - 0x80) as usize],
                _ => b as char,
            };
            out.push(ch);
        }
        out
    };

    let cleaned = decoded.replace('\0', "");
    if cleaned.trim().is_empty() {
        return Err("subtitle payload cannot be empty".to_string());
    }
    if has_binary_control_chars(&cleaned) {
        return Err("subtitle payload contains binary control bytes".to_string());
    }
    Ok(cleaned)
}

pub fn detect_format(hint: Option<&str>, content: &str) -> Result<SubtitleFormat, String> {
    let trimmed = content.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Err("subtitle payload cannot be empty".to_string());
    }

    if let Some(raw_hint) = hint.map(str::trim).filter(|h| !h.is_empty()) {
        return match raw_hint.to_ascii_lowercase().as_str() {
            "srt" | "subrip" => Ok(SubtitleFormat::Srt),
            "ass" | "ssa" => Ok(SubtitleFormat::Ass),
            _ => Err(format!(
                "unsupported subtitle format '{raw_hint}' (expected srt or ass)"
            )),
        };
    }

    let has_ass_marker = trimmed.lines().any(|line| {
        let l = line.trim();
        l.eq_ignore_ascii_case("[Script Info]")
            || l.starts_with("Dialogue:")
            || l.starts_with("Format:")
    });
    if has_ass_marker {
        return Ok(SubtitleFormat::Ass);
    }

    if trimmed.contains("-->") {
        return Ok(SubtitleFormat::Srt);
    }

    Err("unrecognized subtitle format (expected .srt or .ass)".to_string())
}

/// Opaque colour that stays legible on the caption background both players draw by default.
fn is_readable_colour(value: &str) -> bool {
    let parsed = match value.strip_prefix("&H") {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => value.parse().ok(),
    };
    parsed.is_some_and(|abgr| {
        let [a, b, g, r] = abgr.to_be_bytes().map(u32::from);
        a == 0 && r * 299 + g * 587 + b * 114 >= 64_000
    })
}

/// Numpad alignment of a style that Media3 and the web player can draw without libass.
/// Media3 ignores `[V4 Styles]`, so those only qualify when they match the defaults.
fn sidecar_style_alignment(fields: &[&str], values: &[&str], v4_plus: bool) -> Option<u8> {
    if fields.len() != values.len() {
        return None;
    }
    let mut alignment = 2;
    for (key, &value) in fields.iter().zip(values) {
        let number = value.parse::<f32>().ok();
        let supported = match key.to_ascii_lowercase().as_str() {
            "alignment" => {
                alignment = value.parse().ok()?;
                alignment == 2 || (v4_plus && (1..=9).contains(&alignment))
            }
            "primarycolour" => {
                matches!(
                    value.to_ascii_uppercase().trim_end_matches('&'),
                    "&H00FFFFFF" | "&HFFFFFF" | "16777215" | "-1"
                ) || (v4_plus && is_readable_colour(value))
            }
            "bold" | "italic" | "underline" => {
                number == Some(0.0) || (v4_plus && matches!(value, "1" | "-1"))
            }
            "strikeout" | "angle" | "spacing" => number == Some(0.0),
            "scalex" | "scaley" => number == Some(100.0),
            "borderstyle" => value == "1",
            _ => true,
        };
        if !supported {
            return None;
        }
    }
    Some(alignment)
}

/// Returns true when an ASS script needs libass: embedded fonts, effects, overrides or used
/// styles that Media3 and the web player drop, or simultaneous lines they would draw on top
/// of each other.
pub fn is_complex_ass(content: &str) -> bool {
    let mut section = "";
    let mut fields: Vec<&str> = Vec::new();
    let mut styles: HashMap<&str, Option<u8>> = HashMap::new();
    let mut rows: [Vec<(i64, i64)>; 3] = Default::default();

    for line in content.lines().map(str::trim) {
        if line.starts_with('[') {
            if line.eq_ignore_ascii_case("[Fonts]") {
                return true;
            }
            section = line;
            fields.clear();
        } else if let Some(format) = line.strip_prefix("Format:") {
            fields = format.split(',').map(str::trim).collect();
        } else if let Some(style) = line.strip_prefix("Style:") {
            let values: Vec<_> = style.split(',').map(str::trim).collect();
            let name = fields.iter().position(|f| f.eq_ignore_ascii_case("name"));
            let Some(name) = name.and_then(|i| values.get(i)) else {
                return true;
            };
            let v4_plus = section.eq_ignore_ascii_case("[V4+ Styles]");
            styles.insert(name, sidecar_style_alignment(&fields, &values, v4_plus));
        }
    }

    for line in content
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("Dialogue:"))
    {
        let columns: Vec<_> = line.splitn(10, ',').collect();
        let [_, start, end, style, _, _, _, _, effect, text] = columns[..] else {
            continue;
        };
        if !effect.trim().is_empty() {
            return true;
        }
        let style_alignment = match styles.get(style.trim()) {
            Some(Some(alignment)) => *alignment,
            None if styles.is_empty() => 2,
            _ => return true,
        };

        let mut override_alignment = None;
        let mut visible = false;
        let mut rest = text;
        while let Some((before, after)) = rest.split_once('{') {
            let Some((block, tail)) = after.split_once('}') else {
                break;
            };
            visible |= !before.trim().is_empty();
            for tag in block.split('\\').skip(1).map(str::trim) {
                match tag.as_bytes() {
                    [b'i' | b'b' | b'u' | b's', b'0' | b'1'] => {}
                    // libass keeps the first \an of a line and Media3 the last one.
                    [b'a', b'n', n @ b'1'..=b'9']
                        if override_alignment.is_none_or(|a| a == n - b'0') =>
                    {
                        override_alignment = Some(n - b'0');
                    }
                    _ => return true,
                }
            }
            rest = tail;
        }
        visible |= !rest.trim().is_empty();
        if !visible {
            continue;
        }
        let (Some(start), Some(end)) = (ass_timestamp(start), ass_timestamp(end)) else {
            return true;
        };
        if start < end {
            let row = (override_alignment.unwrap_or(style_alignment) - 1) / 3;
            rows[usize::from(row)].push((start, end));
        }
    }

    rows.iter_mut().any(|row| {
        row.sort_unstable();
        row.windows(2).any(|pair| pair[1].0 < pair[0].1)
    })
}

/// Escapes a filesystem path (including Windows `\\?\` verbatim canonical paths) for use
/// in an FFmpeg libavfilter `subtitles=` / `ass=` option value.
pub fn escape_ffmpeg_filter_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!("//{unc}")
    } else if let Some(local) = raw.strip_prefix(r"\\?\") {
        local.to_string()
    } else {
        raw.into_owned()
    };

    let normalized = stripped.replace('\\', "/");
    let mut escaped = String::with_capacity(normalized.len() + 8);
    for ch in normalized.chars() {
        match ch {
            ':' | '\'' | '[' | ']' | ',' | ';' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            _ => escaped.push(ch),
        }
    }
    escaped
}

#[derive(Clone, Debug, Serialize)]
pub struct ExternalSubtitle {
    pub id: String,
    pub format: SubtitleFormat,
    pub label: String,
    pub language: Option<String>,
    pub media_id: Option<String>,
    pub complex_ass: bool,
    pub entries: usize,
    pub sparse: bool,
    pub offset_ms: i64,
    pub bytes: usize,
    #[serde(skip_serializing)]
    pub content: Arc<str>,
    #[serde(skip_serializing)]
    local: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SubtitleSource {
    Embedded {
        media_id: String,
        track_index: usize,
    },
    External {
        id: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleSelection {
    pub enabled: bool,
    #[serde(default)]
    pub source: Option<SubtitleSource>,
    #[serde(default)]
    pub burn_in: bool,
    #[serde(default, skip_deserializing)]
    pub ass: bool,
    #[serde(default, skip_serializing)]
    pub auto: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SubtitleEvent {
    SubtitleState { subtitle: SubtitleSelection },
}

#[derive(Clone, Debug, Default)]
pub struct UploadSubtitleQuery {
    pub format: Option<String>,
    pub label: Option<String>,
    pub language: Option<String>,
    pub media_id: Option<String>,
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push(((h << 4) | l) as u8);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_upload_query(query: Option<&str>) -> UploadSubtitleQuery {
    let mut parsed = UploadSubtitleQuery::default();
    let Some(raw) = query else {
        return parsed;
    };
    for pair in raw.split('&').filter(|s| !s.is_empty()) {
        let (key, val) = pair.split_once('=').unwrap_or((pair, ""));
        let decoded = percent_decode(val);
        if decoded.trim().is_empty() {
            continue;
        }
        match key {
            "format" => parsed.format = Some(decoded),
            "label" => parsed.label = Some(decoded),
            "lang" | "language" => parsed.language = Some(decoded),
            "media_id" => parsed.media_id = Some(decoded),
            _ => {}
        }
    }
    parsed
}

pub fn parse_media_id_query(query: Option<&str>) -> Option<String> {
    parse_upload_query(query).media_id
}

#[derive(Clone)]
pub struct SubtitleState {
    inner: Arc<SubtitleInner>,
}

struct SubtitleInner {
    data: RwLock<SubtitleData>,
    embedded_cache: RwLock<EmbeddedSubtitleCache>,
    in_flight: Mutex<HashMap<(String, usize), Arc<Notify>>>,
    extract_permits: Arc<Semaphore>,
    tx: broadcast::Sender<SubtitleSelection>,
}

struct InFlightGuard {
    inner: Arc<SubtitleInner>,
    key: (String, usize),
    notify: Arc<Notify>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut map = self
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.remove(&self.key);
        drop(map);
        self.notify.notify_waiters();
    }
}

#[derive(Default)]
struct EmbeddedSubtitleCache {
    entries: HashMap<(String, usize), (Bytes, &'static str)>,
    total_bytes: usize,
}

struct SubtitleData {
    external: Vec<ExternalSubtitle>,
    selection: SubtitleSelection,
}

impl SubtitleState {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            inner: Arc::new(SubtitleInner {
                data: RwLock::new(SubtitleData {
                    external: Vec::new(),
                    selection: SubtitleSelection::default(),
                }),
                embedded_cache: RwLock::new(EmbeddedSubtitleCache::default()),
                in_flight: Mutex::new(HashMap::new()),
                extract_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_SUB_EXTRACTIONS)),
                tx,
            }),
        }
    }

    pub async fn get_or_extract_embedded(
        &self,
        media_id: &str,
        path: &Path,
        track: &SubtitleTrack,
        is_still_queued: impl Fn() -> bool,
    ) -> Result<(Bytes, &'static str), (StatusCode, String)> {
        let key = (media_id.to_owned(), track.index);
        loop {
            if let Some(hit) = self.get_cached_embedded(media_id, track.index) {
                return Ok(hit);
            }
            let owner_notify = {
                let mut map = self
                    .inner
                    .in_flight
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(existing) = map.get(&key) {
                    Err(existing.clone().notified_owned())
                } else {
                    let notify = Arc::new(Notify::new());
                    map.insert(key.clone(), notify.clone());
                    Ok(notify)
                }
            };
            let notify = match owner_notify {
                Err(waiter) => {
                    waiter.await;
                    continue;
                }
                Ok(notify) => notify,
            };
            let _guard = InFlightGuard {
                inner: self.inner.clone(),
                key: key.clone(),
                notify,
            };
            if let Some(hit) = self.get_cached_embedded(media_id, track.index) {
                return Ok(hit);
            }
            let _permit = self
                .inner
                .extract_permits
                .acquire()
                .await
                .map_err(|_| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "subtitle extraction semaphore closed".to_owned(),
                    )
                })?;
            let (data, mime) = extract_embedded_subtitle(path, track).await?;
            let shared = Bytes::from(data);
            if is_still_queued() {
                self.cache_embedded(media_id.to_owned(), track.index, shared.clone(), mime);
            }
            return Ok((shared, mime));
        }
    }

    pub fn get_cached_embedded(
        &self,
        media_id: &str,
        track_index: usize,
    ) -> Option<(Bytes, &'static str)> {
        let cache = self
            .inner
            .embedded_cache
            .read()
            .unwrap_or_else(|e| e.into_inner());
        cache
            .entries
            .get(&(media_id.to_string(), track_index))
            .cloned()
    }

    pub fn cache_embedded(
        &self,
        media_id: String,
        track_index: usize,
        bytes: Bytes,
        content_type: &'static str,
    ) {
        if bytes.len() > MAX_EMBEDDED_CACHE_BYTES {
            return;
        }
        let mut cache = self
            .inner
            .embedded_cache
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let key = (media_id, track_index);
        if let Some((prev, _)) = cache.entries.remove(&key) {
            cache.total_bytes = cache.total_bytes.saturating_sub(prev.len());
        }
        if cache.entries.len() >= MAX_EMBEDDED_CACHE_ENTRIES
            || cache.total_bytes + bytes.len() > MAX_EMBEDDED_CACHE_BYTES
        {
            cache.entries.clear();
            cache.total_bytes = 0;
        }
        cache.total_bytes += bytes.len();
        cache.entries.insert(key, (bytes, content_type));
    }

    pub fn evict_media_cache(&self, media_id: &str) {
        let mut cache = self
            .inner
            .embedded_cache
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let mut removed = 0usize;
        cache.entries.retain(|(mid, _), (bytes, _)| {
            if mid == media_id {
                removed = removed.saturating_add(bytes.len());
                false
            } else {
                true
            }
        });
        cache.total_bytes = cache.total_bytes.saturating_sub(removed);
    }

    pub fn selection(&self) -> SubtitleSelection {
        self.inner
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .selection
            .clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SubtitleSelection> {
        self.inner.tx.subscribe()
    }

    pub fn add_external(
        &self,
        query: UploadSubtitleQuery,
        raw_bytes: &[u8],
    ) -> Result<ExternalSubtitle, String> {
        self.register(query, raw_bytes, false)
    }

    fn register(
        &self,
        query: UploadSubtitleQuery,
        raw_bytes: &[u8],
        local: bool,
    ) -> Result<ExternalSubtitle, String> {
        let content = normalize_subtitle_to_utf8(raw_bytes)?;
        let format = detect_format(query.format.as_deref(), &content)?;
        let complex_ass = format == SubtitleFormat::Ass && is_complex_ass(&content);

        if let Some(ref mid) = query.media_id {
            if !is_valid_uuid(mid) {
                return Err("media_id must be a valid UUID".to_string());
            }
        }

        let id =
            generate_uuid_v4().map_err(|err| format!("failed to generate subtitle UUID: {err}"))?;
        let label = query
            .label
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("External {}", format.extension().to_ascii_uppercase()));

        let entries = content
            .lines()
            .filter(|line| match format {
                SubtitleFormat::Srt => timing(line).is_some(),
                SubtitleFormat::Ass => line.trim_start().starts_with("Dialogue:"),
            })
            .count();
        let lower = label.to_lowercase();
        let sparse = lower.contains("forced")
            || lower.contains("forzado")
            || (format == SubtitleFormat::Srt
                && entries < 100
                && content
                    .lines()
                    .filter_map(timing)
                    .map(|(_, b)| b)
                    .max()
                    .unwrap_or(0)
                    > 1_800_000);
        let language = query.language.or_else(|| language_hint(&label, &content));
        let item = ExternalSubtitle {
            entries,
            sparse,
            offset_ms: 0,
            id,
            format,
            label,
            language,
            media_id: query.media_id,
            complex_ass,
            bytes: content.len(),
            content: content.into(),
            local,
        };

        let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
        if data.external.len() >= MAX_EXTERNAL_SUBTITLES {
            let active_ext_id = match &data.selection.source {
                Some(SubtitleSource::External { id }) => Some(id.as_str()),
                _ => None,
            };
            let evict_idx = data
                .external
                .iter()
                .position(|sub| Some(sub.id.as_str()) != active_ext_id)
                .unwrap_or(0);
            data.external.remove(evict_idx);
        }
        data.external.push(item.clone());
        Ok(item)
    }

    pub fn list_external(&self, media_id: Option<&str>) -> Vec<ExternalSubtitle> {
        let data = self.inner.data.read().unwrap_or_else(|e| e.into_inner());
        data.external
            .iter()
            .filter(|sub| match media_id {
                Some(mid) => sub.media_id.as_deref() == Some(mid),
                None => true,
            })
            .cloned()
            .collect()
    }

    pub fn get_external(&self, id: &str) -> Option<ExternalSubtitle> {
        if !is_valid_uuid(id) {
            return None;
        }
        let data = self.inner.data.read().unwrap_or_else(|e| e.into_inner());
        data.external.iter().find(|sub| sub.id == id).cloned()
    }

    /// Scans the video's parent directory for local `.srt`, `.ass`, or `.ssa` files
    /// and registers any not already loaded for `media_id`.
    pub fn adjust_srt(&self, id: &str, offset: i64) -> Result<ExternalSubtitle, String> {
        if !(-60000..=60000).contains(&offset) {
            return Err("Máximo ±60 segundos".into());
        }
        let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
        let sub = data
            .external
            .iter_mut()
            .find(|s| s.id == id && s.format == SubtitleFormat::Srt)
            .ok_or("Selecciona una pista SRT")?;
        if sub.offset_ms != offset {
            sub.id = generate_uuid_v4().map_err(|e| e.to_string())?;
            sub.offset_ms = offset;
        }
        let updated = sub.clone();
        if matches!(&data.selection.source,Some(SubtitleSource::External{id:active}) if active==id)
        {
            data.selection.source = Some(SubtitleSource::External {
                id: updated.id.clone(),
            });
            let _ = self.inner.tx.send(data.selection.clone());
        }
        Ok(updated)
    }

    fn sidecars_in(dir: &Path) -> (Vec<PathBuf>, bool) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return (Vec::new(), false);
        };
        let mut candidates = Vec::new();
        let mut videos = 0;
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir()
                && matches!(
                    entry.file_name().to_string_lossy().to_lowercase().as_str(),
                    "subs" | "subtitles" | "subtitulos" | "subtítulos"
                )
            {
                if let Ok(files) = std::fs::read_dir(path) {
                    candidates.extend(
                        files
                            .flatten()
                            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                            .map(|e| e.path()),
                    );
                }
            } else if kind.is_file() {
                let ext = path
                    .extension()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_ascii_lowercase();
                if matches!(ext.as_str(), "mp4" | "mkv" | "avi" | "mov" | "webm" | "m4v") {
                    videos += 1;
                }
                candidates.push(path);
            }
        }
        candidates.retain(|p| {
            let ext = p
                .extension()
                .unwrap_or_default()
                .to_string_lossy()
                .to_ascii_lowercase();
            matches!(ext.as_str(), "srt" | "ass" | "ssa")
        });
        (candidates, videos > 1)
    }

    pub fn scan_batch(&self, pairs: &[(String, PathBuf)]) {
        let mut directories = HashMap::new();
        for (id, path) in pairs {
            let Some(dir) = path.parent() else { continue };
            let listing = directories
                .entry(dir)
                .or_insert_with(|| Self::sidecars_in(dir));
            self.register_sidecars(id, path, listing);
        }
    }

    pub fn scan_local_subtitles_for_media(
        &self,
        media_id: &str,
        media_path: &Path,
    ) -> Vec<ExternalSubtitle> {
        let Some(dir) = media_path.parent() else {
            return Vec::new();
        };
        self.register_sidecars(media_id, media_path, &Self::sidecars_in(dir))
    }

    fn register_sidecars(
        &self,
        media_id: &str,
        media_path: &Path,
        (paths, multiple_videos): &(Vec<PathBuf>, bool),
    ) -> Vec<ExternalSubtitle> {
        let dir = media_path.parent();
        let video_stem = media_path
            .file_stem()
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let mut candidates: Vec<_> = paths
            .iter()
            .filter(|p| {
                !*multiple_videos
                    || p.file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .strip_prefix(&video_stem)
                        .is_some_and(|tail| {
                            tail.is_empty() || tail.starts_with(['.', ' ', '-', '_'])
                        })
            })
            .collect();
        candidates.sort_by(|a, b| {
            let a_stem = a
                .file_stem()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let b_stem = b
                .file_stem()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let a_match = !video_stem.is_empty() && a_stem.starts_with(&video_stem);
            let b_match = !video_stem.is_empty() && b_stem.starts_with(&video_stem);
            b_match
                .cmp(&a_match)
                .then_with(|| (b.parent() != dir).cmp(&(a.parent() != dir)))
                .then_with(|| a_stem.cmp(&b_stem))
        });

        let mut existing_labels: std::collections::HashSet<String> = self
            .list_external(Some(media_id))
            .into_iter()
            .map(|s| s.label.to_ascii_lowercase())
            .collect();

        let mut added = Vec::new();
        for path in candidates {
            if existing_labels.len() >= 16 {
                break;
            }
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if file_name.is_empty() || existing_labels.contains(&file_name.to_ascii_lowercase()) {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(path) else {
                continue;
            };
            if !meta.is_file() || meta.len() == 0 || meta.len() > 2 * 1024 * 1024 {
                continue;
            }
            let Ok(raw) = std::fs::read(path) else {
                continue;
            };
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase());
            let query = UploadSubtitleQuery {
                format: ext,
                label: Some(file_name.clone()),
                language: None,
                media_id: Some(media_id.to_string()),
            };
            if let Ok(sub) = self.register(query, &raw, true) {
                existing_labels.insert(file_name.to_ascii_lowercase());
                added.push(sub);
            }
        }
        let tracks = self.list_external(Some(media_id));
        // Exclude sparse sidecars only when a substantially fuller alternative exists.
        for short in tracks.iter().filter(|s| s.local && s.sparse) {
            if tracks.iter().any(|full| {
                !full.sparse
                    && full.entries >= 300
                    && full.entries > short.entries * 10
                    && (short.language.is_none() || short.language == full.language)
            }) {
                self.remove_external(&short.id);
                added.retain(|s| s.id != short.id);
            }
        }
        added
    }

    pub fn remove_external(&self, id: &str) -> Option<SubtitleSelection> {
        if !is_valid_uuid(id) {
            return None;
        }

        let (selection, cleared) = {
            let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
            let pos = data.external.iter().position(|sub| sub.id == id)?;
            data.external.remove(pos);

            let was_active = matches!(
                &data.selection.source,
                Some(SubtitleSource::External { id: active_id }) if active_id == id
            );
            if was_active {
                data.selection = SubtitleSelection::default();
            }
            (data.selection.clone(), was_active)
        };

        if cleared {
            let _ = self.inner.tx.send(selection.clone());
        }
        Some(selection)
    }

    pub fn validate_selection(
        &self,
        selection: &SubtitleSelection,
        queue: &QueueState,
    ) -> Result<(), (StatusCode, String)> {
        match &selection.source {
            None => Ok(()),
            Some(SubtitleSource::External { id }) => {
                if self.get_external(id).is_some() {
                    Ok(())
                } else {
                    Err((
                        StatusCode::NOT_FOUND,
                        "external subtitle not found".to_string(),
                    ))
                }
            }
            Some(SubtitleSource::Embedded {
                media_id,
                track_index,
            }) => {
                let Some((_, media_info)) = queue.resolve_item(media_id) else {
                    return Err((StatusCode::NOT_FOUND, "media not found".to_string()));
                };
                let has_track = media_info.as_ref().is_some_and(|info| {
                    info.subtitle_tracks
                        .iter()
                        .any(|track| track.index == *track_index)
                });
                if has_track {
                    Ok(())
                } else {
                    Err((
                        StatusCode::NOT_FOUND,
                        "subtitle track not found".to_string(),
                    ))
                }
            }
        }
    }

    pub fn set_selection(&self, selection: SubtitleSelection) -> SubtitleSelection {
        let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
        data.selection = selection.clone();
        let _ = self.inner.tx.send(selection.clone());
        selection
    }

    pub fn apply_preference(&self, expected: &SubtitleSelection, next: SubtitleSelection) {
        let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
        if data.selection == *expected && next != *expected {
            data.selection = next.clone();
            let _ = self.inner.tx.send(next);
        }
    }
}

/// Extracts an embedded subtitle track from a container (e.g. MKV) directly in RAM via ffmpeg pipe.
pub async fn extract_embedded_subtitle(
    path: &Path,
    track: &SubtitleTrack,
) -> Result<(Vec<u8>, &'static str), (StatusCode, String)> {
    let Some(format) = SubtitleFormat::from_codec_name(&track.codec) else {
        return Err((
            StatusCode::BAD_REQUEST,
            format!(
                "subtitle codec '{}' is not a text format and cannot be extracted",
                track.codec
            ),
        ));
    };

    let mut command = Command::new("ffmpeg");
    command.kill_on_drop(true)
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(path)
        .args([
            "-map",
            &format!("0:{}", track.index),
            "-f",
            format.ffmpeg_format(),
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let output = tokio::time::timeout(std::time::Duration::from_secs(90), command.output())
        .await
        .map_err(|_| (StatusCode::GATEWAY_TIMEOUT, "subtitle extraction timed out".to_string()))?
        .map_err(|err| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to invoke ffmpeg: {err}"),
            )
        })?;

    if !output.status.success() {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to extract embedded subtitle track".to_string(),
        ));
    }

    let normalized = normalize_subtitle_to_utf8(&output.stdout).map_err(|err| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to normalize extracted subtitle to UTF-8: {err}"),
        )
    })?;

    Ok((normalized.into_bytes(), format.content_type()))
}

/// RAII guard for a temporary external subtitle file needed by FFmpeg's libass filter.
/// Automatically deletes the file when dropped (stream end or client disconnect).
pub struct TempSubtitleGuard {
    path: PathBuf,
}

impl TempSubtitleGuard {
    pub fn create(id: &str, format: SubtitleFormat, content: &str) -> Result<Self, std::io::Error> {
        let nonce = generate_uuid_v4().unwrap_or_else(|_| format!("{}", std::process::id()));
        let filename = format!("waboocast-sub-{id}-{nonce}.{}", format.extension());
        let path = std::env::temp_dir().join(filename);
        std::fs::write(&path, content.as_bytes())?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempSubtitleGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_scan_keeps_each_episodes_sidecars_separate() {
        let dir = PathBuf::from(generate_uuid_v4().unwrap());
        std::fs::create_dir_all(dir.join("Subs")).unwrap();
        let pairs = ["ep1", "ep10"].map(|stem| {
            let video = dir.join(format!("{stem}.mp4"));
            std::fs::write(&video, b"video").unwrap();
            std::fs::write(
                dir.join("Subs").join(format!("{stem}.es.srt")),
                "1\n00:00:01,000 --> 00:00:02,000\nHola\n",
            )
            .unwrap();
            (generate_uuid_v4().unwrap(), video)
        });
        let store = SubtitleState::new();
        store.scan_batch(&pairs);
        std::fs::remove_dir_all(dir).unwrap();
        for (id, video) in pairs {
            let tracks = store.list_external(Some(&id));
            assert_eq!(tracks.len(), 1);
            assert_eq!(tracks[0].label, video.with_extension("es.srt").file_name().unwrap().to_string_lossy());
        }
    }

    #[test]
    fn smart_scan_and_offset() {
        let id = generate_uuid_v4().unwrap();
        let dir = std::env::temp_dir().join(&id);
        std::fs::create_dir_all(dir.join("Subs")).unwrap();
        let video = dir.join("movie.mp4");
        std::fs::write(
            dir.join("movie.srt"),
            "1\n00:34:14,929 --> 00:34:15,764\nHello\n",
        )
        .unwrap();
        let store = SubtitleState::new();
        assert!(store.scan_local_subtitles_for_media(&id, &video)[0].sparse);
        let full = "1\n00:00:50,342 --> 00:00:53,720\nHello\n\n".repeat(301);
        std::fs::write(dir.join("Subs/English.srt"), &full).unwrap();
        store.scan_local_subtitles_for_media(&id, &video);
        store.scan_local_subtitles_for_media(&id, &video);
        let tracks = store.list_external(Some(&id));
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].entries, 301);
        assert_eq!(tracks[0].language.as_deref(), Some("en"));
        let shifted = store.adjust_srt(&tracks[0].id, -500).unwrap();
        assert!(shifted
            .timed_content()
            .contains("00:00:49,842 --> 00:00:53,220"));
        assert_eq!(
            store.adjust_srt(&shifted.id, 0).unwrap().timed_content(),
            full
        );
        assert_eq!(language_hint("movie.es.srt", "").as_deref(), Some("es"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn detect_format_handles_srt_ass_hints_and_rejects_invalid() {
        let srt = "1\n00:00:00,500 --> 00:00:02,000\nHola mundo\n";
        assert_eq!(detect_format(None, srt), Ok(SubtitleFormat::Srt));
        assert_eq!(detect_format(Some("subrip"), srt), Ok(SubtitleFormat::Srt));

        let ass = "\u{feff}[Script Info]\nScriptType: v4.00+\n[Events]\nDialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,Hola\n";
        assert_eq!(detect_format(None, ass), Ok(SubtitleFormat::Ass));
        assert_eq!(detect_format(Some("SSA"), ass), Ok(SubtitleFormat::Ass));

        assert!(detect_format(None, "").is_err());
        assert!(detect_format(None, "   \n\t ").is_err());
        assert!(detect_format(None, "plain text without timestamps").is_err());
        assert!(detect_format(Some("pgs"), srt).is_err());
    }

    #[test]
    fn is_complex_ass_distinguishes_plain_and_styled_scripts() {
        let plain = "[Script Info]\nScriptType: v4.00+\n[Events]\nDialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,Simple line {\\i1}italic{\\i0}\n";
        assert!(!is_complex_ass(plain));
        assert!(is_complex_ass(
            &plain.replace("0,,Simple", "0,Banner,Simple")
        ));
        assert!(is_complex_ass(&plain.replace("i1", "frz90")));

        for tag in [
            "{\\pos(100,200)}Title",
            "{\\move(0,0,100,100)}Slide",
            "{\\t(0,500,\\fscx120)}Grow",
            "{\\fad(200,200)}Fade",
            "{\\fade(0,255,0,0,200,800,1000)}Fade2",
            "{\\clip(0,0,100,100)}Clip",
            "{\\iclip(0,0,50,50)}IClip",
            "{\\p1}m 0 0 l 100 0 100 100{\\p0}",
            "{\\fnComic Sans MS}CustomFont",
            "{\\k40}Ka{\\kf30}ra{\\ko20}oke",
            "{\\org(320,240)\\frz45}Rotated",
        ] {
            let script = format!("[Script Info]\n[Events]\nDialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,{tag}\n");
            assert!(is_complex_ass(&script), "expected complex for {tag}");
        }

        let with_fonts = "[Script Info]\n[Fonts]\nfontname: custom.ttf\n";
        assert!(is_complex_ass(with_fonts));
    }

    #[test]
    fn ass_styles_drawn_by_both_clients_skip_burn_in() {
        let script = |section: &str, style: &str, events: &str| {
            format!(
                "[{section}]\n\
                 Format: Name, PrimaryColour, Bold, Italic, Underline, StrikeOut, ScaleX, BorderStyle, Alignment\n\
                 Style: Main,{style}\n\
                 Style: Unused,&H00FFFFFF,0,0,0,0,150,3,5\n\
                 [Events]\n\
                 Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
                 Comment: 0,0:00:00.00,0:00:09.00,Main,,0,0,0,,{{\\k20}}template\n\
                 {events}"
            )
        };
        let line = |start: u8, end: u8, style: &str, text: &str| {
            format!("Dialogue: 0,0:00:0{start}.00,0:00:0{end}.00,{style},,0,0,0,,{text}\n")
        };
        let hello = line(1, 3, "Main", "Hola");
        let v4_plus = |style: &str| is_complex_ass(&script("V4+ Styles", style, &hello));

        for style in [
            "&H00FFFFFF,0,0,0,0,100,1,2",
            "&H0000FFFF,-1,1,-1,0,100,1,8",
            "65535,0,0,0,0,100,1,5",
        ] {
            assert!(!v4_plus(style), "expected sidecar for {style}");
        }
        for style in [
            "&H8000FFFF,0,0,0,0,100,1,2",
            "&H00000000,0,0,0,0,100,1,2",
            "&H00FFFFFF,0,0,0,-1,100,1,2",
            "&H00FFFFFF,0,0,0,0,120,1,2",
            "&H00FFFFFF,0,0,0,0,100,3,2",
            "&H00FFFFFF,0,0,0,0,100,1,10",
            "&H00FFFFFF,0,0,0,0,100,1",
        ] {
            assert!(v4_plus(style), "expected libass for {style}");
        }
        assert!(is_complex_ass(&script(
            "V4 Styles",
            "&H0000FFFF,0,0,0,0,100,1,2",
            &hello
        )));

        let events = |events: String| {
            is_complex_ass(&script("V4+ Styles", "&H00FFFFFF,0,0,0,0,100,1,2", &events))
        };
        assert!(!events(line(1, 3, "Main", r"{\an8}Arriba") + &line(2, 4, "Main", "Abajo")));
        assert!(!events(line(3, 5, "Main", "Segunda") + &line(1, 3, "Main", "Primera")));
        assert!(events(line(1, 3, "Main", "Una") + &line(2, 4, "Main", "Otra")));
        assert!(events(line(1, 3, "Main", r"{\an8}Una{\an2} dos")));
        assert!(events(line(1, 3, "Unused", "Estilo complejo usado")));
        assert!(events(line(1, 3, "Missing", "Hola")));
    }

    #[test]
    fn segment_content_rebases_sidecars_and_drops_past_cues() {
        let ass = "[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Main,,0,0,0,,Pasada\nDialogue: 0,0:59:59.50,1:00:01.25,Main,,0,0,0,,Hola, tío\n";
        assert_eq!(segment_content(SubtitleFormat::Ass, ass, 0), ass);
        assert_eq!(
            segment_content(SubtitleFormat::Ass, ass, 3_600_000),
            "[Events]\nDialogue: 0,0:00:00.00,0:00:01.25,Main,,0,0,0,,Hola, tío\n"
        );
        let srt = "1\n00:00:05,000 --> 00:00:07,000\nHola\n";
        assert!(segment_content(SubtitleFormat::Srt, srt, 4_000)
            .contains("00:00:01,000 --> 00:00:03,000"));
    }

    #[test]
    fn escape_ffmpeg_filter_path_handles_windows_verbatim_and_special_chars() {
        let p = Path::new(r"\\?\D:\Movies\Test [1]\movie.mkv");
        assert_eq!(
            escape_ffmpeg_filter_path(p),
            r"D\:/Movies/Test \[1\]/movie.mkv"
        );

        let special = Path::new(r"C:\Sub's\a,b;c.ass");
        assert_eq!(
            escape_ffmpeg_filter_path(special),
            r"C\:/Sub\'s/a\,b\;c.ass"
        );

        let unc = Path::new(r"\\?\UNC\nas\media\ep [01].mkv");
        assert_eq!(escape_ffmpeg_filter_path(unc), r"//nas/media/ep \[01\].mkv");
    }

    #[test]
    fn normalize_subtitle_to_utf8_handles_bom_utf16_and_win1252_spanish() {
        // UTF-8 with BOM
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice("Perdón, tío — ¿Qué engaño? ¡Niño!".as_bytes());
        assert_eq!(
            normalize_subtitle_to_utf8(&utf8_bom).unwrap(),
            "Perdón, tío — ¿Qué engaño? ¡Niño!"
        );

        // Windows-1252 / ISO-8859-1 Spanish text: "Perdón, tío — ¿Qué engaño? ¡Niño! 10€"
        let win1252: Vec<u8> = vec![
            b'P', b'e', b'r', b'd', 0xF3, b'n', b',', b' ', b't', 0xED, b'o', b' ', 0x97, b' ',
            0xBF, b'Q', b'u', 0xE9, b' ', b'e', b'n', b'g', b'a', 0xF1, b'o', b'?', b' ', 0xA1,
            b'N', b'i', 0xF1, b'o', b'!', b' ', b'1', b'0', 0x80,
        ];
        assert_eq!(
            normalize_subtitle_to_utf8(&win1252).unwrap(),
            "Perdón, tío — ¿Qué engaño? ¡Niño! 10€"
        );

        // UTF-16LE with BOM
        let text = "1\n00:00:00,000 --> 00:00:01,000\n¿Cómo estás, niño?\n";
        let mut utf16le = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            utf16le.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(normalize_subtitle_to_utf8(&utf16le).unwrap(), text);

        // Matroska CodecPrivate ASS trailing NUL padding is stripped cleanly
        let nul_padded = b"[Script Info]\n\0Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,\xC2\xBFQu\xC3\xA9?\n\0";
        assert_eq!(
            normalize_subtitle_to_utf8(nul_padded).unwrap(),
            "[Script Info]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,¿Qué?\n"
        );

        // Rejects binary control bytes
        assert!(normalize_subtitle_to_utf8(&[0x00, 0x01, 0x02]).is_err());
        assert!(normalize_subtitle_to_utf8(&[0x00, 0x00]).is_err());
    }
}
