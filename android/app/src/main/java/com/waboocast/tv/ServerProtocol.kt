package com.waboocast.tv

import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject
import java.net.URI
import java.net.URISyntaxException
import kotlin.math.roundToInt

data class AudioTrackInfo(
    val index: Int,
    val codec: String,
    val language: String? = null,
    val title: String? = null,
    val channels: Int? = null,
) {
    fun displayLabel(position: Int): String {
        val parts = mutableListOf<String>()
        val lang = language?.trim()?.takeIf { it.isNotEmpty() && !it.equals("und", ignoreCase = true) }
        val cleanTitle = title?.trim()?.takeIf { it.isNotEmpty() }
        if (cleanTitle != null) {
            parts.add(cleanTitle)
        }
        if (lang != null && (cleanTitle == null || !cleanTitle.contains(lang, ignoreCase = true))) {
            parts.add(lang.uppercase())
        }
        if (parts.isEmpty()) {
            parts.add("Pista ${position + 1}")
        }
        val cleanCodec = codec.trim().takeIf { it.isNotEmpty() }?.uppercase()
        val ch = channels?.let { if (it >= 6) "5.1" else "${it}ch" }
        val detail = listOfNotNull(cleanCodec, ch).joinToString(" ")
        return if (detail.isNotEmpty()) "${position + 1}. ${parts.joinToString(" · ")} ($detail)"
        else "${position + 1}. ${parts.joinToString(" · ")}"
    }
}

data class SubtitleTrackInfo(
    val index: Int,
    val codec: String,
    val language: String? = null,
    val title: String? = null,
) {
    fun isAss(): Boolean {
        val c = codec.lowercase()
        return c == "ass" || c == "ssa"
    }

    fun displayLabel(position: Int): String {
        val parts = mutableListOf<String>()
        val cleanTitle = title?.trim()?.takeIf { it.isNotEmpty() }
        val lang = language?.trim()?.takeIf { it.isNotEmpty() && !it.equals("und", ignoreCase = true) }
        if (cleanTitle != null) parts.add(cleanTitle)
        if (lang != null && (cleanTitle == null || !cleanTitle.contains(lang, ignoreCase = true))) {
            parts.add(lang.uppercase())
        }
        if (parts.isEmpty()) parts.add("Subtítulo ${position + 1}")
        val cleanCodec = codec.trim().takeIf { it.isNotEmpty() }?.uppercase()
        return if (cleanCodec != null) "${parts.joinToString(" · ")} ($cleanCodec)"
        else parts.joinToString(" · ")
    }
}

data class ExternalSubtitleInfo(
    val id: String,
    val label: String,
    val format: String,
    val language: String? = null,
    val complexAss: Boolean = false,
    val entries: Int = 0,
    val sparse: Boolean = false,
)

data class ChapterInfo(
    val startMs: Long,
    val endMs: Long,
    val title: String? = null,
) {
    fun isSkippableIntro(): Boolean {
        val t = title?.trim()?.lowercase() ?: return false
        return Regex("""\b(intro|opening|op|op\s*\d+|recap|resumen)\b""")
            .containsMatchIn(t)
    }
}

sealed class SubtitleSource {
    data class Embedded(val mediaId: String, val trackIndex: Int) : SubtitleSource()
    data class External(val id: String) : SubtitleSource()
}

data class SubtitleSelection(
    val enabled: Boolean = false,
    val source: SubtitleSource? = null,
    val burnIn: Boolean = false,
    val ass: Boolean = false,
)

sealed class ServerEvent {
    data class QueueState(
        val currentId: String?,
        val currentName: String?,
        val mediaUrl: String?,
        val audioTracks: List<AudioTrackInfo> = emptyList(),
        val audioTrack: Int = 0,
        val subtitleTracks: List<SubtitleTrackInfo> = emptyList(),
        val chapters: List<ChapterInfo> = emptyList(),
        val durationMs: Long = 0L,
        val streamMode: String = "direct",
        val revision: Long = 0L,
    ) : ServerEvent()

    data class SubtitleState(val selection: SubtitleSelection) : ServerEvent()

    data class PlayUrl(val url: String) : ServerEvent()

