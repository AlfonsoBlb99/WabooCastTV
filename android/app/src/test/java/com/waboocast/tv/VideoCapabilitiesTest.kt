package com.waboocast.tv

import android.media.MediaCodecInfo.CodecProfileLevel as Level
import org.junit.Assert.assertEquals
import org.junit.Test

class VideoCapabilitiesTest {
    @Test
    fun declaresTheHighestLevelOfEachProfile() {
        assertEquals(
            listOf("h264:baseline:41:1920:1088", "h264:high:42:1920:1088"),
            VideoCapabilities.entries(
                "h264",
                listOf(
                    Level.AVCProfileBaseline to Level.AVCLevel41,
                    Level.AVCProfileHigh to Level.AVCLevel4,
                    Level.AVCProfileHigh to Level.AVCLevel42,
                    Level.AVCProfileHigh422 to Level.AVCLevel52,
                ),
                1920, 1088,
            ),
        )
        assertEquals(
            listOf("hevc:main:41:4096:2176", "hevc:main10:51:4096:2176"),
            VideoCapabilities.entries(
                "hevc",
                listOf(
                    Level.HEVCProfileMain to Level.HEVCMainTierLevel41,
                    Level.HEVCProfileMain10 to Level.HEVCMainTierLevel5,
                    Level.HEVCProfileMain10HDR10 to Level.HEVCHighTierLevel51,
                ),
                4096, 2176,
            ),
        )
    }

    @Test
    fun convertsVp9AndAv1LevelsAndKeepsUndeclaredProfilesOpen() {
        assertEquals(
            listOf("vp9:main10:51:0:0"),
            VideoCapabilities.entries("vp9", listOf(Level.VP9Profile2HDR to Level.VP9Level51), 0, 0),
        )
        assertEquals(
            listOf("av1:main:53:0:0"),
            VideoCapabilities.entries("av1", listOf(Level.AV1ProfileMain8 to Level.AV1Level53), 0, 0),
        )
        assertEquals(listOf("vp9:any:0:0:0"), VideoCapabilities.entries("vp9", emptyList(), 0, 0))
    }
}
