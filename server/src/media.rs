use std::collections::HashMap;
use std::io::SeekFrom;
use std::path::Path;
use std::pin::Pin;
use std::process::Stdio;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use futures_core::Stream;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncSeekExt, ReadBuf};

const MEDIA_CHUNK_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioTrack {
    pub index: usize,
    pub codec: String,
    pub language: Option<String>,
    pub title: Option<String>,
    pub channels: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleTrack {
    pub index: usize,
    pub codec: String,
    pub language: Option<String>,
    pub title: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chapter {
    pub start_ms: u64,
    pub end_ms: u64,
    pub title: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaInfo {
    pub duration_ms: Option<u64>,
    pub format_name: Option<String>,
    pub video_codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_pix_fmt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_transfer: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub audio_tracks: Vec<AudioTrack>,
    pub subtitle_tracks: Vec<SubtitleTrack>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chapters: Vec<Chapter>,
    pub direct_play: bool,
}

impl MediaInfo {
    pub fn is_hdr(&self) -> bool {
        matches!(
            self.color_transfer.as_deref().map(str::to_ascii_lowercase).as_deref(),
            Some("smpte2084" | "arib-std-b67")
        )
    }
}

#[derive(Deserialize)]
struct FfprobeOutput {
    #[serde(default)]
    streams: Vec<FfprobeStream>,
    format: Option<FfprobeFormat>,
    #[serde(default)]
    chapters: Vec<FfprobeChapter>,
}

#[derive(Deserialize)]
struct FfprobeChapter {
    start_time: Option<String>,
    end_time: Option<String>,
    #[serde(default)]
    tags: HashMap<String, String>,
}

#[derive(Deserialize)]
struct FfprobeFormat {
    format_name: Option<String>,
    duration: Option<String>,
}

#[derive(Deserialize)]
struct FfprobeStream {
    index: Option<usize>,
    codec_name: Option<String>,
    codec_type: Option<String>,
    profile: Option<String>,
    pix_fmt: Option<String>,
    color_transfer: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    channels: Option<u32>,
    #[serde(default)]
    tags: HashMap<String, String>,
    disposition: Option<FfprobeDisposition>,
}

#[derive(Deserialize)]
struct FfprobeDisposition {
    attached_pic: Option<u8>,
}

fn find_tag(tags: &HashMap<String, String>, key: &str) -> Option<String> {
    tags.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.clone())
        .filter(|v| !v.is_empty())
}

fn is_compatible_video(codec: &str) -> bool {
    matches!(
        codec.to_ascii_lowercase().as_str(),
        "h264" | "hevc" | "h265" | "vp9" | "av1"
    )
}

fn is_compatible_audio(codec: &str) -> bool {
    matches!(
        codec.to_ascii_lowercase().as_str(),
        "aac" | "mp3" | "opus" | "vorbis" | "flac" | "ac3" | "eac3"
    )
}

pub(crate) fn is_compatible_video_profile(
    codec: &str,
    profile: Option<&str>,
    pix_fmt: Option<&str>,
) -> bool {
    let codec_low = codec.to_ascii_lowercase();
    if let Some(pf) = pix_fmt {
        let pf_low = pf.to_ascii_lowercase();
        if codec_low == "h264" {
            if !matches!(pf_low.as_str(), "yuv420p" | "yuvj420p" | "nv12") {
                return false;
            }
        } else if !matches!(
            pf_low.as_str(),
            "yuv420p" | "yuvj420p" | "yuv420p10le" | "nv12" | "p010le"
        ) {
            return false;
        }
    }
    if codec_low == "h264" {
        if let Some(prof) = profile {
            let prof_low = prof.to_ascii_lowercase();
            if prof_low.contains("10")
                || prof_low.contains("4:2:2")
                || prof_low.contains("4:4:4")
            {
                return false;
            }
        }
    }
    true
}

fn compute_direct_play(
    format_name: Option<&str>,
    video_codec: Option<&str>,
    video_profile: Option<&str>,
    video_pix_fmt: Option<&str>,
    audio_tracks: &[AudioTrack],
) -> bool {
    let Some(fmt) = format_name else {
        return false;
    };
    let formats: Vec<String> = fmt
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    if formats.iter().any(|f| f == "mp3") && video_codec.is_none() {
        return audio_tracks.is_empty()
            || audio_tracks
                .iter()
                .any(|t| t.codec.eq_ignore_ascii_case("mp3"));
    }

    let compatible_container = formats
        .iter()
        .any(|f| matches!(f.as_str(), "mp4" | "mov" | "matroska" | "webm"));
    if !compatible_container {
        return false;
    }

    let video_ok = match video_codec {
        Some(codec) => {
            is_compatible_video(codec)
                && is_compatible_video_profile(codec, video_profile, video_pix_fmt)
        }
        None => true,
    };
    let audio_ok = audio_tracks.is_empty()
        || audio_tracks
            .iter()
            .any(|t| is_compatible_audio(&t.codec));

    video_ok && audio_ok
}

pub fn parse_ffprobe_json(json: &str) -> Result<MediaInfo, String> {
    let parsed: FfprobeOutput =
        serde_json::from_str(json).map_err(|err| format!("invalid ffprobe json: {err}"))?;

    let format_name = parsed
        .format
        .as_ref()
        .and_then(|f| f.format_name.clone())
        .filter(|s| !s.is_empty());

    let duration_ms = parsed
        .format
        .as_ref()
        .and_then(|f| f.duration.as_deref())
        .and_then(|d| d.parse::<f64>().ok())
        .filter(|secs| secs.is_finite() && *secs >= 0.0)
        .map(|secs| (secs * 1000.0).round() as u64);

    let mut video_codec = None;
    let mut video_profile = None;
    let mut video_pix_fmt = None;
    let mut color_transfer = None;
    let mut width = None;
    let mut height = None;
    let mut audio_tracks = Vec::new();
    let mut subtitle_tracks = Vec::new();

    for (pos, stream) in parsed.streams.into_iter().enumerate() {
        let index = stream.index.unwrap_or(pos);
        let codec_type = stream.codec_type.as_deref().unwrap_or("");
        let codec = stream.codec_name.unwrap_or_default();

        match codec_type {
            "video" => {
                // Skip embedded cover art (e.g., MJPEG/PNG attached_pic in MP3/MP4).
                if stream.disposition.and_then(|d| d.attached_pic) == Some(1) {
                    continue;
                }
                if video_codec.is_none() && !codec.is_empty() {
                    video_codec = Some(codec);
                    video_profile = stream.profile.filter(|s| !s.is_empty());
                    video_pix_fmt = stream.pix_fmt.filter(|s| !s.is_empty());
                    color_transfer = stream.color_transfer.filter(|s| !s.is_empty());
                    width = stream.width;
                    height = stream.height;
                }
            }
            "audio" => {
                audio_tracks.push(AudioTrack {
                    index,
                    codec,
                    language: find_tag(&stream.tags, "language"),
                    title: find_tag(&stream.tags, "title"),
                    channels: stream.channels,
                });
            }
            "subtitle" => {
                subtitle_tracks.push(SubtitleTrack {
                    index,
                    codec,
                    language: find_tag(&stream.tags, "language"),
                    title: find_tag(&stream.tags, "title"),
                });
            }
            _ => {}
        }
    }

    let mut chapters: Vec<Chapter> = parsed
        .chapters
        .into_iter()
        .filter_map(|ch| {
            let start = ch
                .start_time
                .as_deref()
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0)?;
            let end = ch
                .end_time
                .as_deref()
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v >= start)
                .unwrap_or(start);
            let start_ms = (start * 1000.0).round() as u64;
            let end_ms = (end * 1000.0).round() as u64;
            Some(Chapter {
                start_ms,
                end_ms,
                title: find_tag(&ch.tags, "title"),
            })
        })
        .collect();
    chapters.sort_by_key(|c| c.start_ms);

    let direct_play = compute_direct_play(
        format_name.as_deref(),
        video_codec.as_deref(),
        video_profile.as_deref(),
        video_pix_fmt.as_deref(),
        &audio_tracks,
    );

    Ok(MediaInfo {
        duration_ms,
        format_name,
        video_codec,
        video_profile,
        video_pix_fmt,
        color_transfer,
        width,
        height,
        audio_tracks,
        subtitle_tracks,
        chapters,
        direct_play,
    })
}