    data object PlaybackPause : ServerEvent()

    data object PlaybackResume : ServerEvent()

    data object PlaybackToggle : ServerEvent()

    data class Seek(val positionMs: Long) : ServerEvent()

    data class SeekRelative(val deltaMs: Long) : ServerEvent()

    data class SetSpeed(val speed: Float) : ServerEvent()

    data class SetVolume(val volume: Int) : ServerEvent()

    data class SetAudioTrack(val trackIndex: Int) : ServerEvent()

    data class Error(val message: String) : ServerEvent()
}

object ServerProtocol {
    fun constrainedMemory(lowRam: Boolean, totalBytes: Long, heapBytes: Long): Boolean =
        lowRam || totalBytes in 1..(1280L shl 20) || heapBytes in 1..(128L shl 20)

    fun overlayOnlyChange(previous: String?, next: String?): Boolean =
        previous != next && (previous == null || previous.endsWith("#ass")) &&
            (next == null || next.endsWith("#ass"))

    fun forPlayback(selection: SubtitleSelection, serverAss: Boolean): SubtitleSelection =
        if (selection.enabled && selection.ass && selection.source != null)
            selection.copy(burnIn = serverAss)
        else selection

    fun prematureEnd(serverSeek: Boolean, durationMs: Long, positionMs: Long): Boolean =
        serverSeek && durationMs > 15_000L && positionMs < durationMs - 10_000L


    const val DEFAULT_PORT = 8080
    const val DISCOVERY_UDP_PORT = 45880
    const val DISCOVERY_REQUEST = "WABOOCAST_DISCOVER"
    const val DISCOVERY_RESPONSE_PREFIX = "WABOOCAST_SERVER:"

    private const val MIN_SPEED = 0.25f
    private const val MAX_SPEED = 4.0f

    fun parseDiscoveryResponse(payload: String, senderHost: String): String? {
        val trimmed = payload.trim()
        if (!trimmed.startsWith(DISCOVERY_RESPONSE_PREFIX)) return null
        val port = trimmed.removePrefix(DISCOVERY_RESPONSE_PREFIX).trim().toIntOrNull() ?: return null
        if (port !in 1..65535) return null
        val cleanHost = senderHost.trim().trimStart('/')
        if (cleanHost.isEmpty()) return null
        return normalizeServerUrl("http://$cleanHost:$port").getOrNull()
    }

    fun normalizeServerUrl(input: String): Result<String> {
        val trimmed = input.trim()
        if (trimmed.isEmpty()) {
            return Result.failure(IllegalArgumentException("Introduce la dirección del servidor"))
        }

        val withScheme = if (trimmed.contains("://")) trimmed else "http://$trimmed"
        val uri = try {
            URI(withScheme)
        } catch (_: URISyntaxException) {
            return Result.failure(IllegalArgumentException("Dirección de servidor no válida"))
        }

        val scheme = uri.scheme?.lowercase()
        if (scheme != "http" && scheme != "https") {
            return Result.failure(IllegalArgumentException("Solo se admiten URLs http:// o https://"))
        }

        val host = uri.host
        if (host.isNullOrBlank()) {
            return Result.failure(IllegalArgumentException("Dirección de servidor sin host válido"))
        }

        if (uri.rawUserInfo != null) return Result.failure(IllegalArgumentException("Usa una URL sin credenciales"))
        if (scheme == "http" && !localHttpHost(host)) {
            return Result.failure(IllegalArgumentException("Usa HTTPS fuera de la red local o Tailscale"))
        }
        val port = uri.port
        if (port != -1 && (port < 1 || port > 65535)) {
            return Result.failure(IllegalArgumentException("Puerto fuera de rango"))
        }

        val portSuffix = when {
            port != -1 -> ":$port"
            scheme == "http" -> ":$DEFAULT_PORT"
            else -> ""
        }
        return Result.success("$scheme://$host$portSuffix")
    }

