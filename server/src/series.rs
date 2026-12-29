use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

use crate::media::{AudioTrack, SubtitleTrack};
use crate::subtitles::{ExternalSubtitle, SubtitleFormat, SubtitleSource};

const MAX_SERIES_PREFS: usize = 200;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesPreference {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_track_order: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_burn_in: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct SubtitlePrefUpdate {
    pub enabled: bool,
    pub kind: Option<String>,
    pub lang: Option<String>,
    pub title: Option<String>,
    pub format: Option<String>,
    pub track_order: Option<usize>,
    /// None when the server chose, so each episode is inspected again.
    pub burn_in: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchedSubtitle {
    pub source: SubtitleSource,
    pub burn_in: bool,
    pub ass: bool,
    pub auto_ass: bool,
}

#[derive(Clone)]
pub struct SeriesPrefsStore {
    inner: Arc<SeriesPrefsInner>,
}

struct SeriesPrefsInner {
    prefs: RwLock<HashMap<String, SeriesPreference>>,
    persist_path: Option<PathBuf>,
}

impl SeriesPrefsStore {
    pub fn load_default() -> Self {
        let persist_path = default_prefs_path();
        let initial = persist_path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|raw| serde_json::from_str::<HashMap<String, SeriesPreference>>(&raw).ok())
            .unwrap_or_default();
        Self {
            inner: Arc::new(SeriesPrefsInner {
                prefs: RwLock::new(initial),
                persist_path,
            }),
        }
    }

    #[cfg(test)]
    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(SeriesPrefsInner {
                prefs: RwLock::new(HashMap::new()),
                persist_path: None,
            }),
        }
    }

    pub fn get(&self, series_key: &str) -> Option<SeriesPreference> {
        if series_key.is_empty() {
            return None;
        }
        self.inner
            .prefs
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(series_key)
            .cloned()
    }

    pub fn record_audio(&self, series_key: &str, track_index: usize, track: Option<&AudioTrack>) {
        if series_key.is_empty() {
            return;
        }
        let snapshot = {
            let mut map = self.inner.prefs.write().unwrap_or_else(|e| e.into_inner());
            if map.len() >= MAX_SERIES_PREFS && !map.contains_key(series_key) {
                map.clear();
            }
            let entry = map.entry(series_key.to_owned()).or_default();
            entry.audio_index = Some(track_index);
            entry.audio_lang = track
                .and_then(|t| t.language.as_deref())
                .and_then(normalize_tag);
            entry.audio_title = track
                .and_then(|t| t.title.as_deref())
                .and_then(normalize_title);
            self.inner.persist_path.as_ref().map(|_| map.clone())
        };
        if let Some(data) = snapshot {
            self.persist_best_effort(&data);
        }
    }

    pub fn record_subtitle(&self, series_key: &str, update: SubtitlePrefUpdate) {
        if series_key.is_empty() {
            return;
        }
        let snapshot = {
            let mut map = self.inner.prefs.write().unwrap_or_else(|e| e.into_inner());
            if map.len() >= MAX_SERIES_PREFS && !map.contains_key(series_key) {
                map.clear();
            }
            let entry = map.entry(series_key.to_owned()).or_default();
            entry.sub_enabled = Some(update.enabled);
            if update.enabled {
                entry.sub_kind = update.kind;
                entry.sub_lang = update.lang.as_deref().and_then(normalize_tag);
                entry.sub_title = update.title.as_deref().and_then(normalize_title);
                entry.sub_format = update.format;
                entry.sub_track_order = update.track_order;
                entry.sub_burn_in = update.burn_in;
            }
            self.inner.persist_path.as_ref().map(|_| map.clone())
        };
        if let Some(data) = snapshot {
            self.persist_best_effort(&data);
        }
    }

    fn persist_best_effort(&self, data: &HashMap<String, SeriesPreference>) {
        let Some(path) = self.inner.persist_path.clone() else {
            return;
        };
        let Ok(json) = serde_json::to_string_pretty(data) else {
            return;
        };
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&path, json);
        });
    }
}

fn default_prefs_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|dir| dir.join("WabooCast").join("series_prefs.json"))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|dir| dir.join(".config").join("waboocast").join("series_prefs.json"))
    }
}

fn normalize_tag(raw: &str) -> Option<String> {
    let clean = raw.trim().to_ascii_lowercase();
    if clean.is_empty() || clean == "und" {
        None
    } else {
        Some(clean)
    }
}

fn normalize_title(raw: &str) -> Option<String> {
    let clean: String = raw
        .trim()
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if clean.is_empty() {
        None
    } else {
        Some(clean)
    }
}

