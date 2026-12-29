use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::http::{header, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::Response;
use futures_core::Stream;
use tokio::io::{AsyncRead, AsyncReadExt, ReadBuf};
use tokio::process::{ChildStdout, Command};
use tokio::sync::{Semaphore};

use crate::media::{is_compatible_video_profile, MediaInfo};
use crate::subtitles::{escape_ffmpeg_filter_path, SubtitleFormat, TempSubtitleGuard};

mod pipeline;
mod qsv_cache;

use pipeline::{apply_hdr_tonemap, cap_hdr_strategy, qsv_args_with_decoder, tune_fragments};
#[cfg(test)]
use pipeline::HDR_TONEMAP_FILTER;

const DEFAULT_MAX_TRANSCODES: usize = 2;
const MAX_TRANSCODES_LIMIT: usize = 16;
const TRANSCODE_PERMIT_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

fn parse_max_transcodes(raw: Option<&str>) -> usize {
    raw.and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|&n| (1..=MAX_TRANSCODES_LIMIT).contains(&n))
        .unwrap_or(DEFAULT_MAX_TRANSCODES)
}

fn transcode_semaphore() -> &'static Arc<Semaphore> {
    static SEM: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEM.get_or_init(|| {
        let limit = parse_max_transcodes(std::env::var("WABOOCAST_MAX_TRANSCODES").ok().as_deref());
        Arc::new(Semaphore::new(limit))
    })
}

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
    pub session: Option<String>,
    pub stream_gen: Option<u64>,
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
            "session" if (1..=64).contains(&val.len()) => parsed.session = Some(val.into()),
            "stream_gen" => parsed.stream_gen = val.parse().ok(),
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
            if can_remux_video(info) && !info.is_hdr() {
                return StreamStrategy::Remux { copy_audio };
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

    args.extend(["-protocol_whitelist".into(), "file,pipe".into()]);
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
            // Render text at the delivery resolution. Both ass and subtitles
            // use libass, which maps script coordinates to the filtered frame.
            if let Some(h) = max_height {
                filters.push(format!("scale=-2:{h}"));
            }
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

    // Bound the wait independently of the source GOP. The 1.5 s cap
    // reduces fragment count for the measured QSV + external ASS path.
    let fragment_us = match (encoder, burn_in) {
        (HwEncoder::Qsv, Some(BurnInSubtitle::External { format: SubtitleFormat::Ass, .. })) => "1500000",
        _ => "1000000",
    };
    args.extend(["-frag_duration", fragment_us].map(OsString::from));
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
    stdout: tokio::io::Chain<std::io::Cursor<Vec<u8>>, ChildStdout>,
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

#[cfg(test)]
fn qsv_args(args: &[OsString], info: &MediaInfo, strategy: StreamStrategy) -> Option<Vec<OsString>> {
    qsv_args_with_decoder(args, info, strategy).map(|(gpu, _)| gpu)
}

// Do not commit the HTTP response until the accelerated pipeline emits media.
// A failed decoder may have emitted an MP4 header before exiting.
async fn read_prefix(reader: &mut (impl AsyncRead + Unpin)) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    loop {
        let size = reader.read_u32().await?;
        let mut kind = [0; 4];
        reader.read_exact(&mut kind).await?;
        bytes.extend_from_slice(&size.to_be_bytes());
        bytes.extend_from_slice(&kind);
        if &kind == b"mdat" && size > 8 {
            bytes.push(reader.read_u8().await?);
            return Ok(bytes);
        }
        if size < 8 || (size - 8) as usize > (1024 * 1024usize).saturating_sub(bytes.len()) {
            return Err(std::io::Error::other("unexpected MP4 prefix"));
        }
        let offset = bytes.len();
        bytes.resize(offset + (size - 8) as usize, 0);
        reader.read_exact(&mut bytes[offset..]).await?;
    }
}

const MAX_CAPTURED_STDERR_BYTES: usize = 4096;

struct PipeOpenError {
    io: std::io::Error,
    stderr: String,
    timed_out: bool,
}

impl std::fmt::Display for PipeOpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(first) = self.stderr.lines().map(str::trim).find(|l| !l.is_empty()) {
            write!(f, "{} ({first})", self.io)
        } else {
            write!(f, "{}", self.io)
        }
    }
}

