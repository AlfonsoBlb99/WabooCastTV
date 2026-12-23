use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::http::{header, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::Response;
use futures_core::Stream;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::process::{ChildStdout, Command};

use crate::media::{is_compatible_video_profile, MediaInfo};
use crate::subtitles::{escape_ffmpeg_filter_path, SubtitleFormat, TempSubtitleGuard};

const PIPE_CHUNK_BYTES: usize = 128 * 1024;
const MIN_HEIGHT: u32 = 144;
const MAX_HEIGHT: u32 = 4320;

pub const HEADER_STREAM_MODE: HeaderName = HeaderName::from_static("x-waboocast-stream-mode");
pub const HEADER_ENCODER: HeaderName = HeaderName::from_static("x-waboocast-encoder");
pub const HEADER_SUBTITLES: HeaderName = HeaderName::from_static("x-waboocast-subtitles");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HwEncoder {
    Nvenc,
    Qsv,
    Amf,
    Libx264,
}

impl HwEncoder {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nvenc => "h264_nvenc",
            Self::Qsv => "h264_qsv",
            Self::Amf => "h264_amf",
            Self::Libx264 => "libx264",
        }
    }
}

/// Parses `ffmpeg -hide_banner -encoders` output and returns supported H.264 encoders in priority order.
pub fn parse_candidate_encoders(output: &str) -> Vec<HwEncoder> {
    let mut has_nvenc = false;
    let mut has_qsv = false;
    let mut has_amf = false;
    let mut has_x264 = false;

    for line in output.lines() {
        let mut parts = line.split_whitespace();
        let _flags = parts.next();
        let Some(name) = parts.next() else {
            continue;
        };
        match name {
            "h264_nvenc" => has_nvenc = true,
            "h264_qsv" => has_qsv = true,
            "h264_amf" => has_amf = true,
            "libx264" => has_x264 = true,
            _ => {}
        }
    }

    let mut result = Vec::with_capacity(4);
    if has_nvenc {
        result.push(HwEncoder::Nvenc);
    }
    if has_qsv {
        result.push(HwEncoder::Qsv);
    }
    if has_amf {
        result.push(HwEncoder::Amf);
    }
    if has_x264 {
        result.push(HwEncoder::Libx264);
    }
    result
}

async fn probe_encoder(encoder: HwEncoder) -> bool {
    let mut command = Command::new("ffmpeg");
    command.kill_on_drop(true)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=256x256:d=0.1",
            "-frames:v",
            "1",
            "-c:v",
            encoder.as_str(),
            "-f",
            "null",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let status = tokio::time::timeout(std::time::Duration::from_secs(8), command.status()).await;
    matches!(status, Ok(Ok(s)) if s.success())
}