    private fun localHttpHost(host: String): Boolean {
        val name = host.lowercase().removeSurrounding("[", "]")
        if (name == "localhost" || name == "::1" || name.endsWith(".local") || name.endsWith(".ts.net")) return true
        if (':' in name) return name.substringBefore(':').matches(Regex("f[cd][0-9a-f]{2}|fe[89ab][0-9a-f]"))
        if ('.' !in name) return name.firstOrNull()?.isLetter() == true
        val parts = name.split('.').map { it.toIntOrNull() ?: return false }
        if (parts.size != 4 || parts.any { it !in 0..255 }) return false
        return when (parts[0]) {
            10, 127 -> true
            100 -> parts[1] in 64..127
            172 -> parts[1] in 16..31
            192 -> parts[1] == 168
            169 -> parts[1] == 254
            else -> false
        }
    }

    fun isTailscaleUrl(url: String): Boolean {
        val host = try {
            URI(if (url.contains("://")) url else "http://$url").host
        } catch (_: URISyntaxException) {
            null
        } ?: return false
        val parts = host.split('.')
        if (parts.size != 4) return false
        val a = parts[0].toIntOrNull() ?: return false
        val b = parts[1].toIntOrNull() ?: return false
        val c = parts[2].toIntOrNull() ?: return false
        val d = parts[3].toIntOrNull() ?: return false
        return a == 100 && (b and 0xC0) == 64 && c in 0..255 && d in 0..255
    }

    fun toWebSocketUrl(httpBaseUrl: String): String {
        val clean = httpBaseUrl.trimEnd('/')
        val wsBase = when {
            clean.startsWith("https://", ignoreCase = true) -> "wss://" + clean.substring(8)
            clean.startsWith("http://", ignoreCase = true) -> "ws://" + clean.substring(7)
            else -> "ws://$clean"
        }
        return "$wsBase/ws?role=player&queue=current"
    }

    fun mediaUrl(
        httpBaseUrl: String,
        id: String,
        subtitle: SubtitleSelection? = null,
        audioTrack: Int = 0,
        recoveryQuery: String? = null,
    ): String {
        val base = "${httpBaseUrl.trimEnd('/')}/api/media/$id"
        val params = mutableListOf<String>()
        if (subtitle != null && subtitle.enabled && subtitle.burnIn) {
            when (val src = subtitle.source) {
                is SubtitleSource.Embedded -> {
                    if (src.mediaId == id && src.trackIndex >= 0) {
                        params.add("sub_track=${src.trackIndex}")
                        params.add("burn_in=true")
                    }
                }
                is SubtitleSource.External -> {
                    if (src.id.isNotBlank()) {
                        params.add("sub_id=${src.id}")
                        params.add("burn_in=true")
                    }
                }
                null -> {}
            }
        }
        if (audioTrack > 0) {
            params.add("audio_track=$audioTrack")
        }
        recoveryQuery?.let(params::add)
        return if (params.isEmpty()) base else "$base?${params.joinToString("&")}"
    }

    fun externalSubtitleUrl(httpBaseUrl: String, id: String): String {
        return "${httpBaseUrl.trimEnd('/')}/api/subtitles/$id"
    }

    fun embeddedSubtitleUrl(httpBaseUrl: String, mediaId: String, trackIndex: Int): String {
        return "${httpBaseUrl.trimEnd('/')}/api/media/$mediaId/subtitles/$trackIndex"
    }

    fun buildSubtitleSetJson(selection: SubtitleSelection): String {
        val obj = JSONObject()
            .put("type", "subtitle_set")
            .put("enabled", selection.enabled)
            .put("burn_in", selection.burnIn)
        when (val src = selection.source) {
            is SubtitleSource.Embedded -> {
                obj.put(
                    "source",
                    JSONObject()
                        .put("kind", "embedded")
                        .put("media_id", src.mediaId)
                        .put("track_index", src.trackIndex),
                )
            }
            is SubtitleSource.External -> {
                obj.put(
                    "source",
                    JSONObject()
                        .put("kind", "external")
                        .put("id", src.id),
                )
            }
            null -> obj.put("source", JSONObject.NULL)
        }
        return obj.toString()
    }

    fun reconnectDelayMs(attempt: Int): Long {
        return when {
            attempt <= 0 -> 250L
            attempt == 1 -> 500L
            attempt <= 5 -> 1_000L
            else -> 3_000L
        }
    }

