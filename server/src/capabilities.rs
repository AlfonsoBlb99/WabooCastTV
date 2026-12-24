//! Video decoders declared by a player in the `X-WabooCast-Video-Caps` header.
//!
//! Comma-separated `codec:profile:level:max_width:max_height` entries, for example
//! `h264:high:42:1920:1088,hevc:main10:51:4096:2176`. Levels are `major * 10 + minor`.
//! Zero in a numeric field, or the profile `any`, means that the device does not declare it.

use axum::http::HeaderMap;

use crate::media::MediaInfo;
use crate::queue::{stream_mode, QueueSnapshot};
use crate::transcode::{decide_strategy, StreamModeParam, StreamQuery, StreamStrategy};

const HEADER_VIDEO_CAPS: &str = "x-waboocast-video-caps";
const MAX_DECODERS: usize = 64;
const DELIVERY_HEIGHTS: [u32; 8] = [2160, 1440, 1080, 720, 480, 360, 240, 144];

struct VideoDecoder {
    codec: String,
    profile_rank: u8,
    max_long: u32,
    max_short: u32,
    max_pixels: u64,
}

pub struct VideoCaps(Vec<VideoDecoder>);

/// A decoder for one profile also decodes the lower-ranked ones.
fn profile_rank(profile: &str) -> Option<u8> {
    Some(match profile {
        "baseline" => 0,
        "main" => 1,
        "high" => 2,
        "main10" => 3,
        "any" => u8::MAX,
        _ => return None,
    })
}

/// Largest frame allowed by a level. HEVC, VP9 and AV1 share the most permissive of their limits.
fn level_max_pixels(codec: &str, level: u32) -> u64 {
    if level == 0 {
        return u64::MAX;
    }
    if codec == "h264" {
        let macroblocks = match level {
            ..=10 => 99,
            11..=20 => 396,
            21 => 792,
            22..=30 => 1_620,
            31 => 3_600,
            32 => 5_120,
            33..=41 => 8_192,
            42 => 8_704,
            43..=50 => 22_080,
            51..=52 => 36_864,
            _ => 139_264,
        };
        return macroblocks * 256;
    }
    match level {
        ..=20 => 147_456,
        21 => 278_784,
        22..=30 => 665_856,
        31 => 1_065_024,
        32..=41 => 2_359_296,
        42..=53 => 8_912_896,
        _ => 35_651_584,
    }
}

fn parse_decoder(entry: &str) -> Option<VideoDecoder> {
    let mut fields = entry.trim().split(':');
    let codec = fields.next().filter(|c| matches!(*c, "h264" | "hevc" | "vp9" | "av1"))?;
    let profile_rank = profile_rank(fields.next()?)?;
    let level = fields.next()?.parse().ok()?;
    let mut size = || -> Option<u32> {
        let value = fields.next()?.parse().ok()?;
        Some(if value == 0 { u32::MAX } else { value })
    };
    let (width, height) = (size()?, size()?);
    Some(VideoDecoder {
        codec: codec.to_string(),
        profile_rank,
        max_long: width.max(height),
        max_short: width.min(height),
        max_pixels: level_max_pixels(codec, level),
    })
}

fn required_rank(codec: &str, info: &MediaInfo) -> u8 {
    let profile = info.video_profile.as_deref().unwrap_or("").to_ascii_lowercase();
    if codec == "h264" {
        return match profile.as_str() {
            "high" => 2,
            "main" => 1,
            _ => 0,
        };
    }
    let ten_bit = profile.contains("10")
        || info.video_pix_fmt.as_deref().is_some_and(|format| format.contains("10"));
    if ten_bit { 3 } else { 1 }
}

impl VideoCaps {
    /// `None` keeps the fixed compatibility rules, as for browsers and older TV clients.
    pub fn from_headers(headers: &HeaderMap) -> Option<Self> {
        let raw = headers.get(HEADER_VIDEO_CAPS)?.to_str().ok()?;
        let decoders: Vec<_> = raw.split(',').take(MAX_DECODERS).filter_map(parse_decoder).collect();
        (!decoders.is_empty()).then_some(Self(decoders))
    }

    // The resolution decides which level is needed: files often carry an inflated level tag.
    // shortcut: frame rate is ignored, probe avg_frame_rate if a TV drops frames in direct play.
    fn supports(&self, info: &MediaInfo) -> bool {
        let Some(codec) = info.video_codec.as_deref() else {
            return true;
        };
        let codec = match codec.to_ascii_lowercase() {
            codec if codec == "h265" => "hevc".to_string(),
            codec => codec,
        };
        let rank = required_rank(&codec, info);
        let (width, height) = (info.width.unwrap_or(0), info.height.unwrap_or(0));
        self.0.iter().any(|decoder| {
            decoder.codec == codec
                && decoder.profile_rank >= rank
                && width.max(height) <= decoder.max_long
                && width.min(height) <= decoder.max_short
                && u64::from(width) * u64::from(height) <= decoder.max_pixels
        })
    }

