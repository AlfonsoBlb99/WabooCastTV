package com.waboocast.tv

enum class TimingKind {
    LOAD,
    SEEK,
}

enum class TimingMode(val wireName: String) {
    DIRECT("direct"),
    FFMPEG("ffmpeg"),
}

/**
 * Tracks one in-flight playback timing measurement (initial/reload load or seek)
 * and formats privacy-safe WabooTiming log lines without URLs, IDs, or titles.
 */
class PlaybackTimingTracker {
    private data class Pending(
        val kind: TimingKind,
        val mode: TimingMode,
        val burnIn: Boolean,
        val startedAtMs: Long,
    )

    private var pending: Pending? = null

    fun start(kind: TimingKind, mode: TimingMode, burnIn: Boolean, nowMs: Long) {
        pending = Pending(
            kind = kind,
            mode = mode,
            burnIn = burnIn,
            startedAtMs = nowMs,
        )
    }

    fun cancel() {
        pending = null
    }

    fun completeFirstFrame(renderTimeMs: Long): String? {
        val current = pending ?: return null
        if (renderTimeMs < current.startedAtMs) {
            return null
        }
        pending = null
        val elapsedMs = renderTimeMs - current.startedAtMs
        val prefix = when (current.kind) {
            TimingKind.LOAD -> "First frame"
            TimingKind.SEEK -> "Seek"
        }
        return "$prefix in $elapsedMs ms, burnIn=${current.burnIn}, mode=${current.mode.wireName}"
    }

    companion object {
        const val TAG = "WabooTiming"
    }
}