fn lang_matches(a: Option<&str>, b: Option<&str>) -> bool {
    let (Some(a), Some(b)) = (a.and_then(normalize_tag), b.and_then(normalize_tag)) else {
        return false;
    };
    if a == b {
        return true;
    }
    canonical_lang(&a) == canonical_lang(&b)
}

fn canonical_lang(code: &str) -> &str {
    match code {
        "es" | "spa" | "esp" | "es-es" | "es-la" | "es-419" => "es",
        "en" | "eng" | "en-us" | "en-gb" => "en",
        "ja" | "jpn" | "jap" => "ja",
        "fr" | "fra" | "fre" => "fr",
        "de" | "deu" | "ger" => "de",
        "it" | "ita" => "it",
        "pt" | "por" | "pt-br" => "pt",
        "ko" | "kor" => "ko",
        "zh" | "zho" | "chi" => "zh",
        other => other,
    }
}

/// Identifies a series key from a media file path.
/// Uses a normalized series title from the filename when an episode marker is present,
/// falling back to the normalized parent directory (e.g., `D:\Season 2`).
pub fn series_key_for_path(path: &Path) -> String {
    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
        if let Some(title) = extract_series_title_from_stem(stem) {
            return format!("series:{title}");
        }
    }
    let parent = path
        .parent()
        .map(|p| {
            let s = p.to_string_lossy();
            let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
            stripped.trim_end_matches(['\\', '/']).to_ascii_lowercase()
        })
        .unwrap_or_default();
    if parent.is_empty() {
        String::new()
    } else {
        format!("dir:{parent}")
    }
}

fn extract_series_title_from_stem(stem: &str) -> Option<String> {
    // Strip leading release-group tags like "[SubsPlease] " or "(Group) ".
    let mut s = stem.trim();
    loop {
        if s.starts_with('[') {
            if let Some(end) = s.find(']') {
                s = s[end + 1..].trim_start();
                continue;
            }
        }
        if s.starts_with('(') {
            if let Some(end) = s.find(')') {
                s = s[end + 1..].trim_start();
                continue;
            }
        }
        break;
    }

    // Tokenize on spaces, dots, and underscores while preserving '-' separators.
    let tokens: Vec<&str> = s
        .split(|c: char| c.is_whitespace() || c == '.' || c == '_')
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.len() < 2 {
        return None;
    }

    let mut cut_idx: Option<usize> = None;
    for (i, tok) in tokens.iter().enumerate() {
        let low = tok.to_ascii_lowercase();
        let clean = low.trim_matches(|c: char| matches!(c, '[' | ']' | '(' | ')' | ','));

        if is_season_episode_token(clean) {
            cut_idx = Some(i);
            break;
        }
        if i > 0 && matches!(clean, "ep" | "episode" | "cap" | "capitulo" | "capítulo" | "e") {
            if tokens
                .get(i + 1)
                .is_some_and(|next| next.chars().any(|c| c.is_ascii_digit()))
            {
                cut_idx = Some(i);
                break;
            }
        }
        if i > 0 && *tok == "-" {
            if let Some(next) = tokens.get(i + 1) {
                let next_clean =
                    next.trim_matches(|c: char| matches!(c, '[' | ']' | '(' | ')' | 'v' | 'V'));
                if is_episode_number_token(next_clean) {
                    cut_idx = Some(i);
                    break;
                }
            }
        }
        if i > 0 && (tok.starts_with('[') || tok.starts_with('(')) && is_episode_number_token(clean)
        {
            cut_idx = Some(i);
            break;
        }
    }

    let idx = cut_idx?;
    let title = tokens[..idx]
        .iter()
        .copied()
        .filter(|t| *t != "-")
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let alpha_count = title.chars().filter(|c| c.is_alphanumeric()).count();
    if alpha_count >= 3 {
        Some(title)
    } else {
        None
    }
}

fn is_season_episode_token(tok: &str) -> bool {
    let bytes = tok.as_bytes();
    // Matches S01E02, S1E2, S01E02v2
    if bytes.first() == Some(&b's') {
        if let Some(e_pos) = tok[1..].find('e') {
            let s_part = &tok[1..1 + e_pos];
            let e_part = &tok[2 + e_pos..];
            let e_digits = e_part.split('v').next().unwrap_or(e_part);
            if !s_part.is_empty()
                && s_part.len() <= 3
                && s_part.bytes().all(|b| b.is_ascii_digit())
                && !e_digits.is_empty()
                && e_digits.len() <= 4
                && e_digits.bytes().all(|b| b.is_ascii_digit())
            {
                return true;
            }
        }
    }
    // Matches 1x02, 02x14
    if let Some(x_pos) = tok.find('x') {
        let left = &tok[..x_pos];
        let right = &tok[x_pos + 1..];
        if !left.is_empty()
            && left.len() <= 2
            && left.bytes().all(|b| b.is_ascii_digit())
            && !right.is_empty()
            && right.len() <= 3
            && right.bytes().all(|b| b.is_ascii_digit())
        {
            return true;
        }
    }
    false
}