    /// Height that makes the H.264 conversion decodable, or `None` if the original size fits.
    fn conversion_height(&self, info: &MediaInfo) -> Option<u32> {
        let (width, height) = (info.width.filter(|w| *w > 0)?, info.height.filter(|h| *h > 0)?);
        let scale = self
            .0
            .iter()
            .filter(|decoder| decoder.codec == "h264")
            .map(|decoder| {
                let pixels = f64::from(width) * f64::from(height);
                (f64::from(decoder.max_long) / f64::from(width.max(height)))
                    .min(f64::from(decoder.max_short) / f64::from(width.min(height)))
                    .min((decoder.max_pixels as f64 / pixels).sqrt())
            })
            .reduce(f64::max)?;
        if scale >= 1.0 {
            return None;
        }
        let limit = f64::from(height) * scale;
        DELIVERY_HEIGHTS
            .into_iter()
            .find(|h| f64::from(*h) <= limit)
            .or(DELIVERY_HEIGHTS.last().copied())
    }

    /// Turns an automatic request that this player cannot decode into a conversion that it can.
    pub fn negotiate(&self, info: Option<&MediaInfo>, mut query: StreamQuery) -> StreamQuery {
        let Some(info) = info else {
            return query;
        };
        if query.mode == StreamModeParam::Auto && !self.supports(info) {
            query.mode = StreamModeParam::Transcode;
        }
        if matches!(decide_strategy(Some(info), &query), StreamStrategy::Transcode { .. }) {
            if let Some(limit) = self.conversion_height(info) {
                query.max_height = Some(query.max_height.map_or(limit, |h| h.min(limit)));
            }
        }
        query
    }

    /// The player needs the negotiated mode before it opens the stream, to seek correctly.
    pub fn apply_to_queue(&self, snapshot: &mut QueueSnapshot) {
        snapshot.items = snapshot
            .items
            .iter()
            .cloned()
            .map(|mut item| {
                let info = item.media.as_deref();
                item.stream_mode = stream_mode(info, &self.negotiate(info, StreamQuery::default()));
                item
            })
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::parse_ffprobe_json;

    const TV: &str = "h264:high:42:1920:1088,hevc:main:41:1920:1088";
    const TV_4K: &str = "h264:high:52:4096:2176,hevc:main10:51:4096:2176,vp9:any:0:0:0";

    fn caps(value: &str) -> Option<VideoCaps> {
        let mut headers = HeaderMap::new();
        headers.insert(HEADER_VIDEO_CAPS, value.parse().unwrap());
        VideoCaps::from_headers(&headers)
    }

    fn video(codec: &str, profile: &str, pix_fmt: &str, width: u32, height: u32) -> MediaInfo {
        parse_ffprobe_json(&format!(
            r#"{{"format":{{"format_name":"matroska,webm"}},"streams":[{{"codec_type":"video",
                "codec_name":"{codec}","profile":"{profile}","pix_fmt":"{pix_fmt}",
                "width":{width},"height":{height}}}]}}"#
        ))
        .unwrap()
    }

    fn negotiated(tv: &str, info: &MediaInfo) -> (&'static str, Option<u32>) {
        let query = caps(tv).unwrap().negotiate(Some(info), StreamQuery::default());
        (stream_mode(Some(info), &query), query.max_height)
    }

    #[test]
    fn direct_play_requires_codec_profile_size_and_level() {
        let direct = ("direct", None);
        let hevc = video("hevc", "Main", "yuv420p", 1920, 1080);
        let main10 = video("hevc", "Main 10", "yuv420p10le", 1920, 1080);
        let uhd = video("hevc", "Main", "yuv420p", 3840, 2160);
        let vp9 = video("vp9", "Profile 2", "yuv420p10le", 3840, 2160);
        let portrait = video("h264", "High", "yuv420p", 1080, 1920);

        assert_eq!(negotiated(TV, &hevc), direct);
        assert_eq!(negotiated(TV, &portrait), direct);
        assert_eq!(negotiated(TV, &main10), ("transcode", None));
        assert_eq!(negotiated(TV, &uhd), ("transcode", Some(1080)));
        assert_eq!(negotiated(TV, &vp9), ("transcode", Some(1080)));
        for info in [&hevc, &main10, &uhd, &vp9] {
            assert_eq!(negotiated(TV_4K, info), direct);
        }
        // The declared size allows 2160p, the declared level does not.
        assert_eq!(negotiated("h264:high:52:4096:2176,hevc:main:41:4096:2176", &uhd), ("transcode", None));
        assert_eq!(negotiated("h264:main:42:1920:1088", &portrait), ("transcode", None));
    }

    #[test]
    fn conversion_fits_the_h264_decoder_and_respects_explicit_requests() {
        let wide = video("av1", "Main", "yuv420p", 3840, 1600);
        assert_eq!(negotiated(TV, &wide), ("transcode", Some(720)));

        let uhd = video("h264", "High", "yuv420p", 3840, 2160);
        let tv = caps(TV).unwrap();
        let request = |mode, max_height| StreamQuery { mode, max_height, ..Default::default() };
        let forced = tv.negotiate(Some(&uhd), request(StreamModeParam::Transcode, Some(720)));
        assert_eq!(forced.max_height, Some(720));
        let direct = request(StreamModeParam::Direct, None);
        assert_eq!(tv.negotiate(Some(&uhd), direct.clone()), direct);
        assert_eq!(tv.negotiate(None, StreamQuery::default()), StreamQuery::default());
    }

    #[test]
    fn malformed_declarations_keep_the_fixed_rules() {
        for value in ["", "h264", "h264:high:x:1:1", "mpeg2:main:0:0:0", "h264:future:0:0:0"] {
            assert!(caps(value).is_none(), "{value}");
        }
        assert!(caps("broken,h264:high:42:1920:1088").is_some());
    }
}