/// Autodetects the best working hardware H.264 encoder on this machine, falling back to `libx264`.
pub async fn detect_hw_encoder() -> HwEncoder {
    let mut command = Command::new("ffmpeg");
    command.kill_on_drop(true)
        .args(["-hide_banner", "-encoders"])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let output = tokio::time::timeout(std::time::Duration::from_secs(8), command.output()).await;

    let Ok(Ok(output)) = output else {
        return HwEncoder::Libx264;
    };
    if !output.status.success() {
        return HwEncoder::Libx264;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    for candidate in parse_candidate_encoders(&stdout) {
        if candidate == HwEncoder::Libx264 {
            return HwEncoder::Libx264;
        }
        // Verify GPU/driver actually supports the compiled-in hardware encoder.
        if probe_encoder(candidate).await {
            return candidate;
        }
    }

    HwEncoder::Libx264
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StreamModeParam {
    #[default]
    Auto,
    Direct,
    Remux,
    Transcode,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamQuery {
    pub mode: StreamModeParam,
    pub max_height: Option<u32>,
    pub start_ms: Option<u64>,
    pub sub_track: Option<usize>,
    pub sub_id: Option<String>,
    pub burn_in: bool,
    pub audio_track: Option<usize>,
}

impl StreamQuery {
    pub fn wants_burn_in(&self) -> bool {
        self.burn_in && (self.sub_track.is_some() || self.sub_id.is_some())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BurnInSubtitle {
    Embedded {
        media_path: PathBuf,
        subtitle_index: usize,
    },
    External {
        path: PathBuf,
        format: SubtitleFormat,
    },
}

pub fn parse_stream_query(query: Option<&str>) -> Result<StreamQuery, &'static str> {
    let mut parsed = StreamQuery::default();
    let Some(raw) = query else {
        return Ok(parsed);
    };

    for pair in raw.split('&').filter(|s| !s.is_empty()) {
        let (key, val) = pair.split_once('=').unwrap_or((pair, ""));
        match key {
            "mode" => {
                parsed.mode = match val {
                    "auto" | "" => StreamModeParam::Auto,
                    "direct" => StreamModeParam::Direct,
                    "remux" => StreamModeParam::Remux,
                    "transcode" => StreamModeParam::Transcode,
                    _ => return Err("invalid mode parameter (expected auto, direct, remux, or transcode)"),
                };
            }
            "max_height" => {
                let h = val
                    .parse::<u32>()
                    .map_err(|_| "invalid max_height parameter")?;
                if !(MIN_HEIGHT..=MAX_HEIGHT).contains(&h) {
                    return Err("max_height must be between 144 and 4320");
                }
                parsed.max_height = Some(h);
            }
            "start_ms" => {
                let ms = val
                    .parse::<u64>()
                    .map_err(|_| "invalid start_ms parameter")?;
                parsed.start_ms = Some(ms);
            }
            "sub_track" => {
                let idx = val
                    .parse::<usize>()
                    .map_err(|_| "invalid sub_track parameter")?;
                parsed.sub_track = Some(idx);
            }
            "sub_id" => {
                if !val.is_empty() {
                    parsed.sub_id = Some(val.to_string());
                }
            }
            "burn_in" => {
                parsed.burn_in = match val {
                    "true" | "1" => true,
                    "false" | "0" | "" => false,
                    _ => return Err("invalid burn_in parameter (expected true or false)"),
                };
            }
            "audio_track" => {
                let idx = val
                    .parse::<usize>()
                    .map_err(|_| "invalid audio_track parameter")?;
                parsed.audio_track = Some(idx);
            }
            _ => {}
        }
    }

    if parsed.sub_track.is_some() && parsed.sub_id.is_some() {
        return Err("cannot specify both sub_track and sub_id");
    }

    Ok(parsed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamStrategy {
    Direct,
    Remux { copy_audio: bool },
    Transcode { max_height: Option<u32>, copy_audio: bool },
}

fn can_remux_video(info: &MediaInfo) -> bool {
    let Some(codec) = info.video_codec.as_deref() else {
        return false;
    };
    matches!(codec.to_ascii_lowercase().as_str(), "h264" | "hevc" | "h265")
        && is_compatible_video_profile(
            codec,
            info.video_profile.as_deref(),
            info.video_pix_fmt.as_deref(),
        )
}

fn can_copy_audio_in_mp4(info: Option<&MediaInfo>, audio_track: Option<usize>) -> bool {
    let Some(info) = info else {
        return true;
    };
    let track = audio_track
        .and_then(|idx| info.audio_tracks.get(idx))
        .or_else(|| info.audio_tracks.first());
    let Some(track) = track else {
        return true;
    };
    matches!(
        track.codec.to_ascii_lowercase().as_str(),
        "aac" | "mp3" | "ac3" | "eac3"
    )
}

fn downscale_target(info: Option<&MediaInfo>, max_height: Option<u32>) -> Option<u32> {
    let max_h = max_height?;
    match info.and_then(|m| m.height) {
        Some(h) if h > max_h => Some(max_h),
        Some(_) => None,
        None => Some(max_h),
    }
}

pub fn decide_strategy(info: Option<&MediaInfo>, query: &StreamQuery) -> StreamStrategy {
    let copy_audio = can_copy_audio_in_mp4(info, query.audio_track);
    if query.wants_burn_in() {
        return StreamStrategy::Transcode {
            max_height: downscale_target(info, query.max_height),
            copy_audio,
        };
    }

    match query.mode {
        StreamModeParam::Direct => StreamStrategy::Direct,
        StreamModeParam::Remux => StreamStrategy::Remux { copy_audio },
        StreamModeParam::Transcode => StreamStrategy::Transcode {
            max_height: downscale_target(info, query.max_height),
            copy_audio,
        },
        StreamModeParam::Auto => {
            if let Some(target_h) = downscale_target(info, query.max_height) {
                return StreamStrategy::Transcode {
                    max_height: Some(target_h),
                    copy_audio,
                };
            }
            let Some(info) = info else {
                return StreamStrategy::Direct;
            };
            if info.direct_play {
                return StreamStrategy::Direct;
            }
            if can_remux_video(info) && copy_audio {
                return StreamStrategy::Remux { copy_audio: true };
            }
            StreamStrategy::Transcode {
                max_height: None,
                copy_audio,
            }
        }
    }
}

pub fn build_ffmpeg_args(
    path: &Path,
    strategy: StreamStrategy,
    encoder: HwEncoder,
    start_ms: Option<u64>,
    burn_in: Option<&BurnInSubtitle>,
    audio_track: Option<usize>,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
    ];

    if let Some(ms) = start_ms.filter(|&ms| ms > 0) {
        args.push("-ss".into());
        args.push(format!("{:.3}", ms as f64 / 1000.0).into());
    }

    args.push("-i".into());
    args.push(path.as_os_str().to_os_string());
    args.push("-map".into());
    args.push("0:v:0?".into());
    args.push("-map".into());
    args.push(format!("0:a:{}?", audio_track.unwrap_or(0)).into());

    match strategy {
        StreamStrategy::Remux { copy_audio } => {
            args.push("-c:v".into());
            args.push("copy".into());
            if copy_audio {
                args.push("-c:a".into());
                args.push("copy".into());
            } else {
                args.extend(["-c:a", "aac", "-b:a", "192k", "-ac", "2"].map(OsString::from));
            }
        }
        StreamStrategy::Direct => {
            args.extend(["-c:v", "copy", "-c:a", "copy"].map(OsString::from));
        }
        StreamStrategy::Transcode {
            max_height,
            copy_audio,
        } => {
            args.push("-c:v".into());
            args.push(encoder.as_str().into());
            match encoder {
                HwEncoder::Nvenc => {
                    args.extend(["-preset", "p4", "-cq", "23"].map(OsString::from));
                }
                HwEncoder::Qsv => {
                    args.extend(
                        ["-preset", "veryfast", "-global_quality", "23"].map(OsString::from),
                    );
                }
                HwEncoder::Amf => {
                    args.extend(["-quality", "balanced"].map(OsString::from));
                }
                HwEncoder::Libx264 => {
                    args.extend(
                        ["-preset", "veryfast", "-crf", "23", "-pix_fmt", "yuv420p"]
                            .map(OsString::from),
                    );
                }
            }
            let mut filters: Vec<String> = Vec::new();
            if let Some(sub) = burn_in {
                // Input seeking resets timestamps. Render cues on the original timeline,
                // then return video to the same segment-relative clock as audio.
                let offset = start_ms.filter(|&ms| ms > 0);
                if let Some(ms) = offset {
                    filters.push(format!("setpts=PTS+{ms}/1000/TB"));
                }
                match sub {
                    BurnInSubtitle::Embedded {
                        media_path,
                        subtitle_index,
                    } => {
                        let escaped = escape_ffmpeg_filter_path(media_path);
                        filters.push(format!("subtitles='{escaped}':si={subtitle_index}"));
                    }
                    BurnInSubtitle::External { path, format } => {
                        let escaped = escape_ffmpeg_filter_path(path);
                        let filter_name = match format {
                            SubtitleFormat::Ass => "ass",
                            SubtitleFormat::Srt => "subtitles",
                        };
                        filters.push(format!("{filter_name}='{escaped}'"));
                    }
                }
                if let Some(ms) = offset {
                    filters.push(format!("setpts=PTS-{ms}/1000/TB"));
                }
            }
            if let Some(h) = max_height {
                filters.push(format!("scale=-2:{h}"));
            }
            if !filters.is_empty() {
                args.push("-vf".into());
                args.push(filters.join(",").into());
            }
            if copy_audio {
                args.extend(["-c:a", "copy"].map(OsString::from));
            } else {
                args.extend(["-c:a", "aac", "-b:a", "192k", "-ac", "2"].map(OsString::from));
            }
        }
    }

    args.extend(
        [
            "-f",
            "mp4",
            "-movflags",
            "frag_keyframe+empty_moov+default_base_moof",
            "pipe:1",
        ]
        .map(OsString::from),
    );
    args
}

struct PipeStream {
    // Kept alive for the lifetime of the HTTP body; kill_on_drop terminates ffmpeg on disconnect.
    exit: Pin<Box<dyn std::future::Future<Output = std::io::Result<std::process::ExitStatus>> + Send>>,
    // Dropped after child so the temporary external subtitle file is removed once ffmpeg stops.
    _temp_sub: Option<TempSubtitleGuard>,
    stdout: ChildStdout,
    buf: Option<Vec<u8>>,
}

impl Stream for PipeStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let buf = this
            .buf
            .get_or_insert_with(|| Vec::with_capacity(PIPE_CHUNK_BYTES));
        let mut read_buf = ReadBuf::uninit(buf.spare_capacity_mut());
        match Pin::new(&mut this.stdout).poll_read(cx, &mut read_buf) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(err)) => {
                this.buf = None;
                Poll::Ready(Some(Err(err)))
            }
            Poll::Ready(Ok(())) => {
                let n = read_buf.filled().len();
                if n == 0 {
                    this.buf = None;
                    // EOF may arrive before the child publishes its exit status.
                    let status = match std::task::ready!(this.exit.as_mut().poll(cx)) {
                        Ok(status) => status,
                        Err(err) => return Poll::Ready(Some(Err(err))),
                    };
                    if !status.success() {
                        return Poll::Ready(Some(Err(std::io::Error::other(format!(
                            "ffmpeg exited with status {status}"
                        )))));
                    }
                    Poll::Ready(None)
                } else {
                    let mut out = this.buf.take().unwrap();
                    // SAFETY: tokio's AsyncRead initialized `n` bytes in `out.spare_capacity_mut()`.
                    unsafe { out.set_len(n) };
                    Poll::Ready(Some(Ok(Bytes::from(out))))
                }
            }
        }
    }
}

pub fn stream_ffmpeg_pipe(
    path: &Path,
    method: &Method,
    strategy: StreamStrategy,
    encoder: HwEncoder,
    start_ms: Option<u64>,
    burn_in: Option<&BurnInSubtitle>,
    temp_sub: Option<TempSubtitleGuard>,
    audio_track: Option<usize>,
) -> Result<Response, StatusCode> {
    let mode_label = match strategy {
        StreamStrategy::Remux { .. } => "remux",
        StreamStrategy::Transcode { .. } => "transcode",
        StreamStrategy::Direct => "direct",
    };

    if *method == Method::HEAD {
        drop(temp_sub);
        let mut resp = Response::new(Body::empty());
        let headers = resp.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp4"));
        headers.insert(HEADER_STREAM_MODE, HeaderValue::from_static(mode_label));
        if matches!(strategy, StreamStrategy::Transcode { .. }) {
            headers.insert(HEADER_ENCODER, HeaderValue::from_static(encoder.as_str()));
        }
        if burn_in.is_some() {
            headers.insert(HEADER_SUBTITLES, HeaderValue::from_static("burn-in"));
        }
        return Ok(resp);
    }

    let args = build_ffmpeg_args(path, strategy, encoder, start_ms, burn_in, audio_track);
    let mut child = Command::new("ffmpeg")
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let stdout = child
        .stdout
        .take()
        .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;

    let stream = PipeStream {
        exit: Box::pin(async move {
            tokio::time::timeout(std::time::Duration::from_secs(5), child.wait())
                .await.map_err(std::io::Error::other)?
        }),
        _temp_sub: temp_sub,
        stdout,
        buf: None,
    };

    let mut resp = Response::new(Body::from_stream(stream));
    let headers = resp.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp4"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(HEADER_STREAM_MODE, HeaderValue::from_static(mode_label));
    if matches!(strategy, StreamStrategy::Transcode { .. }) {
        headers.insert(HEADER_ENCODER, HeaderValue::from_static(encoder.as_str()));
    }
    if burn_in.is_some() {
        headers.insert(HEADER_SUBTITLES, HeaderValue::from_static("burn-in"));
    }
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{parse_ffprobe_json, AudioTrack};

    fn sample_media(
        format_name: &str,
        video_codec: Option<&str>,
        video_profile: Option<&str>,
        video_pix_fmt: Option<&str>,
        height: Option<u32>,
        audio_codec: Option<&str>,
        direct_play: bool,
    ) -> MediaInfo {
        MediaInfo {
            duration_ms: Some(60_000),
            format_name: Some(format_name.to_string()),
            video_codec: video_codec.map(str::to_string),
            video_profile: video_profile.map(str::to_string),
            video_pix_fmt: video_pix_fmt.map(str::to_string),
            width: height.map(|h| h * 16 / 9),
            height,
            audio_tracks: audio_codec
                .map(|c| {
                    vec![AudioTrack {
                        index: 1,
                        codec: c.to_string(),
                        language: None,
                        title: None,
                        channels: Some(2),
                    }]
                })
                .unwrap_or_default(),
            subtitle_tracks: Vec::new(),
            chapters: Vec::new(),
            direct_play,
        }
    }

    #[test]
    fn parse_candidate_encoders_follows_priority_order() {
        let output = "\
 V..... libx264              libx264 H.264 / AVC
 V....D h264_amf             AMD AMF H.264 Encoder
 V....D h264_qsv             H.264 / AVC / MPEG-4 AVC (Intel Quick Sync Video acceleration)
 V....D h264_nvenc           NVIDIA NVENC H.264 encoder
";
        assert_eq!(
            parse_candidate_encoders(output),
            vec![
                HwEncoder::Nvenc,
                HwEncoder::Qsv,
                HwEncoder::Amf,
                HwEncoder::Libx264
            ]
        );

        let cpu_only = " V..... libx264              libx264 H.264\n";
        assert_eq!(parse_candidate_encoders(cpu_only), vec![HwEncoder::Libx264]);
        assert!(parse_candidate_encoders("").is_empty());
    }

    #[test]
    fn decide_strategy_picks_direct_remux_and_transcode_correctly() {
        let auto = StreamQuery::default();

        // Compatible MKV -> Direct.
        let mkv = sample_media("matroska,webm", Some("hevc"), Some("Main 10"), Some("yuv420p10le"), Some(2160), Some("aac"), true);
        assert_eq!(decide_strategy(Some(&mkv), &auto), StreamStrategy::Direct);

        // Compatible MP3 -> Direct.
        let mp3 = sample_media("mp3", None, None, None, None, Some("mp3"), true);
        assert_eq!(decide_strategy(Some(&mp3), &auto), StreamStrategy::Direct);

        // AVI with H.264 + AAC -> Remux (-c copy).
        let avi_h264 = sample_media("avi", Some("h264"), Some("High"), Some("yuv420p"), Some(1080), Some("aac"), false);
        assert_eq!(
            decide_strategy(Some(&avi_h264), &auto),
            StreamStrategy::Remux { copy_audio: true }
        );

        // AVI with mpeg4 + mp3 -> Transcode video, copy compatible audio.
        let avi_mpeg4 = sample_media("avi", Some("mpeg4"), None, Some("yuv420p"), Some(480), Some("mp3"), false);
        assert_eq!(
            decide_strategy(Some(&avi_mpeg4), &auto),
            StreamStrategy::Transcode {
                max_height: None,
                copy_audio: true,
            }
        );

        // AVI with mpeg4 + vorbis -> Transcode video and audio.
        let avi_vorbis = sample_media("avi", Some("mpeg4"), None, Some("yuv420p"), Some(480), Some("vorbis"), false);
        assert_eq!(
            decide_strategy(Some(&avi_vorbis), &auto),
            StreamStrategy::Transcode {
                max_height: None,
                copy_audio: false,
            }
        );

        // 4K MKV with max_height=1080 -> Transcode with downscale, copy AAC audio.
        let downscale_q = StreamQuery {
            mode: StreamModeParam::Auto,
            max_height: Some(1080),
            ..Default::default()
        };
        assert_eq!(
            decide_strategy(Some(&mkv), &downscale_q),
            StreamStrategy::Transcode {
                max_height: Some(1080),
                copy_audio: true,
            }
        );

        // 1080p MP4 with max_height=1080 -> no downscale needed -> Direct.
        let mp4_1080 = sample_media("mov,mp4", Some("h264"), Some("High"), Some("yuv420p"), Some(1080), Some("aac"), true);
        assert_eq!(decide_strategy(Some(&mp4_1080), &downscale_q), StreamStrategy::Direct);

        // Direct-play MP4 with burn_in=true and sub_track -> forces Transcode, keeps audio copy.
        let burn_q = StreamQuery {
            mode: StreamModeParam::Auto,
            sub_track: Some(2),
            burn_in: true,
            ..Default::default()
        };
        assert_eq!(
            decide_strategy(Some(&mp4_1080), &burn_q),
            StreamStrategy::Transcode {
                max_height: None,
                copy_audio: true,
            }
        );
    }

    #[test]
    fn exotic_h264_profiles_and_pix_fmts_are_not_direct_play() {
        let high10_json = r#"{
            "streams": [
                {
                    "index": 0,
                    "codec_name": "h264",
                    "codec_type": "video",
                    "profile": "High 10",
                    "pix_fmt": "yuv420p10le",
                    "width": 1920,
                    "height": 1080
                },
                { "index": 1, "codec_name": "aac", "codec_type": "audio" }
            ],
            "format": { "format_name": "matroska,webm", "duration": "120.0" }
        }"#;
        let high10 = parse_ffprobe_json(high10_json).expect("parse high10");
        assert!(!high10.direct_play);
        assert_eq!(
            decide_strategy(Some(&high10), &StreamQuery::default()),
            StreamStrategy::Transcode {
                max_height: None,
                copy_audio: true,
            }
        );

        let yuv444_json = r#"{
            "streams": [
                {
                    "index": 0,
                    "codec_name": "hevc",
                    "codec_type": "video",
                    "profile": "Rext",
                    "pix_fmt": "yuv444p",
                    "width": 3840,
                    "height": 2160
                },
                { "index": 1, "codec_name": "aac", "codec_type": "audio" }
            ],
            "format": { "format_name": "matroska,webm", "duration": "120.0" }
        }"#;
        let yuv444 = parse_ffprobe_json(yuv444_json).expect("parse yuv444");
        assert!(!yuv444.direct_play);
        assert_eq!(
            decide_strategy(Some(&yuv444), &StreamQuery::default()),
            StreamStrategy::Transcode {
                max_height: None,
                copy_audio: true,
            }
        );
    }

    #[test]
    fn build_ffmpeg_args_generates_expected_remux_and_transcode_commands() {
        let path = Path::new("movie.avi");

        let remux_args: Vec<String> = build_ffmpeg_args(
            path,
            StreamStrategy::Remux { copy_audio: true },
            HwEncoder::Nvenc,
            None,
            None,
            Some(1),
        )
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
        assert!(remux_args.windows(2).any(|w| w == ["-map", "0:a:1?"]));
        assert!(remux_args.windows(2).any(|w| w == ["-c:v", "copy"]));
        assert!(remux_args.windows(2).any(|w| w == ["-c:a", "copy"]));
        assert!(remux_args.windows(2).any(|w| w == ["-movflags", "frag_keyframe+empty_moov+default_base_moof"]));
        assert_eq!(remux_args.last().map(String::as_str), Some("pipe:1"));

        let transcode_args: Vec<String> = build_ffmpeg_args(
            path,
            StreamStrategy::Transcode {
                max_height: Some(1080),
                copy_audio: false,
            },
            HwEncoder::Qsv,
            Some(12_500),
            None,
            None,
        )
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
        let ss_pos = transcode_args.iter().position(|a| a == "-ss").expect("-ss");
        let i_pos = transcode_args.iter().position(|a| a == "-i").expect("-i");
        assert!(ss_pos < i_pos, "-ss must precede -i for fast seek");
        assert_eq!(transcode_args[ss_pos + 1], "12.500");
        assert!(transcode_args.windows(2).any(|w| w == ["-c:v", "h264_qsv"]));
        assert!(transcode_args.windows(2).any(|w| w == ["-vf", "scale=-2:1080"]));
        assert!(transcode_args.windows(2).any(|w| w == ["-c:a", "aac"]));
        assert!(transcode_args.windows(2).any(|w| w == ["-movflags", "frag_keyframe+empty_moov+default_base_moof"]));
        assert_eq!(transcode_args.last().map(String::as_str), Some("pipe:1"));

        let copy_audio_args: Vec<String> = build_ffmpeg_args(
            path,
            StreamStrategy::Transcode {
                max_height: None,
                copy_audio: true,
            },
            HwEncoder::Qsv,
            None,
            None,
            None,
        )
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
        assert!(copy_audio_args.windows(2).any(|w| w == ["-c:a", "copy"]));

        let burn_in = BurnInSubtitle::Embedded {
            media_path: PathBuf::from(r"\\?\D:\Movies\Test [1]\movie.mkv"),
            subtitle_index: 2,
        };
        let seek_args = build_ffmpeg_args(
            path,
            StreamStrategy::Transcode {
                max_height: None,
                copy_audio: true,
            },
            HwEncoder::Qsv,
            Some(12_500),
            Some(&burn_in),
            None,
        );
        assert!(seek_args.iter().any(|a| {
            let f = a.to_string_lossy();
            f.starts_with("setpts=PTS+12500/1000/TB,subtitles=")
                && f.ends_with(",setpts=PTS-12500/1000/TB")
        }));
        let burn_args: Vec<String> = build_ffmpeg_args(
            path,
            StreamStrategy::Transcode {
                max_height: Some(720),
                copy_audio: true,
            },
            HwEncoder::Qsv,
            None,
            Some(&burn_in),
            None,
        )
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
        assert!(burn_args.windows(2).any(|w| {
            w == [
                "-vf",
                r"subtitles='D\:/Movies/Test \[1\]/movie.mkv':si=2,scale=-2:720",
            ]
        }));
    }

    #[test]
    fn parse_stream_query_validates_params() {
        let q = parse_stream_query(Some(
            "mode=transcode&max_height=1080&start_ms=5000&sub_track=3&burn_in=true",
        ))
        .expect("valid query");
        assert_eq!(q.mode, StreamModeParam::Transcode);
        assert_eq!(q.max_height, Some(1080));
        assert_eq!(q.start_ms, Some(5000));
        assert_eq!(q.sub_track, Some(3));
        assert!(q.burn_in);
        assert!(q.wants_burn_in());

        assert!(parse_stream_query(Some("mode=bogus")).is_err());
        assert!(parse_stream_query(Some("max_height=50")).is_err());
        assert!(parse_stream_query(Some("max_height=9999")).is_err());
        assert!(parse_stream_query(Some("start_ms=abc")).is_err());
        assert!(parse_stream_query(Some("sub_track=abc")).is_err());
        assert!(parse_stream_query(Some("burn_in=maybe")).is_err());
        assert!(parse_stream_query(Some("sub_track=1&sub_id=abc")).is_err());
    }
}