async fn collect_and_drain_stderr(mut stderr: tokio::process::ChildStderr) -> String {
    let mut captured = Vec::new();
    let mut buf = [0u8; 1024];
    while let Ok(n) = stderr.read(&mut buf).await {
        if n == 0 {
            break;
        }
        if captured.len() < MAX_CAPTURED_STDERR_BYTES {
            let take = (MAX_CAPTURED_STDERR_BYTES - captured.len()).min(n);
            captured.extend_from_slice(&buf[..take]);
        }
    }
    String::from_utf8_lossy(&captured).into_owned()
}

async fn open_pipe(args: &[OsString], validate: bool)
    -> Result<(tokio::process::Child, ChildStdout, Vec<u8>), PipeOpenError>
{
    let mut child = Command::new("ffmpeg")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(if validate { Stdio::piped() } else { Stdio::null() })
        .kill_on_drop(true)
        .spawn()
        .map_err(|io| PipeOpenError {
            io,
            stderr: String::new(),
            timed_out: false,
        })?;
    let mut stdout = child.stdout.take().ok_or_else(|| PipeOpenError {
        io: std::io::Error::other("missing stdout"),
        stderr: String::new(),
        timed_out: false,
    })?;
    if !validate {
        return Ok((child, stdout, Vec::new()));
    }

    // Drain stderr concurrently so a long-running ffmpeg never blocks on a full pipe buffer.
    let stderr_task = child
        .stderr
        .take()
        .map(|stderr| tokio::spawn(collect_and_drain_stderr(stderr)));

    match tokio::time::timeout(std::time::Duration::from_secs(12), read_prefix(&mut stdout)).await {
        Ok(Ok(prefix)) => Ok((child, stdout, prefix)),
        Ok(Err(io)) => {
            if tokio::time::timeout(std::time::Duration::from_millis(500), child.wait())
                .await
                .is_err()
            {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
            let stderr = match stderr_task {
                Some(task) => tokio::time::timeout(std::time::Duration::from_millis(500), task)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default(),
                None => String::new(),
            };
            Err(PipeOpenError {
                io,
                stderr,
                timed_out: false,
            })
        }
        Err(elapsed) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let stderr = match stderr_task {
                Some(task) => tokio::time::timeout(std::time::Duration::from_millis(500), task)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default(),
                None => String::new(),
            };
            Err(PipeOpenError {
                io: std::io::Error::new(std::io::ErrorKind::TimedOut, elapsed),
                stderr,
                timed_out: true,
            })
        }
    }
}

mod jobs;

pub async fn stream_ffmpeg_pipe(
    path: &Path,
    method: &Method,
    strategy: StreamStrategy,
    encoder: HwEncoder,
    info: Option<&MediaInfo>,
    start_ms: Option<u64>,
    burn_in: Option<&BurnInSubtitle>,
    temp_sub: Option<TempSubtitleGuard>,
    audio_track: Option<usize>,
    session: Option<(&str, u64)>,
) -> Result<Response, StatusCode> {
    let strategy = cap_hdr_strategy(strategy, info);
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

    let mut job = jobs::register(session)?;
    let running = job.clone();
    tokio::select! {
        biased;
        _ = jobs::cancelled(&mut job) => Err(StatusCode::CONFLICT),
        result = start_pipe(path, strategy, encoder, info, start_ms, burn_in, temp_sub,
                            audio_track, mode_label, running) => result,
    }
}