pub async fn probe_file(path: &Path) -> Option<MediaInfo> {
    let mut command = tokio::process::Command::new("ffprobe");
    command
        .args([
            "-v",
            "quiet",
            "-protocol_whitelist", "file,pipe",
            "-print_format",
            "json",
            "-show_entries",
            concat!(
                "format=format_name,duration:",
                "stream=index,codec_name,codec_type,profile,pix_fmt,color_transfer,width,height,channels:",
                "stream_tags:stream_disposition=attached_pic:chapter=start_time,end_time:chapter_tags"
            ),
            "--",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(30), command.output())
        .await.ok()?.ok()?;

    if !output.status.success() {
        return None;
    }

    let stdout = std::str::from_utf8(&output.stdout).ok()?;
    parse_ffprobe_json(stdout).ok()
}

pub fn content_type_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("mp4" | "m4v") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("m4a") => "audio/mp4",
        Some("ts" | "mts" | "m2ts") => "video/mp2t",
        Some("mpg" | "mpeg" | "vob") => "video/mpeg",
        Some("wmv") => "video/x-ms-wmv",
        Some("asf") => "video/x-ms-asf",
        Some("flv") => "video/x-flv",
        Some("ogv") => "video/ogg",
        Some("3gp") => "video/3gpp",
        Some("3g2") => "video/3gpp2",
        Some("mkv") => "video/x-matroska",
        Some("avi") => "video/x-msvideo",
        Some("webm") => "video/webm",
        Some("mp3") => "audio/mpeg",
        Some("flac") => "audio/flac",
        Some("wav") => "audio/wav",
        Some("ogg") => "audio/ogg",
        _ => "application/octet-stream",
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum RangeOutcome {
    Full,
    Partial { start: u64, end: u64 },
    Unsatisfiable,
}

/// Parses an RFC 7233 single byte range (`bytes=START-END`, `bytes=START-`, `bytes=-SUFFIX`).
/// Non-bytes units, multi-range headers, and malformed syntax fall back to `RangeOutcome::Full`.
pub fn parse_byte_range(header_value: &str, file_len: u64) -> RangeOutcome {
    let trimmed = header_value.trim();
    if !trimmed.as_bytes().get(..6).is_some_and(|s| s.eq_ignore_ascii_case(b"bytes=")) {
        return RangeOutcome::Full;
    }
    let spec = trimmed[6..].trim();
    if spec.contains(',') {
        return RangeOutcome::Full;
    }
    let Some((start_str, end_str)) = spec.split_once('-') else {
        return RangeOutcome::Full;
    };
    let start_str = start_str.trim();
    let end_str = end_str.trim();

    if start_str.is_empty() && end_str.is_empty() {
        return RangeOutcome::Full;
    }

    if start_str.is_empty() {
        let Ok(suffix) = end_str.parse::<u64>() else {
            return RangeOutcome::Full;
        };
        if suffix == 0 || file_len == 0 {
            return RangeOutcome::Unsatisfiable;
        }
        let start = file_len.saturating_sub(suffix);
        return RangeOutcome::Partial {
            start,
            end: file_len - 1,
        };
    }

    let Ok(start) = start_str.parse::<u64>() else {
        return RangeOutcome::Full;
    };

    if end_str.is_empty() {
        if file_len == 0 || start >= file_len {
            return RangeOutcome::Unsatisfiable;
        }
        return RangeOutcome::Partial {
            start,
            end: file_len - 1,
        };
    }

    let Ok(end) = end_str.parse::<u64>() else {
        return RangeOutcome::Full;
    };

    if start > end || file_len == 0 || start >= file_len {
        return RangeOutcome::Unsatisfiable;
    }

    RangeOutcome::Partial {
        start,
        end: end.min(file_len - 1),
    }
}

struct BoundedFileStream {
    file: tokio::fs::File,
    remaining: u64,
    buf: Option<Vec<u8>>,
}

impl BoundedFileStream {
    fn new(file: tokio::fs::File, len: u64) -> Self {
        Self {
            file,
            remaining: len,
            buf: None,
        }
    }
}

impl Stream for BoundedFileStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.remaining == 0 {
            this.buf = None;
            return Poll::Ready(None);
        }
        let max_read = (this.remaining as usize).min(MEDIA_CHUNK_BYTES);
        let buf = this
            .buf
            .get_or_insert_with(|| Vec::with_capacity(max_read));
        let cap = buf.capacity().min(max_read);
        let mut read_buf = ReadBuf::uninit(&mut buf.spare_capacity_mut()[..cap]);
        match Pin::new(&mut this.file).poll_read(cx, &mut read_buf) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(err)) => {
                this.buf = None;
                Poll::Ready(Some(Err(err)))
            }
            Poll::Ready(Ok(())) => {
                let n = read_buf.filled().len();
                if n == 0 {
                    this.remaining = 0;
                    this.buf = None;
                    Poll::Ready(None)
                } else {
                    let mut out = this.buf.take().unwrap();
                    // SAFETY: tokio's AsyncRead initialized `n` bytes in `out.spare_capacity_mut()`.
                    unsafe { out.set_len(n) };
                    this.remaining -= n as u64;
                    Poll::Ready(Some(Ok(Bytes::from(out))))
                }
            }
        }
    }
}

