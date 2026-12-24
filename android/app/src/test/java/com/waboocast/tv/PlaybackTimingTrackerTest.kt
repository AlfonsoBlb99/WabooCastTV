package com.waboocast.tv

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class PlaybackTimingTrackerTest {
    @Test
    fun loadFormatsFirstFrameWithBurnInAndModeAndConsumesOnce() {
        val tracker = PlaybackTimingTracker()
        tracker.start(TimingKind.LOAD, TimingMode.DIRECT, burnIn = false, nowMs = 1_000L)

        assertEquals(
            "First frame in 340 ms, burnIn=false, mode=direct",
            tracker.completeFirstFrame(1_340L),
        )
        assertNull(tracker.completeFirstFrame(1_500L))
    }

    @Test
    fun seekSeparatesDirectAndFfmpegReloadLogs() {
        val tracker = PlaybackTimingTracker()
        tracker.start(TimingKind.SEEK, TimingMode.DIRECT, burnIn = false, nowMs = 2_000L)
        assertEquals(
            "Seek in 185 ms, burnIn=false, mode=direct",
            tracker.completeFirstFrame(2_185L),
        )

        tracker.start(TimingKind.SEEK, TimingMode.FFMPEG, burnIn = true, nowMs = 5_000L)
        assertEquals(
            "Seek in 620 ms, burnIn=true, mode=ffmpeg",
            tracker.completeFirstFrame(5_620L),
        )
    }

    @Test
    fun ignoresStaleFrameRenderedBeforeNewerSeekAndKeepsPendingActive() {
        val tracker = PlaybackTimingTracker()
        tracker.start(TimingKind.SEEK, TimingMode.DIRECT, burnIn = false, nowMs = 1_000L)
        // Newer seek replaces the pending measurement before the prior frame callback runs.
        tracker.start(TimingKind.SEEK, TimingMode.DIRECT, burnIn = false, nowMs = 1_080L)

        assertNull(tracker.completeFirstFrame(1_079L))
        assertEquals(
            "Seek in 240 ms, burnIn=false, mode=direct",
            tracker.completeFirstFrame(1_320L),
        )
    }

    @Test
    fun cancelDropsPendingMeasurement() {
        val tracker = PlaybackTimingTracker()
        tracker.start(TimingKind.LOAD, TimingMode.FFMPEG, burnIn = true, nowMs = 1_000L)
        tracker.cancel()

        assertNull(tracker.completeFirstFrame(1_400L))
    }

    @Test
    fun newOperationSupersedesPendingLoad() {
        val tracker = PlaybackTimingTracker()
        tracker.start(TimingKind.LOAD, TimingMode.DIRECT, burnIn = false, nowMs = 1_000L)
        tracker.start(TimingKind.SEEK, TimingMode.FFMPEG, burnIn = false, nowMs = 1_500L)

        assertEquals(
            "Seek in 300 ms, burnIn=false, mode=ffmpeg",
            tracker.completeFirstFrame(1_800L),
        )
    }
}