    fun buildEndedMessage(id: String): String {
        return JSONObject()
            .put("type", "ended")
            .put("id", id)
            .toString()
    }

    fun buildPlaybackReportJson(
        playing: Boolean,
        buffering: Boolean,
        positionMs: Long,
        durationMs: Long,
        speed: Float,
        volume: Int,
        currentId: String?,
        audioTrack: Int = 0,
    ): String {
        val safeSpeed = if (speed.isFinite()) speed.coerceIn(MIN_SPEED, MAX_SPEED) else 1.0f
        return JSONObject()
            .put("type", "playback_report")
            .put("playing", playing)
            .put("buffering", buffering)
            .put("position_ms", positionMs.coerceAtLeast(0L))
            .put("duration_ms", durationMs.coerceAtLeast(0L))
            .put("speed", safeSpeed.toDouble())
            .put("volume", volume.coerceIn(0, 100))
            .put("current_id", currentId ?: JSONObject.NULL)
            .put("audio_track", audioTrack.coerceAtLeast(0))
            .toString()
    }

    fun buildQueueCommandJson(type: String, id: String? = null): String {
        val obj = JSONObject().put("type", type)
        if (id != null) {
            obj.put("id", id)
        }
        return obj.toString()
    }

    fun burnInStream(url: String): Boolean =
        url.substringAfter('?', "").split('&').contains("burn_in=true")

    /** True when the URL itself forces an FFmpeg stream, which seeks through start_ms. */
    fun convertedStream(url: String): Boolean =
        burnInStream(url) || url.contains("mode=remux") || url.contains("mode=transcode")

    fun remuxUrl(url: String): String {
        if (url.contains("mode=remux")) return url
        val sep = if ('?' in url) '&' else '?'
        return "$url${sep}mode=remux"
    }

    fun segmentUrl(url: String, positionMs: Long, serverSeek: Boolean = burnInStream(url)): String {
        if (positionMs <= 0L || !serverSeek) return url
        val base = url.substringBefore('#')
        val sep = if ('?' in base) '&' else '?'
        return "$base${sep}start_ms=$positionMs${url.substring(base.length)}"
    }

    fun clampSeekPosition(currentMs: Long, deltaMs: Long, durationMs: Long): Long {
        val base = currentMs.coerceAtLeast(0L)
        val target = if (deltaMs > 0L && base > Long.MAX_VALUE - deltaMs) {
            Long.MAX_VALUE
        } else {
            (base + deltaMs).coerceAtLeast(0L)
        }
        return if (durationMs > 0L) target.coerceAtMost(durationMs) else target
    }

    fun volumePercentToStreamIndex(percent: Int, maxStreamVolume: Int): Int {
        if (maxStreamVolume <= 0) return 0
        val clamped = percent.coerceIn(0, 100)
        return ((clamped * maxStreamVolume) / 100.0).roundToInt().coerceIn(0, maxStreamVolume)
    }

    fun streamIndexToVolumePercent(index: Int, maxStreamVolume: Int): Int {
        if (maxStreamVolume <= 0) return 0
        val clamped = index.coerceIn(0, maxStreamVolume)
        return ((clamped * 100.0) / maxStreamVolume).roundToInt().coerceIn(0, 100)
    }

    fun formatTimeMs(ms: Long): String {
        val totalSec = (ms.coerceAtLeast(0L)) / 1000L
        val hours = totalSec / 3600L
        val minutes = (totalSec % 3600L) / 60L
        val seconds = totalSec % 60L
        return if (hours > 0L) {
            "%d:%02d:%02d".format(hours, minutes, seconds)
        } else {
            "%02d:%02d".format(minutes, seconds)
        }
    }

    fun parseExternalSubtitles(json: String): List<ExternalSubtitleInfo> {
        val arr = try {
            JSONArray(json)
        } catch (_: JSONException) {
            return emptyList()
        }
        val out = mutableListOf<ExternalSubtitleInfo>()
        for (i in 0 until arr.length()) {
            val obj = arr.optJSONObject(i) ?: continue
            val id = obj.optString("id", "").trim()
            if (id.isEmpty()) continue
            val label = obj.optString("label", "").ifBlank { id }
            val format = obj.optString("format", "srt")
            val language = if (obj.isNull("language")) null else obj.optString("language", "").ifBlank { null }
            val complexAss = obj.optBoolean("complex_ass", false)
            out.add(ExternalSubtitleInfo(id, label, format, language, complexAss, obj.optInt("entries", 0), obj.optBoolean("sparse", false)))
        }
        return out
    }