pub async fn serve_file_range(
    path: &Path,
    method: &Method,
    req_headers: &HeaderMap,
) -> Result<Response, StatusCode> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let meta = file.metadata().await.map_err(|_| StatusCode::NOT_FOUND)?;
    if !meta.is_file() {
        return Err(StatusCode::NOT_FOUND);
    }

    let file_len = meta.len();
    let content_type = content_type_for_path(path);
    let is_head = *method == Method::HEAD;

    let range_outcome = match req_headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        Some(value) => parse_byte_range(value, file_len),
        None => RangeOutcome::Full,
    };

    match range_outcome {
        RangeOutcome::Unsatisfiable => {
            let mut resp = Response::new(Body::empty());
            *resp.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
            let headers = resp.headers_mut();
            headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            if let Ok(val) = HeaderValue::from_str(&format!("bytes */{file_len}")) {
                headers.insert(header::CONTENT_RANGE, val);
            }
            Ok(resp)
        }
        RangeOutcome::Partial { start, end } => {
            let chunk_len = end - start + 1;
            let body = if is_head {
                Body::empty()
            } else {
                file.seek(SeekFrom::Start(start))
                    .await
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
                Body::from_stream(BoundedFileStream::new(file, chunk_len))
            };

            let mut resp = Response::new(body);
            *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
            let headers = resp.headers_mut();
            headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            if let Ok(val) = HeaderValue::from_str(&chunk_len.to_string()) {
                headers.insert(header::CONTENT_LENGTH, val);
            }
            if let Ok(val) = HeaderValue::from_str(&format!("bytes {start}-{end}/{file_len}")) {
                headers.insert(header::CONTENT_RANGE, val);
            }
            Ok(resp)
        }
        RangeOutcome::Full => {
            let body = if is_head {
                Body::empty()
            } else {
                Body::from_stream(BoundedFileStream::new(file, file_len))
            };

            let mut resp = Response::new(body);
            let headers = resp.headers_mut();
            headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            if let Ok(val) = HeaderValue::from_str(&file_len.to_string()) {
                headers.insert(header::CONTENT_LENGTH, val);
            }
            Ok(resp)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_containers_have_mime_types() {
        for ext in ["MOV", "MTS", "m2ts", "ts", "mpg", "mpeg", "vob", "wmv", "asf", "flv", "ogv", "3gp", "3g2"] {
            assert!(content_type_for_path(Path::new(&format!("clip.{ext}"))).starts_with("video/"));
        }
        assert_eq!(content_type_for_path(Path::new("clip.m4a")), "audio/mp4");
    }

    #[test]
    fn parse_ffprobe_4k_hevc_mkv_with_multi_audio_and_subtitles() {
        let json = r#"{
            "streams": [
                {
                    "index": 0,
                    "codec_name": "hevc",
                    "codec_type": "video",
                    "width": 3840,
                    "height": 2160
                },
                {
                    "index": 1,
                    "codec_name": "aac",
                    "codec_type": "audio",
                    "channels": 6,
                    "tags": { "language": "jpn", "title": "Japanese 5.1" }
                },
                {
                    "index": 2,
                    "codec_name": "ac3",
                    "codec_type": "audio",
                    "channels": 2,
                    "tags": { "language": "spa", "title": "Spanish" }
                },
                {
                    "index": 3,
                    "codec_name": "ass",
                    "codec_type": "subtitle",
                    "tags": { "language": "spa", "title": "Subs ASS" }
                },
                {
                    "index": 4,
                    "codec_name": "subrip",
                    "codec_type": "subtitle",
                    "tags": { "language": "eng" }
                }
            ],
            "format": {
                "format_name": "matroska,webm",
                "duration": "1425.750000"
            }
        }"#;

        let info = parse_ffprobe_json(json).expect("parse mkv");
        assert!(info.direct_play);
        assert_eq!(info.duration_ms, Some(1_425_750));
        assert_eq!(info.format_name.as_deref(), Some("matroska,webm"));
        assert_eq!(info.video_codec.as_deref(), Some("hevc"));
        assert_eq!(info.width, Some(3840));
        assert_eq!(info.height, Some(2160));
        assert_eq!(info.audio_tracks.len(), 2);
        assert_eq!(info.audio_tracks[0].language.as_deref(), Some("jpn"));
        assert_eq!(info.audio_tracks[0].channels, Some(6));
        assert_eq!(info.audio_tracks[1].language.as_deref(), Some("spa"));
        assert_eq!(info.subtitle_tracks.len(), 2);
        assert_eq!(info.subtitle_tracks[0].codec, "ass");
        assert_eq!(info.subtitle_tracks[1].codec, "subrip");
    }

    #[test]
    fn parse_ffprobe_mp3_with_cover_art_is_direct_play() {
        let json = r#"{
            "streams": [
                {
                    "index": 0,
                    "codec_name": "mp3",
                    "codec_type": "audio",
                    "channels": 2
                },
                {
                    "index": 1,
                    "codec_name": "mjpeg",
                    "codec_type": "video",
                    "width": 500,
                    "height": 500,
                    "disposition": { "attached_pic": 1 }
                }
            ],
            "format": {
                "format_name": "mp3",
                "duration": "213.4"
            }
        }"#;

        let info = parse_ffprobe_json(json).expect("parse mp3");
        assert!(info.direct_play);
        assert_eq!(info.duration_ms, Some(213_400));
        assert_eq!(info.video_codec, None);
        assert_eq!(info.audio_tracks.len(), 1);
        assert_eq!(info.audio_tracks[0].codec, "mp3");
    }

    #[test]
    fn parse_ffprobe_avi_mpeg4_requires_transcode() {
        let json = r#"{
            "streams": [
                {
                    "index": 0,
                    "codec_name": "mpeg4",
                    "codec_type": "video",
                    "width": 720,
                    "height": 480
                },
                {
                    "index": 1,
                    "codec_name": "mp3",
                    "codec_type": "audio",
                    "channels": 2
                }
            ],
            "format": {
                "format_name": "avi",
                "duration": "3600.0"
            }
        }"#;

        let info = parse_ffprobe_json(json).expect("parse avi");
        assert!(!info.direct_play);
        assert_eq!(info.video_codec.as_deref(), Some("mpeg4"));
        assert_eq!(info.format_name.as_deref(), Some("avi"));
    }

    #[test]
    fn parse_byte_range_handles_valid_clamped_unsatisfiable_and_fallback() {
        assert_eq!(
            parse_byte_range("bytes=0-9", 100),
            RangeOutcome::Partial { start: 0, end: 9 }
        );
        assert_eq!(
            parse_byte_range("bytes=5-", 10),
            RangeOutcome::Partial { start: 5, end: 9 }
        );
        assert_eq!(
            parse_byte_range("bytes=-4", 10),
            RangeOutcome::Partial { start: 6, end: 9 }
        );
        assert_eq!(
            parse_byte_range("bytes=-50", 10),
            RangeOutcome::Partial { start: 0, end: 9 }
        );
        assert_eq!(
            parse_byte_range("bytes=4-999", 10),
            RangeOutcome::Partial { start: 4, end: 9 }
        );

        assert_eq!(parse_byte_range("bytes=10-", 10), RangeOutcome::Unsatisfiable);
        assert_eq!(parse_byte_range("bytes=999-", 10), RangeOutcome::Unsatisfiable);
        assert_eq!(parse_byte_range("bytes=8-3", 10), RangeOutcome::Unsatisfiable);
        assert_eq!(parse_byte_range("bytes=-0", 10), RangeOutcome::Unsatisfiable);
        assert_eq!(parse_byte_range("bytes=0-0", 0), RangeOutcome::Unsatisfiable);

        assert_eq!(parse_byte_range("items=0-5", 10), RangeOutcome::Full);
        assert_eq!(parse_byte_range("bytes=0-1, 4-5", 10), RangeOutcome::Full);
    }
}