fn is_episode_number_token(tok: &str) -> bool {
    let digits = tok.split('v').next().unwrap_or(tok);
    !digits.is_empty()
        && digits.len() <= 4
        && digits.bytes().all(|b| b.is_ascii_digit())
        && !matches!(digits, "720" | "1080" | "2160")
}

pub fn match_audio_track(pref: &SeriesPreference, tracks: &[AudioTrack]) -> Option<usize> {
    if tracks.is_empty() {
        return None;
    }
    let want_lang = pref.audio_lang.as_deref();
    let want_title = pref.audio_title.as_deref();

    // Keep the exact choice when multiple tracks share the same metadata.
    if let Some(idx) = pref.audio_index {
        if let Some(track) = tracks.get(idx) {
            if want_lang.is_none_or(|lang| lang_matches(track.language.as_deref(), Some(lang)))
                && want_title.is_none_or(|title| {
                    track.title.as_deref().and_then(normalize_title).as_deref() == Some(title)
                })
            {
                return Some(idx);
            }
        }
    }

    if want_lang.is_some() && want_title.is_some() {
        if let Some(pos) = tracks.iter().position(|t| {
            lang_matches(t.language.as_deref(), want_lang)
                && t.title.as_deref().and_then(normalize_title).as_deref() == want_title
        }) {
            return Some(pos);
        }
    }
    if want_lang.is_some() {
        if let Some(pos) = tracks
            .iter()
            .position(|t| lang_matches(t.language.as_deref(), want_lang))
        {
            return Some(pos);
        }
    }
    if want_title.is_some() {
        if let Some(pos) = tracks
            .iter()
            .position(|t| t.title.as_deref().and_then(normalize_title).as_deref() == want_title)
        {
            return Some(pos);
        }
    }
    pref.audio_index.filter(|&idx| idx < tracks.len())
}