    fun parseServerMessage(json: String, httpBaseUrl: String): ServerEvent? {
        val root = try {
            JSONObject(json)
        } catch (_: JSONException) {
            return null
        }

        return when (root.optString("type", "")) {
            "queue_state" -> parseQueueState(root.optJSONObject("queue") ?: return null, httpBaseUrl)
            "subtitle_state" -> parseSubtitleState(root.optJSONObject("subtitle") ?: return null)
            "play" -> parsePlayUrl(root.optString("url", ""), httpBaseUrl)
            "playback_pause" -> ServerEvent.PlaybackPause
            "playback_resume" -> ServerEvent.PlaybackResume
            "playback_toggle" -> ServerEvent.PlaybackToggle
            "seek" -> {
                val pos = try {
                    root.getLong("position_ms")
                } catch (_: JSONException) {
                    return null
                }
                if (pos < 0L) null else ServerEvent.Seek(pos)
            }
            "seek_relative" -> {
                val delta = try {
                    root.getLong("delta_ms")
                } catch (_: JSONException) {
                    return null
                }
                ServerEvent.SeekRelative(delta)
            }
            "set_speed" -> {
                val speed = try {
                    root.getDouble("speed").toFloat()
                } catch (_: JSONException) {
                    return null
                }
                if (!speed.isFinite() || speed < MIN_SPEED || speed > MAX_SPEED) {
                    null
                } else {
                    ServerEvent.SetSpeed(speed)
                }
            }
            "set_volume" -> {
                val volume = try {
                    root.getInt("volume")
                } catch (_: JSONException) {
                    return null
                }
                if (volume !in 0..100) null else ServerEvent.SetVolume(volume)
            }
            "set_audio_track" -> {
                val trackIndex = try {
                    root.getInt("track_index")
                } catch (_: JSONException) {
                    return null
                }
                if (trackIndex < 0) null else ServerEvent.SetAudioTrack(trackIndex)
            }
            "error" -> {
                val msg = root.optString("message", "").ifBlank { "Error del servidor" }
                ServerEvent.Error(msg)
            }
            else -> null
        }
    }

    private fun parseQueueState(queue: JSONObject, httpBaseUrl: String): ServerEvent.QueueState {
        val currentId = if (queue.isNull("current_id")) {
            null
        } else {
            queue.optString("current_id", "").ifBlank { null }
        }

        var currentName: String? = null
        var durationMs = 0L
        var streamMode = "direct"
        val revision = queue.optLong("revision", 0L)
        val audioTracks = mutableListOf<AudioTrackInfo>()
        val subtitleTracks = mutableListOf<SubtitleTrackInfo>()
        val chapters = mutableListOf<ChapterInfo>()
        if (currentId != null) {
            val items = queue.optJSONArray("items")
            if (items != null) {
                for (i in 0 until items.length()) {
                    val item = items.optJSONObject(i) ?: continue
                    if (item.optString("id", "") == currentId) {
                        currentName = item.optString("name", "").ifBlank { null }
                        streamMode = item.optString("stream_mode", "direct").ifBlank { "direct" }
                        val media = item.optJSONObject("media")
                        durationMs = media?.optLong("duration_ms", 0L) ?: 0L
                        val rawAudio = media?.optJSONArray("audio_tracks")
                        if (rawAudio != null) {
                            for (j in 0 until rawAudio.length()) {
                                val t = rawAudio.optJSONObject(j) ?: continue
                                audioTracks.add(
                                    AudioTrackInfo(
                                        index = t.optInt("index", j),
                                        codec = t.optString("codec", ""),
                                        language = if (t.isNull("language")) null else t.optString("language", "").ifBlank { null },
                                        title = if (t.isNull("title")) null else t.optString("title", "").ifBlank { null },
                                        channels = if (t.isNull("channels")) null else t.optInt("channels", 0).takeIf { it > 0 },
                                    ),
                                )
                            }
                        }
                        val rawSubs = media?.optJSONArray("subtitle_tracks")
                        if (rawSubs != null) {
                            for (j in 0 until rawSubs.length()) {
                                val t = rawSubs.optJSONObject(j) ?: continue
                                subtitleTracks.add(
                                    SubtitleTrackInfo(
                                        index = t.optInt("index", j),
                                        codec = t.optString("codec", ""),
                                        language = if (t.isNull("language")) null else t.optString("language", "").ifBlank { null },
                                        title = if (t.isNull("title")) null else t.optString("title", "").ifBlank { null },
                                    ),
                                )
                            }
                        }
                        val rawChapters = media?.optJSONArray("chapters")
                        if (rawChapters != null) {
                            for (j in 0 until rawChapters.length()) {
                                val c = rawChapters.optJSONObject(j) ?: continue
                                val startMs = c.optLong("start_ms", -1L)
                                if (startMs < 0L) continue
                                val endMs = c.optLong("end_ms", startMs).coerceAtLeast(startMs)
                                val title = if (c.isNull("title")) null else c.optString("title", "").ifBlank { null }
                                chapters.add(ChapterInfo(startMs, endMs, title))
                            }
                        }
                        break
                    }
                }
            }
        }

        val url = currentId?.let { mediaUrl(httpBaseUrl, it) }
        return ServerEvent.QueueState(
            currentId = currentId,
            currentName = currentName,
            mediaUrl = url,
            audioTracks = audioTracks,
            audioTrack = queue.optInt("audio_track", 0).coerceAtLeast(0),
            subtitleTracks = subtitleTracks,
            chapters = chapters,
            durationMs = durationMs,
            streamMode = streamMode,
            revision = revision,
        )
    }

