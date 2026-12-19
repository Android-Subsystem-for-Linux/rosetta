package com.github.asl.sys.codec

import android.media.MediaFormat
import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.TradeKey
import com.github.asl.process.TradeLaunchPolicy
import com.github.asl.sys.codec.bindings.NativeVideoCodec
import kotlin.time.Duration.Companion.seconds
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class CodecDiscoveryTest {
    @Test
    fun filtersSoftwareCodecNames() {
        assertTrue(VideoDecoderHost.isSoftwareCodecName("OMX.google.h264.encoder"))
        assertTrue(VideoDecoderHost.isSoftwareCodecName("c2.android.avc.decoder"))
        assertTrue(VideoDecoderHost.isSoftwareCodecName("OMX.vendor.sw.hevc.decoder"))
        assertTrue(VideoDecoderHost.isSoftwareCodecName("c2.ffmpeg.h264.decoder"))

        assertFalse(VideoDecoderHost.isSoftwareCodecName("c2.qti.avc.encoder"))
        assertFalse(VideoDecoderHost.isSoftwareCodecName("c2.exynos.hevc.decoder"))
        assertFalse(VideoDecoderHost.isSoftwareCodecName("OMX.qcom.video.encoder.avc"))
    }

    @Test
    fun mapsDecoderAndEncoderMimesStrictly() {
        assertEquals(
            NativeVideoCodec.H264,
            VideoDecoderHost.mimeToDecoderCodec(MediaFormat.MIMETYPE_VIDEO_AVC),
        )
        assertEquals(
            NativeVideoCodec.HEVC,
            VideoDecoderHost.mimeToDecoderCodec(MediaFormat.MIMETYPE_VIDEO_HEVC),
        )
        assertEquals(
            NativeVideoCodec.VP8,
            VideoDecoderHost.mimeToDecoderCodec(MediaFormat.MIMETYPE_VIDEO_VP8),
        )
        assertEquals(
            NativeVideoCodec.VP9,
            VideoDecoderHost.mimeToDecoderCodec(MediaFormat.MIMETYPE_VIDEO_VP9),
        )
        assertEquals(
            NativeVideoCodec.AV1,
            VideoDecoderHost.mimeToDecoderCodec(MediaFormat.MIMETYPE_VIDEO_AV1),
        )
        assertNull(VideoDecoderHost.mimeToDecoderCodec("video/mpeg2"))

        // Encoder surface supports H.264 and HEVC only.
        assertEquals(
            NativeVideoCodec.H264,
            VideoDecoderHost.mimeToEncoderCodec(MediaFormat.MIMETYPE_VIDEO_AVC),
        )
        assertEquals(
            NativeVideoCodec.HEVC,
            VideoDecoderHost.mimeToEncoderCodec(MediaFormat.MIMETYPE_VIDEO_HEVC),
        )
        assertNull(VideoDecoderHost.mimeToEncoderCodec(MediaFormat.MIMETYPE_VIDEO_VP8))
        assertNull(VideoDecoderHost.mimeToEncoderCodec(MediaFormat.MIMETYPE_VIDEO_VP9))
        assertNull(VideoDecoderHost.mimeToEncoderCodec(MediaFormat.MIMETYPE_VIDEO_AV1))
    }

    @Test
    fun normalizesEncoderCapabilitiesSafely() {
        val cap = VideoDecoderHost.buildEncoderCap(
            codec = NativeVideoCodec.H264,
            codecName = "c2.qti.avc.encoder",
            minWidth = 0,
            maxWidth = 8,
            minHeight = 4,
            maxHeight = 1080,
            widthAlignment = 1,
            heightAlignment = 16,
            maxBitrate = 1000,
            maxFps = 0,
            cbrSupported = false,
            vbrSupported = false,
            lowLatency = true,
        )
        assertEquals(16u, cap.minWidth)
        assertEquals(16u, cap.maxWidth)
        assertEquals(16u, cap.minHeight)
        assertEquals(1080u, cap.maxHeight)
        assertEquals(2u, cap.widthAlignment)
        assertEquals(16u, cap.heightAlignment)
        assertEquals(64_000u, cap.maxBitrate)
        assertEquals(1u, cap.maxFps)
        assertFalse(cap.cbrSupported)
        assertTrue(cap.vbrSupported)
        assertTrue(cap.lowLatency)
    }

    @Test
    fun declaresOnDemandSharedSingletonPolicyWithIdleTimeout() {
        val factory = CodecTrade.Factory()
        assertEquals(TradeKey("codec"), factory.key)
        assertEquals(
            TradeLaunchPolicy.SharedSingleton(EmptyArgument, idleTimeout = 60.seconds),
            factory.launchPolicy,
        )
    }
}