async fn start_pipe(
    path: &Path,
    strategy: StreamStrategy,
    mut encoder: HwEncoder,
    info: Option<&MediaInfo>,
    start_ms: Option<u64>,
    burn_in: Option<&BurnInSubtitle>,
    temp_sub: Option<TempSubtitleGuard>,
    audio_track: Option<usize>,
    mode_label: &'static str,
    mut job: jobs::Job,
) -> Result<Response, StatusCode> {
    let permit = if matches!(strategy, StreamStrategy::Transcode { .. }) {
        let sem = Arc::clone(transcode_semaphore());
        Some(
            tokio::time::timeout(TRANSCODE_PERMIT_WAIT, sem.acquire_owned())
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
        )
    } else {
        None
    };

    let fragment_ms = std::env::var("WABOOCAST_FRAGMENT_MS").unwrap_or_default();
    let make_args = |codec| {
        let mut args = build_ffmpeg_args(path, strategy, codec, start_ms, burn_in, audio_track);
        apply_hdr_tonemap(&mut args, strategy, info);
        tune_fragments(&mut args, strategy, &fragment_ms);
        args
    };
    let mut args = make_args(encoder);
    let mut pipe = None;
    let mut full_qsv = false;
    static OPENCL_UNAVAILABLE: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    if info.and_then(|m| m.color_transfer.as_deref()) == Some("smpte2084")
        && !OPENCL_UNAVAILABLE.load(std::sync::atomic::Ordering::Relaxed)
    {
        if let Some(gpu) = pipeline::opencl_args(&args) {
            match open_pipe(&gpu, true).await {
                Ok(opened) => pipe = Some(opened),
                Err(err) => {
                    OPENCL_UNAVAILABLE.store(true, std::sync::atomic::Ordering::Relaxed);
                    eprintln!("OpenCL tone mapping unavailable, caching CPU fallback: {err}");
                }
            }
        }
    }
    if pipe.is_none() && matches!(strategy, StreamStrategy::Transcode { .. }) && encoder != HwEncoder::Libx264 {
        let mut pending_qsv_failure: Option<(qsv_cache::QsvDecodeKey, String)> = None;
        if encoder == HwEncoder::Qsv && burn_in.is_none() {
            if let Some((gpu, decoder)) =
                info.and_then(|m| qsv_args_with_decoder(&args, m, strategy))
            {
                let cache_key = info.and_then(qsv_cache::QsvDecodeKey::from_media_info);
                if let Some((key, reason)) = cache_key.as_ref().and_then(|key| {
                    qsv_cache::global()
                        .cached_failure_reason(key)
                        .map(|reason| (key, reason))
                }) {
                    eprintln!(
                        "Skipping QSV decode for {} ({}-bit) due to cached failure: {reason}",
                        key.codec, key.bit_depth
                    );
                } else {
                    match open_pipe(&gpu, true).await {
                        Ok(opened) => {
                            if let Some(key) = &cache_key {
                                qsv_cache::global().record_success(key);
                            }
                            pipe = Some(opened);
                            full_qsv = true;
                        }
                        Err(err) => {
                            if !err.timed_out {
                                if let (Some(key), Some(reason)) = (
                                    cache_key,
                                    qsv_cache::classify_qsv_decode_failure(&err.stderr, decoder),
                                ) {
                                    pending_qsv_failure = Some((key, reason));
                                }
                            }
                            eprintln!(
                                "QSV pipeline unavailable, retrying with software filters: {err}"
                            );
                        }
                    }
                }
            }
        }
        if pipe.is_none() {
            pipe = open_pipe(&args, true).await.inspect_err(|err| {
                eprintln!("{} unavailable, retrying with libx264: {err}", encoder.as_str());
            }).ok();
            // Only cache the QSV decode failure once CPU decode succeeds on the same input,
            // preventing corrupt/missing files or system-wide failures from poisoning the cache.
            if pipe.is_some() {
                if let Some((key, reason)) = pending_qsv_failure {
                    let ttl = qsv_cache::global().record_failure(key.clone(), reason.clone());
                    eprintln!(
                        "Cached QSV decode failure for {} ({}-bit) for {}s: {reason}",
                        key.codec,
                        key.bit_depth,
                        ttl.as_secs()
                    );
                }
            }
        }
        if pipe.is_none() {
            encoder = HwEncoder::Libx264;
            args = make_args(encoder);
        }
    }
    let (mut child, stdout, prefix) = match pipe {
        Some(pipe) => pipe,
        None => open_pipe(&args, false).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
    };
    // Supervise independently so a stalled HTTP reader cannot hold a cancelled slot.
    let (mut done, exit) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let status = tokio::select! {
            _ = jobs::cancelled(&mut job) => None,
            _ = done.closed() => None,
            status = child.wait() => Some(status),
        };
        if let Some(status) = status {
            let _ = done.send(status);
        } else {
            let _ = child.kill().await;
        }
        drop(temp_sub);
        drop(permit);
    });
    let stream = PipeStream {
        exit: Box::pin(async move {
            tokio::time::timeout(std::time::Duration::from_secs(5), exit)
                .await.map_err(std::io::Error::other)?.map_err(std::io::Error::other)?
        }),
        stdout: std::io::Cursor::new(prefix).chain(stdout),
        buf: None,
    };

    let mut resp = Response::new(Body::from_stream(stream));
    if full_qsv {
        resp.headers_mut().insert("x-waboocast-pipeline", HeaderValue::from_static("qsv"));
    }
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
            color_transfer: None,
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
    fn tv_fragment_calibration_is_bounded_and_transcode_only() {
        let mode = StreamStrategy::Transcode { max_height: None, copy_audio: true };
        let base = build_ffmpeg_args(Path::new("x.mp4"), mode, HwEncoder::Libx264, None, None, None);
        for (ms, seconds) in [("500", "0.5"), ("1000", "1"), ("1500", "1.5"), ("2000", "2")] {
            let mut args = base.clone();
            tune_fragments(&mut args, mode, ms);
            assert!(args.windows(2).any(|p| p[0] == "-frag_duration" && p[1] == OsString::from(format!("{ms}000"))));
            assert!(args.windows(2).any(|p| p[0] == "-force_key_frames" && p[1] == OsString::from(format!("expr:gte(t,n_forced*{seconds})"))));
        }
        let mut args = base.clone();
        tune_fragments(&mut args, mode, "10");
        tune_fragments(&mut args, StreamStrategy::Remux { copy_audio: true }, "500");
        assert_eq!(args, base);
    }

    #[test]
    fn qsv_downscale_only_for_supported_inputs() {
        let mut info = sample_media("mp4", Some("h264"), None, Some("yuv420p"), Some(1080), Some("aac"), true);
        let mode = StreamStrategy::Transcode { max_height: Some(720), copy_audio: true };
        let args = build_ffmpeg_args(Path::new("x.mp4"), mode, HwEncoder::Qsv, Some(1000), None, None);
        let gpu = qsv_args(&args, &info, mode).unwrap();
        assert!(gpu.iter().any(|a| a == "-xerror"));
        assert!(!args.iter().any(|a| a == "-xerror"));
        assert!(gpu.windows(2).any(|p| p == ["-frag_duration", "1000000"]));
        assert!(gpu.windows(2).any(|p| p == ["-vf", "vpp_qsv=w=1280:h=720:format=nv12"]));
        assert!(gpu.windows(2).any(|p| p == ["-ss", "1.000"]));
        info.video_pix_fmt = Some("yuv420p10le".into());
        assert!(qsv_args(&args, &info, mode).is_none());
    }

    #[test]
    fn qsv_supports_vp9_av1_and_no_resize_but_skips_hdr() {
        for (codec, expected_dec) in [("vp9", "vp9_qsv"), ("av1", "av1_qsv")] {
            let mut info = sample_media("webm", Some(codec), None, Some("yuv420p"), Some(1080), Some("opus"), false);
            let no_resize = StreamStrategy::Transcode { max_height: None, copy_audio: false };
            let args = build_ffmpeg_args(Path::new("x.webm"), no_resize, HwEncoder::Qsv, None, None, None);
            let gpu = qsv_args(&args, &info, no_resize).unwrap();
            assert!(gpu.windows(2).any(|p| p == ["-c:v", expected_dec]));
            assert!(!gpu.iter().any(|a| a == "-vf"));

            info.color_transfer = Some("smpte2084".into());
            assert!(qsv_args(&args, &info, no_resize).is_none());
        }
    }

    #[test]
    fn hdr_tonemap_places_filter_after_scale_and_before_subtitles() {
        let mut info = sample_media("matroska,webm", Some("hevc"), Some("Main 10"), Some("yuv420p10le"), Some(2160), Some("aac"), false);
        info.color_transfer = Some("smpte2084".into());

        let scaled = StreamStrategy::Transcode { max_height: Some(1080), copy_audio: true };
        let burn = BurnInSubtitle::External { path: PathBuf::from("sub.srt"), format: SubtitleFormat::Srt };
        let mut args = build_ffmpeg_args(Path::new("x.mkv"), scaled, HwEncoder::Qsv, None, Some(&burn), None);
        apply_hdr_tonemap(&mut args, scaled, Some(&info));
        let vf = args[args.iter().position(|a| a == "-vf").unwrap() + 1].to_string_lossy();
        assert!(vf.starts_with(&format!("scale=-2:1080,{HDR_TONEMAP_FILTER},subtitles=")));

        let unscaled = StreamStrategy::Transcode { max_height: None, copy_audio: true };
        let mut plain = build_ffmpeg_args(Path::new("x.mkv"), unscaled, HwEncoder::Qsv, None, None, None);
        apply_hdr_tonemap(&mut plain, unscaled, Some(&info));
        assert!(plain.windows(2).any(|p| p == ["-vf", HDR_TONEMAP_FILTER]));
    }

    #[test]
    fn cap_hdr_strategy_limits_unscaled_4k_hdr_to_1080p() {
        let mut hdr4k = sample_media("matroska,webm", Some("hevc"), Some("Main 10"), Some("yuv420p10le"), Some(2160), Some("aac"), false);
        hdr4k.color_transfer = Some("smpte2084".into());
        let unscaled = StreamStrategy::Transcode { max_height: None, copy_audio: true };
        assert_eq!(
            cap_hdr_strategy(unscaled, Some(&hdr4k)),
            StreamStrategy::Transcode { max_height: Some(1080), copy_audio: true }
        );
        let explicit = StreamStrategy::Transcode { max_height: Some(720), copy_audio: true };
        assert_eq!(cap_hdr_strategy(explicit, Some(&hdr4k)), explicit);

        hdr4k.color_transfer = None;
        assert_eq!(cap_hdr_strategy(unscaled, Some(&hdr4k)), unscaled);
    }

    #[test]
    fn parse_max_transcodes_bounds_env_values() {
        assert_eq!(parse_max_transcodes(None), DEFAULT_MAX_TRANSCODES);
        assert_eq!(parse_max_transcodes(Some("0")), DEFAULT_MAX_TRANSCODES);
        assert_eq!(parse_max_transcodes(Some("99")), DEFAULT_MAX_TRANSCODES);
        assert_eq!(parse_max_transcodes(Some("4")), 4);
    }

    #[test]
    fn auto_strategy_remuxes_compatible_video_with_incompatible_audio() {
        for (codec, audio) in [("h264", "dts"), ("hevc", "truehd"), ("h264", "flac")] {
            let info = sample_media("matroska,webm", Some(codec), None, Some("yuv420p"), Some(1080), Some(audio), false);
            assert_eq!(
                decide_strategy(Some(&info), &StreamQuery::default()),
                StreamStrategy::Remux { copy_audio: false }
            );
        }
    }

    #[tokio::test]
    async fn mp4_prefix_rejects_empty_or_truncated_media_and_replays_every_byte() {
        let data = b"\0\0\0\x0cftypabcd\0\0\0\x0bmdatxyz";
        let mut reader = &data[..];
        let mut prefix = read_prefix(&mut reader).await.unwrap();
        prefix.extend_from_slice(reader);
        assert_eq!(prefix, data);
        assert!(read_prefix(&mut &data[..20]).await.is_err());
        assert!(read_prefix(&mut &b"\x7f\0\0\0moov"[..]).await.is_err());
    }

    #[test]
    fn external_ass_is_rendered_at_output_size_on_the_original_timeline() {
        let sub = BurnInSubtitle::External {
            path: PathBuf::from("captions.ass"),
            format: SubtitleFormat::Ass,
        };
        for encoder in [HwEncoder::Libx264, HwEncoder::Qsv] {
            let args = build_ffmpeg_args(
                Path::new("source.mp4"),
                StreamStrategy::Transcode { max_height: Some(1080), copy_audio: true },
                encoder,
                Some(2500),
                Some(&sub),
                None,
            );
            assert!(args.windows(2).any(|p| p == [
                "-vf",
                "scale=-2:1080,setpts=PTS+2500/1000/TB,ass='captions.ass',setpts=PTS-2500/1000/TB",
            ]));
            let duration = if encoder == HwEncoder::Qsv { "1500000" } else { "1000000" };
            assert!(args.windows(2).any(|p| p == ["-frag_duration", duration]));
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
                r"scale=-2:720,subtitles='D\:/Movies/Test \[1\]/movie.mkv':si=2",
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