    private fun parseSubtitleState(sub: JSONObject): ServerEvent.SubtitleState {
        val enabled = sub.optBoolean("enabled", false)
        val burnIn = sub.optBoolean("burn_in", false)
        val srcObj = if (sub.isNull("source")) null else sub.optJSONObject("source")
        val source = when (srcObj?.optString("kind", "")) {
            "embedded" -> {
                val mediaId = srcObj.optString("media_id", "").ifBlank { null }
                val trackIndex = srcObj.optInt("track_index", -1)
                if (mediaId != null && trackIndex >= 0) {
                    SubtitleSource.Embedded(mediaId, trackIndex)
                } else {
                    null
                }
            }
            "external" -> {
                val id = srcObj.optString("id", "").ifBlank { null }
                id?.let { SubtitleSource.External(it) }
            }
            else -> null
        }
        return ServerEvent.SubtitleState(
            SubtitleSelection(enabled = enabled, source = source, burnIn = burnIn, ass = sub.optBoolean("ass", false)),
        )
    }

    private fun parsePlayUrl(rawUrl: String, httpBaseUrl: String): ServerEvent.PlayUrl? {
        val trimmed = rawUrl.trim()
        if (trimmed.isEmpty()) return null

        val resolved = when {
            trimmed.startsWith("http://", ignoreCase = true) ||
                trimmed.startsWith("https://", ignoreCase = true) -> trimmed
            trimmed.startsWith("/") -> "${httpBaseUrl.trimEnd('/')}$trimmed"
            else -> "${httpBaseUrl.trimEnd('/')}/$trimmed"
        }
        return ServerEvent.PlayUrl(resolved)
    }
}

internal class PlaybackSession(private val id: String = java.util.UUID.randomUUID().toString()) {
    private var generation = 0L

    fun streamUrl(url: String, position: Long, converted: Boolean): String {
        if (!converted) return url
        val segment = ServerProtocol.segmentUrl(url, position, true)
        val base = segment.substringBefore('#')
        val sep = if ('?' in base) '&' else '?'
        return "$base${sep}session=$id&stream_gen=${++generation}${segment.substring(base.length)}"
    }
}

internal class SeekQueue {
    var target: Long? = null
        private set

    fun add(position: Long, delta: Long, duration: Long) {
        target = ServerProtocol.clampSeekPosition(target ?: position, delta, duration)
    }

    fun take(): Long? = target.also { target = null }
}
