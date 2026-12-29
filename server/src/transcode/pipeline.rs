use std::ffi::OsString;

use crate::media::MediaInfo;

use super::StreamStrategy;

pub(crate) const HDR_TONEMAP_FILTER: &str =
    "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p";

const HDR_DEFAULT_MAX_HEIGHT: u32 = 1080;

// CPU tone-mapping at 4K is too slow for real-time playback; cap unscaled >1080p HDR to 1080p.
pub(crate) fn cap_hdr_strategy(
    strategy: StreamStrategy,
    info: Option<&MediaInfo>,
) -> StreamStrategy {
    match strategy {
        StreamStrategy::Transcode {
            max_height: None,
            copy_audio,
        } if info.is_some_and(|m| m.is_hdr() && m.height.unwrap_or(0) > HDR_DEFAULT_MAX_HEIGHT) => {
            StreamStrategy::Transcode {
                max_height: Some(HDR_DEFAULT_MAX_HEIGHT),
                copy_audio,
            }
        }
        other => other,
    }
}

pub(crate) fn apply_hdr_tonemap(
    args: &mut Vec<OsString>,
    strategy: StreamStrategy,
    info: Option<&MediaInfo>,
) {
    if !matches!(strategy, StreamStrategy::Transcode { .. }) || !info.is_some_and(MediaInfo::is_hdr)
    {
        return;
    }
    if let Some(pos) = args.iter().position(|a| a == "-vf") {
        let existing = args[pos + 1].to_string_lossy();
        // Run tone-mapping after scale (fewer pixels) and before burn-in subtitles (SDR space).
        let updated = if let Some((first, rest)) = existing.split_once(',') {
            if first.starts_with("scale=") {
                format!("{first},{HDR_TONEMAP_FILTER},{rest}")
            } else {
                format!("{HDR_TONEMAP_FILTER},{existing}")
            }
        } else if existing.starts_with("scale=") {
            format!("{existing},{HDR_TONEMAP_FILTER}")
        } else {
            format!("{HDR_TONEMAP_FILTER},{existing}")
        };
        args[pos + 1] = updated.into();
    } else if let Some(pos) = args.iter().position(|a| a == "-c:a") {
        args.splice(
            pos..pos,
            [OsString::from("-vf"), OsString::from(HDR_TONEMAP_FILTER)],
        );
    }
}

// Only move tested 8-bit 4:2:0 SDR paths to QSV. Main10, HDR, and libass keep CPU filters.
pub(crate) fn qsv_args_with_decoder(
    args: &[OsString],
    info: &MediaInfo,
    strategy: StreamStrategy,
) -> Option<(Vec<OsString>, &'static str)> {
    let StreamStrategy::Transcode { max_height, .. } = strategy else {
        return None;
    };
    if info.is_hdr() || info.video_pix_fmt.as_deref() != Some("yuv420p") {
        return None;
    }
    let decoder = match info.video_codec.as_deref()? {
        "h264" => "h264_qsv",
        "hevc" => "hevc_qsv",
        "vp9" => "vp9_qsv",
        "av1" => "av1_qsv",
        _ => return None,
    };
    let mut gpu = args.to_vec();
    if let Some(h) = max_height {
        let height = info.height?;
        if height == 0 || h % 2 != 0 {
            return None;
        }
        let width = ((info.width? as f64 * h as f64 / height as f64 / 2.).round() as u32)
            .checked_mul(2)?;
        let filter = gpu.iter().position(|a| a == "-vf")? + 1;
        gpu[filter] = format!("vpp_qsv=w={width}:h={h}:format=nv12").into();
    } else if gpu.iter().any(|a| a == "-vf") {
        return None;
    }
    let input = gpu.iter().position(|a| a == "-i")?;
    // An unsupported decoder can otherwise emit audio-only fragments before
    // exiting. Abort this speculative route before committing the HTTP body.
    gpu.splice(
        input..input,
        [
            "-xerror",
            "-hwaccel",
            "qsv",
            "-hwaccel_output_format",
            "qsv",
            "-c:v",
            decoder,
        ]
        .map(OsString::from),
    );
    Some((gpu, decoder))
}

// Opt-in TV calibration. Stream copy cannot insert keyframes, so remux
// keeps its normal muxer settings. Never accept arbitrary FFmpeg expressions.
pub(crate) fn tune_fragments(args: &mut Vec<OsString>, strategy: StreamStrategy, value: &str) {
    if !matches!(strategy, StreamStrategy::Transcode { .. }) {
        return;
    }
    let seconds = match value {
        "500" => "0.5",
        "1000" => "1",
        "1500" => "1.5",
        "2000" => "2",
        _ => return,
    };
    if let Some(i) = args.iter().rposition(|a| a == "-frag_duration") {
        args[i + 1] = format!("{value}000").into();
        args.splice(
            i..i,
            [
                OsString::from("-force_key_frames"),
                format!("expr:gte(t,n_forced*{seconds})").into(),
            ],
        );
    }
}

pub(super) fn opencl_args(args: &[OsString]) -> Option<Vec<OsString>> {
    let pos = args.iter().position(|a| a == "-vf")? + 1;
    let filter = args.get(pos)?.to_str()?;
    if !filter.contains(HDR_TONEMAP_FILTER) {
        return None;
    }
    let mut gpu = args.to_vec();
    gpu[pos] = filter.replace(HDR_TONEMAP_FILTER,
        "format=p010le,hwupload,tonemap_opencl=tonemap=hable:format=nv12:p=bt709:t=bt709:m=bt709,hwdownload,format=nv12,format=yuv420p").into();
    gpu.splice(..0, ["-init_hw_device", "opencl=ocl", "-filter_hw_device", "ocl"].map(OsString::from));
    Some(gpu)
}

#[test]
fn opencl_keeps_scale_and_subtitles_and_cpu_fallback() {
    let filter = format!("scale=-2:1080,{HDR_TONEMAP_FILTER},subtitles=test.srt");
    let args = [OsString::from("-vf"), OsString::from(&filter)];
    let gpu = opencl_args(&args).unwrap();
    let updated = gpu.last().unwrap().to_str().unwrap();
    assert!(updated.starts_with("scale=-2:1080,format=p010le,hwupload,tonemap_opencl"));
    assert!(updated.ends_with(",subtitles=test.srt"));
    assert_eq!(args[1], OsString::from(filter));
}