pub fn match_subtitle(
    pref: &SeriesPreference,
    media_id: &str,
    embedded: &[SubtitleTrack],
    external: &[ExternalSubtitle],
) -> Option<MatchedSubtitle> {
    if pref.sub_enabled != Some(true) {
        return None;
    }

    let want_kind = pref.sub_kind.as_deref();
    let want_lang = pref.sub_lang.as_deref();
    let want_title = pref.sub_title.as_deref();
    let want_fmt = pref.sub_format.as_deref();

    let match_embedded = || -> Option<MatchedSubtitle> {
        let fmt_of = |t: &SubtitleTrack| match SubtitleFormat::from_codec_name(&t.codec) {
            Some(SubtitleFormat::Ass) => Some("ass"),
            Some(SubtitleFormat::Srt) => Some("srt"),
            None => None,
        };
        let pick = embedded
            .iter()
            .find(|t| {
                want_lang.is_some()
                    && want_title.is_some()
                    && lang_matches(t.language.as_deref(), want_lang)
                    && t.title.as_deref().and_then(normalize_title).as_deref() == want_title
            })
            .or_else(|| {
                embedded.iter().find(|t| {
                    want_lang.is_some()
                        && want_fmt.is_some()
                        && lang_matches(t.language.as_deref(), want_lang)
                        && fmt_of(t) == want_fmt
                })
            })
            .or_else(|| {
                embedded
                    .iter()
                    .find(|t| want_lang.is_some() && lang_matches(t.language.as_deref(), want_lang))
            })
            .or_else(|| {
                embedded.iter().find(|t| {
                    want_title.is_some()
                        && t.title.as_deref().and_then(normalize_title).as_deref() == want_title
                })
            })
            .or_else(|| {
                pref.sub_track_order
                    .and_then(|ord| embedded.get(ord))
                    .filter(|t| want_fmt.is_none() || fmt_of(t) == want_fmt)
            })?;
        let is_ass = fmt_of(pick) == Some("ass");
        Some(MatchedSubtitle {
            source: SubtitleSource::Embedded {
                media_id: media_id.to_owned(),
                track_index: pick.index,
            },
            burn_in: pref.sub_burn_in.unwrap_or(is_ass),
            ass: is_ass,
            auto_ass: is_ass && pref.sub_burn_in.is_none(),
        })
    };

    let match_external = || -> Option<MatchedSubtitle> {
        let item_ext: Vec<&ExternalSubtitle> = external
            .iter()
            .filter(|s| s.media_id.as_deref() == Some(media_id) && !s.sparse)
            .collect();
        let fmt_of = |s: &ExternalSubtitle| match s.format {
            SubtitleFormat::Ass => "ass",
            SubtitleFormat::Srt => "srt",
        };
        let pick = item_ext
            .iter()
            .copied()
            .find(|s| {
                want_lang.is_some()
                    && want_fmt.is_some()
                    && lang_matches(s.language.as_deref(), want_lang)
                    && Some(fmt_of(s)) == want_fmt
            })
            .or_else(|| {
                item_ext
                    .iter()
                    .copied()
                    .find(|s| want_lang.is_some() && lang_matches(s.language.as_deref(), want_lang))
            })
            .or_else(|| {
                item_ext
                    .iter()
                    .copied()
                    .find(|s| want_fmt.is_some() && Some(fmt_of(s)) == want_fmt)
            })
            .or_else(|| item_ext.first().copied())?;
        let is_ass = pick.format == SubtitleFormat::Ass;
        Some(MatchedSubtitle {
            source: SubtitleSource::External {
                id: pick.id.clone(),
            },
            burn_in: if is_ass {
                pref.sub_burn_in.unwrap_or(pick.complex_ass)
            } else {
                false
            },
            ass: is_ass,
            auto_ass: false,
        })
    };

    match want_kind {
        Some("external") => match_external().or_else(match_embedded),
        Some("embedded") => match_embedded().or_else(match_external),
        _ => match_embedded().or_else(match_external),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn series_key_groups_episodes_by_title_or_parent_dir() {
        let ep1 = Path::new(r"D:\Season 2\[SubsPlease] Frieren - 01 (1080p).mkv");
        let ep2 = Path::new(r"D:\Season 2\[SubsPlease] Frieren - 02 (1080p).mkv");
        assert_eq!(series_key_for_path(ep1), "series:frieren");
        assert_eq!(series_key_for_path(ep1), series_key_for_path(ep2));

        let s2e1 = Path::new(r"D:\Shows\Dark.S02E01.1080p.mkv");
        let s2e2 = Path::new(r"D:\Shows\Dark.S02E02.1080p.mkv");
        assert_eq!(series_key_for_path(s2e1), "series:dark");
        assert_eq!(series_key_for_path(s2e1), series_key_for_path(s2e2));

        // Generic numbered files fall back to their parent directory.
        let num1 = Path::new(r"D:\Season 2\01.mkv");
        let num2 = Path::new(r"D:\Season 2\02.mkv");
        assert_eq!(series_key_for_path(num1), r"dir:d:\season 2");
        assert_eq!(series_key_for_path(num1), series_key_for_path(num2));
    }

    #[test]
    fn match_audio_prefers_language_and_falls_back_to_index() {
        let tracks = vec![
            AudioTrack {
                index: 1,
                codec: "aac".into(),
                language: Some("eng".into()),
                title: Some("English".into()),
                channels: Some(2),
            },
            AudioTrack {
                index: 2,
                codec: "aac".into(),
                language: Some("jpn".into()),
                title: Some("Japanese".into()),
                channels: Some(2),
            },
        ];
        let pref = SeriesPreference {
            audio_lang: Some("ja".into()),
            ..Default::default()
        };
        assert_eq!(match_audio_track(&pref, &tracks), Some(1));

        let idx_pref = SeriesPreference {
            audio_index: Some(1),
            ..Default::default()
        };
        assert_eq!(match_audio_track(&idx_pref, &tracks), Some(1));
        let manual = SeriesPreference { audio_index: Some(1), ..pref };
        let duplicate = [tracks[1].clone(), tracks[1].clone()];
        assert_eq!(match_audio_track(&manual, &duplicate), Some(1));
        let reordered = [tracks[1].clone(), tracks[0].clone()];
        assert_eq!(match_audio_track(&manual, &reordered), Some(0));
    }

    #[test]
    fn match_subtitle_finds_same_language_and_format_embedded_ass() {
        let embedded = vec![
            SubtitleTrack {
                index: 2,
                codec: "subrip".into(),
                language: Some("eng".into()),
                title: Some("English".into()),
            },
            SubtitleTrack {
                index: 3,
                codec: "ass".into(),
                language: Some("spa".into()),
                title: Some("Español".into()),
            },
        ];
        let pref = SeriesPreference {
            sub_enabled: Some(true),
            sub_kind: Some("embedded".into()),
            sub_lang: Some("es".into()),
            sub_format: Some("ass".into()),
            sub_burn_in: Some(false),
            ..Default::default()
        };
        let matched = match_subtitle(&pref, "media-1", &embedded, &[]).expect("matched");
        assert_eq!(
            matched.source,
            SubtitleSource::Embedded {
                media_id: "media-1".into(),
                track_index: 3,
            }
        );
        assert!(matched.ass);
        assert!(!matched.burn_in);
    }
}
