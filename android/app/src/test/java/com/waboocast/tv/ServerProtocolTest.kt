package com.waboocast.tv

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ServerProtocolTest {
    @Test
    fun tvProofUsesUncompressedP256AndSignsTheServerChallenge() {
        val pair = java.security.KeyPairGenerator.getInstance("EC").apply {
            initialize(java.security.spec.ECGenParameterSpec("secp256r1"))
        }.generateKeyPair()
        val challenge = "ab".repeat(32)
        val proof = TvIdentity.proof(pair, challenge)
        fun bytes(field: String): ByteArray {
            val values = proof.getJSONArray(field)
            return ByteArray(values.length()) { values.getInt(it).toByte() }
        }
        assertTrue(pair.public.encoded.takeLast(65).toByteArray().contentEquals(bytes("key")))
        val verifier = java.security.Signature.getInstance("SHA256withECDSA")
        verifier.initVerify(pair.public)
        verifier.update("WabooCast-TV-v1:$challenge".toByteArray())
        assertTrue(verifier.verify(bytes("signature")))
    }

    @Test
    fun onlyConvertedMediaAdvancesGeneration() {
        val session = PlaybackSession("tv")
        assertEquals("a", session.streamUrl("a", 100, false))
        assertEquals("a?session=tv&stream_gen=1", session.streamUrl("a", 0, true))
        assertEquals("a?mode=remux&start_ms=100&session=tv&stream_gen=2#x",
            session.streamUrl("a?mode=remux#x", 100, true))
    }

    @Test
    fun rapidSeeksUsePendingTargetAndFlushOnce() {
        val queue = SeekQueue()
        queue.add(5000, 10000, 30000)
        queue.add(5100, 10000, 30000)
        queue.add(5200, -10000, 30000)
        assertEquals(15000L, queue.take())
        assertNull(queue.take())
    }

    @Test
    fun nonSeekableDirectFileNeedsExplicitRemuxForServerSeek() {
        val original = "http://host/api/media/episode?audio_track=1"
        val remux = ServerProtocol.remuxUrl(original)
        assertEquals("$original&mode=remux", ServerProtocol.remuxUrl(remux))
        assertEquals("$original&mode=remux&start_ms=12000", ServerProtocol.segmentUrl(remux, 12000, true))
    }

    @Test
    fun lowMemoryDoesNotDependOnVendorFlag() {
        assertTrue(ServerProtocol.constrainedMemory(false, 960L shl 20, 256L shl 20))
        assertTrue(!ServerProtocol.constrainedMemory(false, 4096L shl 20, 256L shl 20))
    }

    @Test
    fun localAssCanSwitchWithoutReloadingMedia3Sidecars() {
        assertTrue(ServerProtocol.overlayOnlyChange(null, "a#ass"))
        assertTrue(ServerProtocol.overlayOnlyChange("a#ass", "b#ass"))
        assertTrue(ServerProtocol.overlayOnlyChange("a#ass", null))
        assertTrue(!ServerProtocol.overlayOnlyChange("a#ass", "a#ass"))
        assertTrue(!ServerProtocol.overlayOnlyChange("a#ass", "b.srt"))
        assertTrue(!ServerProtocol.overlayOnlyChange("a.srt", "b#ass"))
    }

    @Test
    fun fallbackUsesServerForEmbeddedAndExternalAssOnly() {
        val embedded = SubtitleSelection(true, SubtitleSource.Embedded("episode", 4), ass = true)
        val external = embedded.copy(source = SubtitleSource.External("sub"))
        for (track in listOf(embedded, external)) {
            val safe = ServerProtocol.forPlayback(track, true)
            assertTrue(ServerProtocol.burnInStream(ServerProtocol.mediaUrl("http://host", "episode", safe)))
            assertEquals(track, ServerProtocol.forPlayback(safe, false))
            assertTrue(!ServerProtocol.forPlayback(track.copy(enabled = false), true).burnIn)
            assertTrue(!ServerProtocol.forPlayback(track.copy(ass = false), true).burnIn)
        }
    }

    @Test
    fun truncatedPipeMustNotAdvanceQueueEvenAtZero() {
        assertTrue(ServerProtocol.prematureEnd(true, 120000, 0))
        assertTrue(ServerProtocol.prematureEnd(true, 120000, 80000))
        assertTrue(!ServerProtocol.prematureEnd(true, 120000, 119000))
        assertTrue(!ServerProtocol.prematureEnd(false, 120000, 0))
    }

    @Test
    fun localAssPreservesAbsoluteStreamIndex() {
        val event = ServerProtocol.parseServerMessage(
            """{"type":"subtitle_state","subtitle":{"enabled":true,"ass":true,"burn_in":false,"source":{"kind":"embedded","media_id":"movie","track_index":4}}}""",
            "http://host"
        ) as ServerEvent.SubtitleState
        assertTrue(event.selection.ass)
        assertEquals(SubtitleSource.Embedded("movie", 4), event.selection.source)
        assertEquals("http://host/api/media/movie", ServerProtocol.mediaUrl("http://host", "movie", event.selection))
    }

    @Test
    fun seekOnBurnInUsesOriginalTimeline() {
        val direct = "http://host/api/media/1"
        val burn = "$direct?sub_track=2&burn_in=true&audio_track=1"
        assertEquals("$burn&start_ms=25100", ServerProtocol.segmentUrl(burn, 25100))
        assertEquals(burn, ServerProtocol.segmentUrl(burn, 0))
        assertEquals(
            "http://pc/api/subtitles/s1?start_ms=25100#ass",
            ServerProtocol.segmentUrl("http://pc/api/subtitles/s1#ass", 25100, true),
        )
        assertEquals(direct, ServerProtocol.segmentUrl(direct, 25100))
    }


    @Test
    fun normalizeServerUrl_acceptsHostPortAndStripsTrailingSlash() {
        assertEquals(
            "http://192.168.1.10:8080",
            ServerProtocol.normalizeServerUrl("192.168.1.10:8080").getOrThrow(),
        )
        assertEquals(
            "http://192.168.1.10:8080",
            ServerProtocol.normalizeServerUrl("  http://192.168.1.10:8080/  ").getOrThrow(),
        )
        assertEquals(
            "https://media.local:8443",
            ServerProtocol.normalizeServerUrl("https://media.local:8443/api").getOrThrow(),
        )
        assertEquals(
            "http://100.82.14.5:8080",
            ServerProtocol.normalizeServerUrl("100.82.14.5").getOrThrow(),
        )
        assertTrue(ServerProtocol.isTailscaleUrl("http://100.82.14.5:8080"))
        assertTrue(!ServerProtocol.isTailscaleUrl("http://192.168.1.10:8080"))
    }

    @Test
    fun normalizeServerUrl_rejectsEmptyInvalidOrNonHttpSchemes() {
        assertTrue(ServerProtocol.normalizeServerUrl("").isFailure)
        assertTrue(ServerProtocol.normalizeServerUrl("   ").isFailure)
        assertTrue(ServerProtocol.normalizeServerUrl("ftp://192.168.1.10:21").isFailure)
        assertTrue(ServerProtocol.normalizeServerUrl("http://").isFailure)
        assertTrue(ServerProtocol.normalizeServerUrl("http://example.org").isFailure)
        assertTrue(ServerProtocol.normalizeServerUrl("http://203.0.113.1").isFailure)
        assertTrue(ServerProtocol.normalizeServerUrl("https://example.org").isSuccess)
        assertTrue(ServerProtocol.normalizeServerUrl("http://tv.local").isSuccess)
        assertTrue(ServerProtocol.normalizeServerUrl("https://user@example.org").isFailure)
    }

    @Test
    fun toWebSocketUrl_convertsHttpAndHttpsSchemes() {
        assertEquals(
            "ws://192.168.1.10:8080/ws?role=player&queue=current",
            ServerProtocol.toWebSocketUrl("http://192.168.1.10:8080"),
        )
        assertEquals(
            "wss://192.168.1.10:8443/ws?role=player&queue=current",
            ServerProtocol.toWebSocketUrl("https://192.168.1.10:8443/"),
        )
    }

    @Test
    fun mediaUrl_buildsDirectPlayEndpoint() {
        assertEquals(
            "http://192.168.1.10:8080/api/media/abc-123",
            ServerProtocol.mediaUrl("http://192.168.1.10:8080/", "abc-123"),
        )
    }

    @Test
    fun parseServerMessage_parsesQueueStateWithCurrentItem() {
        val json = """
            {
              "type": "queue_state",
              "queue": {
                "items": [
                  {"id": "id-1", "name": "movie.mp4", "extension": "mp4", "size_bytes": 1024}
                ],
                "current_id": "id-1"
              }
            }
        """.trimIndent()

        val event = ServerProtocol.parseServerMessage(json, "http://192.168.1.10:8080")
        assertEquals(
            ServerEvent.QueueState(
                currentId = "id-1",
                currentName = "movie.mp4",
                mediaUrl = "http://192.168.1.10:8080/api/media/id-1",
            ),
            event,
        )
    }

    @Test
    fun parseServerMessage_parsesQueueStateWithNullCurrentId() {
        val json = """
            {
              "type": "queue_state",
              "queue": {
                "items": [],
                "current_id": null
              }
            }
        """.trimIndent()

        val event = ServerProtocol.parseServerMessage(json, "http://192.168.1.10:8080")
        assertEquals(
            ServerEvent.QueueState(currentId = null, currentName = null, mediaUrl = null),
            event,
        )
    }

    @Test
    fun parseServerMessage_resolvesAbsoluteAndRelativePlayUrls() {
        val base = "http://192.168.1.10:8080"
        assertEquals(
            ServerEvent.PlayUrl("http://192.168.1.10:8080/api/media/xyz"),
            ServerProtocol.parseServerMessage("""{"type":"play","url":"/api/media/xyz"}""", base),
        )
        assertEquals(
            ServerEvent.PlayUrl("http://10.0.0.5:9000/stream.mp4"),
            ServerProtocol.parseServerMessage("""{"type":"play","url":"http://10.0.0.5:9000/stream.mp4"}""", base),
        )
    }

    @Test
    fun parseServerMessage_handlesErrorUnknownAndMalformedJson() {
        val base = "http://192.168.1.10:8080"
        assertEquals(
            ServerEvent.Error("archivo no encontrado"),
            ServerProtocol.parseServerMessage("""{"type":"error","message":"archivo no encontrado"}""", base),
        )
        assertNull(ServerProtocol.parseServerMessage("""{"type":"ping"}""", base))
        assertNull(ServerProtocol.parseServerMessage("{not valid json", base))
    }

    @Test
    fun buildEndedMessage_serializesExpectedPayload() {
        val parsed = JSONObject(ServerProtocol.buildEndedMessage("item-42"))
        assertEquals("ended", parsed.getString("type"))
        assertEquals("item-42", parsed.getString("id"))
    }

    @Test
    fun parseServerMessage_parsesAllPlaybackCommandsAndRejectsInvalidValues() {
        val base = "http://192.168.1.10:8080"

        assertEquals(
            ServerEvent.PlaybackPause,
            ServerProtocol.parseServerMessage("""{"type":"playback_pause"}""", base),
        )
        assertEquals(
            ServerEvent.PlaybackResume,
            ServerProtocol.parseServerMessage("""{"type":"playback_resume"}""", base),
        )
        assertEquals(
            ServerEvent.PlaybackToggle,
            ServerProtocol.parseServerMessage("""{"type":"playback_toggle"}""", base),
        )
        assertEquals(
            ServerEvent.Seek(45_000L),
            ServerProtocol.parseServerMessage("""{"type":"seek","position_ms":45000}""", base),
        )
        assertNull(ServerProtocol.parseServerMessage("""{"type":"seek","position_ms":-1}""", base))
        assertEquals(
            ServerEvent.SeekRelative(3000L),
            ServerProtocol.parseServerMessage("""{"type":"seek_relative","delta_ms":3000}""", base),
        )
        assertEquals(
            ServerEvent.SeekRelative(-3000L),
            ServerProtocol.parseServerMessage("""{"type":"seek_relative","delta_ms":-3000}""", base),
        )
        assertEquals(
            ServerEvent.SetSpeed(2.0f),
            ServerProtocol.parseServerMessage("""{"type":"set_speed","speed":2.0}""", base),
        )
        assertNull(ServerProtocol.parseServerMessage("""{"type":"set_speed","speed":0.1}""", base))
        assertNull(ServerProtocol.parseServerMessage("""{"type":"set_speed","speed":5.0}""", base))
        assertEquals(
            ServerEvent.SetVolume(60),
            ServerProtocol.parseServerMessage("""{"type":"set_volume","volume":60}""", base),
        )
        assertNull(ServerProtocol.parseServerMessage("""{"type":"set_volume","volume":101}""", base))
        assertNull(ServerProtocol.parseServerMessage("""{"type":"set_volume","volume":-5}""", base))
        assertEquals(
            ServerEvent.SetAudioTrack(1),
            ServerProtocol.parseServerMessage("""{"type":"set_audio_track","track_index":1}""", base),
        )
        assertNull(ServerProtocol.parseServerMessage("""{"type":"set_audio_track","track_index":-1}""", base))
        assertEquals(
            "http://192.168.1.10:8080/api/media/abc?audio_track=2",
            ServerProtocol.mediaUrl(base, "abc", null, audioTrack = 2),
        )
    }

    @Test
    fun clampSeekPosition_clampsToBoundsAndHandlesUnknownDuration() {
        assertEquals(13_000L, ServerProtocol.clampSeekPosition(10_000L, 3_000L, 60_000L))
        assertEquals(7_000L, ServerProtocol.clampSeekPosition(10_000L, -3_000L, 60_000L))
        assertEquals(0L, ServerProtocol.clampSeekPosition(1_000L, -3_000L, 60_000L))
        assertEquals(60_000L, ServerProtocol.clampSeekPosition(59_000L, 3_000L, 60_000L))
        assertEquals(50_000L, ServerProtocol.clampSeekPosition(47_000L, 3_000L, 0L))
        assertEquals(0L, ServerProtocol.clampSeekPosition(1_000L, -5_000L, -1L))
    }

    @Test
    fun volumeConversion_mapsAndRoundTripsCleanly() {
        assertEquals(0, ServerProtocol.volumePercentToStreamIndex(0, 15))
        assertEquals(8, ServerProtocol.volumePercentToStreamIndex(50, 15))
        assertEquals(15, ServerProtocol.volumePercentToStreamIndex(100, 15))
        assertEquals(0, ServerProtocol.volumePercentToStreamIndex(50, 0))

        assertEquals(0, ServerProtocol.streamIndexToVolumePercent(0, 15))
        assertEquals(53, ServerProtocol.streamIndexToVolumePercent(8, 15))
        assertEquals(100, ServerProtocol.streamIndexToVolumePercent(15, 15))
        assertEquals(0, ServerProtocol.streamIndexToVolumePercent(5, 0))

        for (step in 0..15) {
            val pct = ServerProtocol.streamIndexToVolumePercent(step, 15)
            assertEquals(step, ServerProtocol.volumePercentToStreamIndex(pct, 15))
        }
    }

    @Test
    fun buildPlaybackReportJson_andQueueCommand_serializeExpectedFields() {
        val report = JSONObject(
            ServerProtocol.buildPlaybackReportJson(
                playing = true,
                buffering = false,
                positionMs = 33_000L,
                durationMs = 120_000L,
                speed = 2.0f,
                volume = 50,
                currentId = "item-1",
            ),
        )
        assertEquals("playback_report", report.getString("type"))
        assertEquals(true, report.getBoolean("playing"))
        assertEquals(false, report.getBoolean("buffering"))
        assertEquals(33_000L, report.getLong("position_ms"))
        assertEquals(120_000L, report.getLong("duration_ms"))
        assertEquals(2.0, report.getDouble("speed"), 0.001)
        assertEquals(50, report.getInt("volume"))
        assertEquals("item-1", report.getString("current_id"))

        val nullReport = JSONObject(
            ServerProtocol.buildPlaybackReportJson(
                playing = false,
                buffering = true,
                positionMs = -5L,
                durationMs = -1L,
                speed = 1.0f,
                volume = 120,
                currentId = null,
            ),
        )
        assertEquals(0L, nullReport.getLong("position_ms"))
        assertEquals(0L, nullReport.getLong("duration_ms"))
        assertEquals(100, nullReport.getInt("volume"))
        assertTrue(nullReport.isNull("current_id"))

        val nextCmd = JSONObject(ServerProtocol.buildQueueCommandJson("next"))
        assertEquals("next", nextCmd.getString("type"))
        assertTrue(!nextCmd.has("id"))

        val selectCmd = JSONObject(ServerProtocol.buildQueueCommandJson("select", "item-9"))
        assertEquals("select", selectCmd.getString("type"))
        assertEquals("item-9", selectCmd.getString("id"))
    }

    @Test
    fun parseQueueState_extractsAudioAndSubtitleTracks() {
        val payload = """
            {
              "type": "queue_state",
              "queue": { "audio_track": 1,
                "current_id": "v1",
                "items": [
                  {
                    "id": "v1",
                    "name": "Anime.mkv",
                    "media": {
                      "audio_tracks": [
                        {"index": 0, "codec": "aac", "language": "jpn", "title": "Original", "channels": 2},
                        {"index": 1, "codec": "ac3", "language": "spa", "title": null, "channels": 6}
                      ],
                      "subtitle_tracks": [
                        {"index": 0, "codec": "ass", "language": "spa", "title": "Español"}
                      ]
                    }
                  }
                ]
              }
            }
        """.trimIndent()
        val event = ServerProtocol.parseServerMessage(payload, "http://192.168.1.10:8080") as ServerEvent.QueueState
        assertEquals(1, event.audioTrack)
        assertEquals(2, event.audioTracks.size)
        assertEquals("1. Original · JPN (AAC 2ch)", event.audioTracks[0].displayLabel(0))
        assertEquals("2. SPA (AC3 5.1)", event.audioTracks[1].displayLabel(1))
        assertEquals(1, event.subtitleTracks.size)
        assertTrue(event.subtitleTracks[0].isAss())
        assertEquals("Español (ASS)", event.subtitleTracks[0].displayLabel(0))
    }

    @Test
    fun parseExternalSubtitles_andFormatTimeMs_workAsExpected() {
        val externals = ServerProtocol.parseExternalSubtitles(
            """[{"id":"s1","label":"Movie.es.srt","format":"srt","language":"es","complex_ass":false}]""",
        )
        assertEquals(1, externals.size)
        assertEquals("s1", externals[0].id)
        assertEquals("Movie.es.srt", externals[0].label)
        assertEquals("es", externals[0].language)
        assertEquals(false, externals[0].complexAss)

        assertEquals("00:00", ServerProtocol.formatTimeMs(0L))
        assertEquals("01:05", ServerProtocol.formatTimeMs(65_000L))
        assertEquals("1:02:03", ServerProtocol.formatTimeMs(3_723_000L))
    }

    @Test
    fun parseDiscoveryResponse_extractsValidServerUrlAndRejectsInvalidPayloads() {
        assertEquals(
            "http://192.168.1.42:8080",
            ServerProtocol.parseDiscoveryResponse("WABOOCAST_SERVER:8080\n", "192.168.1.42"),
        )
        assertEquals(
            "http://10.0.0.5:9090",
            ServerProtocol.parseDiscoveryResponse("WABOOCAST_SERVER:9090", "/10.0.0.5"),
        )
        assertNull(ServerProtocol.parseDiscoveryResponse("OTHER:8080", "192.168.1.42"))
        assertNull(ServerProtocol.parseDiscoveryResponse("WABOOCAST_SERVER:0", "192.168.1.42"))
        assertNull(ServerProtocol.parseDiscoveryResponse("WABOOCAST_SERVER:70000", "192.168.1.42"))
        assertNull(ServerProtocol.parseDiscoveryResponse("WABOOCAST_SERVER:8080", ""))
    }

    @Test
    fun subtitleState_andBuildSubtitleSet_roundTripEmbeddedExternalAndOff() {
        val base = "http://192.168.1.10:8080"

        val extJson = """
            {
              "type": "subtitle_state",
              "subtitle": {
                "enabled": true,
                "source": {"kind": "external", "id": "sub-99"},
                "burn_in": true
              }
            }
        """.trimIndent()
        val extSel = SubtitleSelection(
            enabled = true,
            source = SubtitleSource.External("sub-99"),
            burnIn = true,
        )
        assertEquals(ServerEvent.SubtitleState(extSel), ServerProtocol.parseServerMessage(extJson, base))

        val embJson = """
            {
              "type": "subtitle_state",
              "subtitle": {
                "enabled": true,
                "source": {"kind": "embedded", "media_id": "m-1", "track_index": 2},
                "burn_in": false
              }
            }
        """.trimIndent()
        val embSel = SubtitleSelection(
            enabled = true,
            source = SubtitleSource.Embedded("m-1", 2),
            burnIn = false,
        )
        assertEquals(ServerEvent.SubtitleState(embSel), ServerProtocol.parseServerMessage(embJson, base))

        val built = JSONObject(ServerProtocol.buildSubtitleSetJson(embSel))
        assertEquals("subtitle_set", built.getString("type"))
        assertEquals(true, built.getBoolean("enabled"))
        assertEquals(false, built.getBoolean("burn_in"))
        assertEquals("embedded", built.getJSONObject("source").getString("kind"))
        assertEquals("m-1", built.getJSONObject("source").getString("media_id"))
        assertEquals(2, built.getJSONObject("source").getInt("track_index"))

        assertEquals(
            "http://192.168.1.10:8080/api/media/m-1?sub_id=sub-99&burn_in=true",
            ServerProtocol.mediaUrl(base, "m-1", extSel),
        )
        assertEquals(
            "http://192.168.1.10:8080/api/media/m-1?sub_track=2&burn_in=true",
            ServerProtocol.mediaUrl(base, "m-1", embSel.copy(burnIn = true)),
        )
        assertEquals(
            "http://192.168.1.10:8080/api/media/other-id",
            ServerProtocol.mediaUrl(base, "other-id", embSel.copy(burnIn = true)),
        )
        assertEquals(
            "http://192.168.1.10:8080/api/media/m-1",
            ServerProtocol.mediaUrl(base, "m-1", embSel),
        )
    }

    @Test
    fun reconnectDelayMs_retriesWithinSameSecondThenCaps() {
        assertEquals(250L, ServerProtocol.reconnectDelayMs(0))
        assertEquals(500L, ServerProtocol.reconnectDelayMs(1))
        assertEquals(1_000L, ServerProtocol.reconnectDelayMs(2))
        assertEquals(1_000L, ServerProtocol.reconnectDelayMs(5))
        assertEquals(3_000L, ServerProtocol.reconnectDelayMs(6))
    }
}
