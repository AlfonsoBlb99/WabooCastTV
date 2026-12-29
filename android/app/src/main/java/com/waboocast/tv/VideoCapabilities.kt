package com.waboocast.tv

import android.media.MediaCodecInfo.CodecCapabilities
import android.media.MediaCodecInfo.CodecProfileLevel
import android.media.MediaCodecList
import android.util.Log

/** Declares the video decoders of this device. The server documents the format in capabilities.rs. */
object VideoCapabilities {
    const val HEADER = "X-WabooCast-Video-Caps"

    private val CODECS = mapOf(
        "video/avc" to "h264",
        "video/hevc" to "hevc",
        "video/x-vnd.on2.vp9" to "vp9",
        "video/av01" to "av1",
    )
    private val AVC_LEVELS = intArrayOf(10, 10, 11, 12, 13, 20, 21, 22, 30, 31, 32, 40, 41, 42, 50, 51, 52, 60, 61, 62)
    private val HEVC_LEVELS = intArrayOf(10, 20, 21, 30, 31, 40, 41, 50, 51, 52, 60, 61, 62)
    private val VP9_LEVELS = intArrayOf(10, 11, 20, 21, 30, 31, 40, 41, 50, 51, 52, 60, 61, 62)

    /** Null when the device cannot be queried, so the server keeps its fixed rules. */
    val declared: String? by lazy {
        try {
            query().takeIf { it.isNotEmpty() }
        } catch (e: RuntimeException) {
            Log.w("WabooCaps", "No se pudieron consultar los decodificadores", e)
            null
        }
    }

    private fun query(): String = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
        .filterNot { it.isEncoder }
        .flatMap { info ->
            info.supportedTypes.flatMap { type ->
                val codec = CODECS[type.lowercase()] ?: return@flatMap emptyList()
                val caps = info.getCapabilitiesForType(type)
                // ExoPlayer does not use these decoders for unprotected video.
                if (caps.isFeatureRequired(CodecCapabilities.FEATURE_SecurePlayback) ||
                    caps.isFeatureRequired(CodecCapabilities.FEATURE_TunneledPlayback)
                ) return@flatMap emptyList()
                val size = caps.videoCapabilities
                entries(
                    codec,
                    caps.profileLevels.map { it.profile to it.level },
                    size?.supportedWidths?.upper ?: 0,
                    size?.supportedHeights?.upper ?: 0,
                )
            }
        }
        .distinct()
        .joinToString(",")

    internal fun entries(codec: String, profileLevels: List<Pair<Int, Int>>, width: Int, height: Int): List<String> {
        if (profileLevels.isEmpty()) return listOf("$codec:any:0:$width:$height")
        return profileLevels
            .mapNotNull { (profile, level) -> profileName(codec, profile)?.let { it to levelNumber(codec, level) } }
            .groupBy({ it.first }, { it.second })
            .map { (profile, levels) ->
                val level = if (0 in levels) 0 else levels.max()
                "$codec:$profile:$level:$width:$height"
            }
    }

    private fun profileName(codec: String, profile: Int): String? = when (codec) {
        "h264" -> when (profile) {
            CodecProfileLevel.AVCProfileBaseline, CodecProfileLevel.AVCProfileConstrainedBaseline -> "baseline"
            CodecProfileLevel.AVCProfileMain -> "main"
            CodecProfileLevel.AVCProfileHigh, CodecProfileLevel.AVCProfileConstrainedHigh -> "high"
            else -> null
        }
        "hevc" -> when (profile) {
            CodecProfileLevel.HEVCProfileMain -> "main"
            CodecProfileLevel.HEVCProfileMain10,
            CodecProfileLevel.HEVCProfileMain10HDR10,
            CodecProfileLevel.HEVCProfileMain10HDR10Plus -> "main10"
            else -> null
        }
        "vp9" -> when (profile) {
            CodecProfileLevel.VP9Profile0 -> "main"
            CodecProfileLevel.VP9Profile2,
            CodecProfileLevel.VP9Profile2HDR,
            CodecProfileLevel.VP9Profile2HDR10Plus -> "main10"
            else -> null
        }
        else -> when (profile) {
            CodecProfileLevel.AV1ProfileMain8 -> "main"
            CodecProfileLevel.AV1ProfileMain10,
            CodecProfileLevel.AV1ProfileMain10HDR10,
            CodecProfileLevel.AV1ProfileMain10HDR10Plus -> "main10"
            else -> null
        }
    }

    /** Android declares each level as one bit. Unknown levels become 0, which means no limit. */
    private fun levelNumber(codec: String, level: Int): Int {
        if (level <= 0) return 0
        val bit = Integer.numberOfTrailingZeros(Integer.highestOneBit(level))
        return when (codec) {
            "h264" -> AVC_LEVELS.getOrElse(bit) { 0 }
            // Each HEVC level has a Main tier bit followed by a High tier bit.
            "hevc" -> HEVC_LEVELS.getOrElse(bit / 2) { 0 }
            "vp9" -> VP9_LEVELS.getOrElse(bit) { 0 }
            else -> 20 + 10 * (bit / 4) + bit % 4
        }
    }
}
