package com.waboocast.tv

import androidx.media3.common.PlaybackException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class DecodeRecoveryTest {
    @Test
    fun conversionIsRequestedOncePerItemAndKeepsAudioSubtitlesAndPosition() {
        val recovery = DecodeRecovery()
        assertTrue(recovery.request(PlaybackException.ERROR_CODE_DECODING_FAILED, audioFailed = false))
        assertFalse(recovery.request(PlaybackException.ERROR_CODE_DECODING_FAILED, audioFailed = true))

        val burned = SubtitleSelection(true, SubtitleSource.Embedded("m", 3), burnIn = true)
        val url = ServerProtocol.mediaUrl("http://pc", "m", burned, 2, recovery.streamQuery)
        assertEquals(
            "http://pc/api/media/m?sub_track=3&burn_in=true&audio_track=2&mode=transcode&start_ms=61000",
            ServerProtocol.segmentUrl(url, 61_000L, ServerProtocol.convertedStream(url)),
        )

        recovery.reset()
        assertTrue(recovery.request(PlaybackException.ERROR_CODE_DECODER_INIT_FAILED, audioFailed = true))
        assertEquals("mode=transcode&audio_codec=aac", recovery.streamQuery)
    }

    @Test
    fun otherErrorsDoNotSpendTheAttempt() {
        val recovery = DecodeRecovery()
        for (code in listOf(
            PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED,
            PlaybackException.ERROR_CODE_DECODING_RESOURCES_RECLAIMED,
            PlaybackException.ERROR_CODE_AUDIO_TRACK_INIT_FAILED,
        )) assertFalse(recovery.request(code, audioFailed = false))
        assertTrue(recovery.request(PlaybackException.ERROR_CODE_DECODING_FORMAT_UNSUPPORTED, audioFailed = false))
    }
}
