package com.github.rosetta.sys.display

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import android.view.Surface
import com.github.rosetta.worker.QueuedWork
import com.sun.jna.JNIEnv
import com.sun.jna.Library
import com.sun.jna.NativeLibrary
import com.sun.jna.Pointer
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

/**
 * Hardware-only Android [MediaCodec] asynchronous decoder host driven by [QueuedWork.handler]
 * (API 26–37 unified async path). Bitstream input is filled zero-copy into [MediaCodec]'s
 * native direct `ByteBuffer` via UniFFI 0.33.0 `&mut [u8]`; decoded frames land directly in
 * Rust's NDK `AImageReader` via [ANativeWindow_toSurface].
 */
internal class VideoDecoderHost : VideoCallbacks {

    private data class CodecBinding(
        val codecId: UInt,
        val mimeType: String,
        val codecName: String,
        val cap: NativeVideoCodecCap,
    )

    private class DecoderEntry(
        val codec: MediaCodec,
        val surface: Surface,
        var generation: ULong = 1uL,
    )

    private val sessionRef = AtomicReference<NativeDisplaySession?>(null)
    private val codecsById = HashMap<UInt, CodecBinding>()

    // Accessed exclusively on QueuedWork.handler.
    private val decoders = HashMap<ULong, DecoderEntry>()

    fun discoverHardwareCodecs(): List<NativeVideoCodecCap> {
        codecsById.clear()
        val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
        for (info in list.codecInfos) {
            if (info.isEncoder || !isHardwareDecoder(info)) continue
            for (type in info.supportedTypes) {
                val codecId = mimeToCodecId(type) ?: continue
                if (codecsById.containsKey(codecId)) continue
                val caps = runCatching { info.getCapabilitiesForType(type) }.getOrNull() ?: continue
                val videoCaps = caps.videoCapabilities ?: continue
                val maxW = videoCaps.supportedWidths.upper.coerceAtLeast(16).toUInt()
                val maxH = videoCaps.supportedHeights.upper.coerceAtLeast(16).toUInt()
                var flags = 0u
                if (supportsTenBit(codecId, caps)) {
                    flags = flags or FLAG_10BIT_P010
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
                    caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency)
                ) {
                    flags = flags or FLAG_LOW_LATENCY
                }
                val cap = NativeVideoCodecCap(
                    codecId = codecId,
                    maxWidth = maxW,
                    maxHeight = maxH,
                    flags = flags,
                )
                codecsById[codecId] = CodecBinding(codecId, type, info.name, cap)
            }
        }
        val discovered = codecsById.values.sortedBy { it.codecId }.map { it.cap }
        Log.i(
            TAG,
            "Hardware video decoders discovered (${discovered.size}): " +
                codecsById.values.sortedBy { it.codecId }
                    .joinToString {
                        "${it.mimeType}=${it.codecName}(${it.cap.maxWidth}x${it.cap.maxHeight})"
                    },
        )
        return discovered
    }

    fun attachSession(session: NativeDisplaySession) {
        sessionRef.set(session)
    }

    override fun onCreateDecoder(
        decoderId: ULong,
        codecId: UInt,
        width: Int,
        height: Int,
        surfaceWindow: ULong,
    ) {
        val binding = codecsById[codecId]
            ?: throw DisplayException.Failed("No hardware decoder for codecId=$codecId")
        val latch = CountDownLatch(1)
        val failure = AtomicReference<Throwable?>(null)
        QueuedWork.handler.post {
            try {
                createOnHandler(decoderId, binding, width, height, surfaceWindow)
            } catch (t: Throwable) {
                failure.set(t)
            } finally {
                latch.countDown()
            }
        }
        if (!latch.await(5, TimeUnit.SECONDS)) {
            throw DisplayException.Failed(
                "Timed out creating hardware MediaCodec ${binding.codecName}",
            )
        }
        failure.get()?.let { err ->
            throw DisplayException.Failed(
                "MediaCodec create(${binding.codecName}) failed: ${err.message}",
            )
        }
    }

    override fun onFeedInput(decoderId: ULong, generation: ULong, mcIndex: Int) {
        QueuedWork.handler.post {
            val entry = decoders[decoderId] ?: return@post
            if (entry.generation != generation) return@post
            val session = sessionRef.get() ?: return@post
            try {
                val dst = entry.codec.getInputBuffer(mcIndex) ?: return@post
                dst.clear()
                val meta = session.videoFillInputBuffer(decoderId, mcIndex, dst) ?: return@post
                entry.codec.queueInputBuffer(mcIndex, 0, meta.size, meta.ptsUs, meta.flags)
            } catch (t: Throwable) {
                Log.w(TAG, "queueInputBuffer($decoderId, idx=$mcIndex) failed: ${t.message}")
                session.videoOnError(decoderId, generation, t.message ?: "queueInputBuffer failed")
            }
        }
    }

    override fun onReleaseOutput(
        decoderId: ULong,
        generation: ULong,
        mcIndex: Int,
        render: Boolean,
    ) {
        QueuedWork.handler.post {
            val entry = decoders[decoderId] ?: return@post
            if (entry.generation != generation) return@post
            try {
                entry.codec.releaseOutputBuffer(mcIndex, render)
            } catch (t: Throwable) {
                Log.w(TAG, "releaseOutputBuffer($decoderId, idx=$mcIndex) failed: ${t.message}")
            }
        }
    }

    override fun onFlushDecoder(decoderId: ULong, generation: ULong) {
        val latch = CountDownLatch(1)
        QueuedWork.handler.post {
            try {
                val entry = decoders[decoderId] ?: return@post
                entry.generation = generation
                entry.codec.flush()
                // Async MediaCodec requires start() after flush() to resume input/output callbacks.
                entry.codec.start()
            } catch (t: Throwable) {
                Log.w(TAG, "MediaCodec flush($decoderId) failed: ${t.message}")
            } finally {
                latch.countDown()
            }
        }
        latch.await(2, TimeUnit.SECONDS)
    }

    override fun onDestroyDecoder(decoderId: ULong) {
        val latch = CountDownLatch(1)
        QueuedWork.handler.post {
            try {
                decoders.remove(decoderId)?.let { entry ->
                    try {
                        entry.codec.stop()
                    } catch (_: Throwable) {
                    }
                    try {
                        entry.codec.release()
                    } catch (_: Throwable) {
                    }
                    entry.surface.release()
                }
            } finally {
                latch.countDown()
            }
        }
        latch.await(5, TimeUnit.SECONDS)
    }

    private fun createOnHandler(
        decoderId: ULong,
        binding: CodecBinding,
        width: Int,
        height: Int,
        surfaceWindow: ULong,
    ) {
        val surface = surfaceFromNativeWindow(surfaceWindow)
        var codec: MediaCodec? = null
        try {
            codec = MediaCodec.createByCodecName(binding.codecName)
            val entry = DecoderEntry(codec = codec, surface = surface, generation = 1uL)
            codec.setCallback(
                object : MediaCodec.Callback() {
                    override fun onInputBufferAvailable(mc: MediaCodec, index: Int) {
                        val current = decoders[decoderId] ?: return
                        if (current.codec !== mc) return
                        sessionRef.get()?.videoOnInputAvailable(
                            decoderId,
                            current.generation,
                            index,
                        )
                    }

                    override fun onOutputBufferAvailable(
                        mc: MediaCodec,
                        index: Int,
                        info: MediaCodec.BufferInfo,
                    ) {
                        val current = decoders[decoderId] ?: return
                        if (current.codec !== mc) return
                        sessionRef.get()?.videoOnOutputAvailable(
                            decoderId,
                            current.generation,
                            index,
                            info.size,
                            info.presentationTimeUs,
                            info.flags,
                        )
                    }

                    override fun onError(mc: MediaCodec, e: MediaCodec.CodecException) {
                        val current = decoders[decoderId] ?: return
                        if (current.codec !== mc) return
                        sessionRef.get()?.videoOnError(
                            decoderId,
                            current.generation,
                            e.diagnosticInfo,
                        )
                    }

                    override fun onOutputFormatChanged(mc: MediaCodec, format: MediaFormat) {
                        val current = decoders[decoderId] ?: return
                        if (current.codec !== mc) return
                        val w = intOrZero(format, MediaFormat.KEY_WIDTH)
                        val h = intOrZero(format, MediaFormat.KEY_HEIGHT)
                        val cropLeft = intOrZero(format, "crop-left")
                        val cropTop = intOrZero(format, "crop-top")
                        val cropRight = intOrZero(format, "crop-right")
                        val cropBottom = intOrZero(format, "crop-bottom")
                        val cropW = if (cropRight >= cropLeft && cropRight > 0) {
                            cropRight - cropLeft + 1
                        } else {
                            w
                        }
                        val cropH = if (cropBottom >= cropTop && cropBottom > 0) {
                            cropBottom - cropTop + 1
                        } else {
                            h
                        }
                        sessionRef.get()?.videoOnFormatChanged(
                            decoderId,
                            current.generation,
                            w,
                            h,
                            cropLeft,
                            cropTop,
                            cropW,
                            cropH,
                            intOrZero(format, MediaFormat.KEY_COLOR_STANDARD),
                            intOrZero(format, MediaFormat.KEY_COLOR_TRANSFER),
                            intOrZero(format, MediaFormat.KEY_COLOR_RANGE),
                        )
                    }
                },
                QueuedWork.handler,
            )

            val format = MediaFormat.createVideoFormat(binding.mimeType, width, height)
            codec.configure(format, surface, null, 0)
            decoders[decoderId] = entry
            codec.start()
        } catch (t: Throwable) {
            decoders.remove(decoderId)
            try {
                codec?.release()
            } catch (_: Throwable) {
            }
            surface.release()
            throw t
        }
    }

    companion object {
        private const val TAG = "RosettaVideo"

        private const val CODEC_H264 = 1u
        private const val CODEC_HEVC = 2u
        private const val CODEC_VP8 = 3u
        private const val CODEC_VP9 = 4u
        private const val CODEC_AV1 = 5u

        private const val FLAG_10BIT_P010 = 1u shl 0
        private const val FLAG_LOW_LATENCY = 1u shl 1

        private val toSurface by lazy {
            NativeLibrary
                .getInstance("android", mapOf(Library.OPTION_ALLOW_OBJECTS to true))
                .getFunction("ANativeWindow_toSurface")
        }

        private fun surfaceFromNativeWindow(nativeWindow: ULong): Surface {
            val result = toSurface.invoke(
                Surface::class.java,
                arrayOf(JNIEnv.CURRENT, Pointer(nativeWindow.toLong())),
            ) as? Surface
            return checkNotNull(result) {
                "ANativeWindow_toSurface returned null for $nativeWindow"
            }
        }

        private fun intOrZero(format: MediaFormat, key: String): Int =
            if (format.containsKey(key)) format.getInteger(key) else 0

        private fun isHardwareDecoder(info: MediaCodecInfo): Boolean {
            val lower = info.name.lowercase()
            if (lower.startsWith("omx.google.") ||
                lower.startsWith("c2.android.") ||
                lower.contains(".sw.") ||
                lower.contains("ffmpeg")
            ) {
                return false
            }
            return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                info.isHardwareAccelerated && !info.isSoftwareOnly
            } else {
                true
            }
        }

        private fun mimeToCodecId(mime: String): UInt? = when (mime.lowercase()) {
            MediaFormat.MIMETYPE_VIDEO_AVC -> CODEC_H264
            MediaFormat.MIMETYPE_VIDEO_HEVC -> CODEC_HEVC
            MediaFormat.MIMETYPE_VIDEO_VP8 -> CODEC_VP8
            MediaFormat.MIMETYPE_VIDEO_VP9 -> CODEC_VP9
            "video/av01" -> CODEC_AV1
            else -> null
        }

        private fun supportsTenBit(
            codecId: UInt,
            caps: MediaCodecInfo.CodecCapabilities,
        ): Boolean {
            val profiles = caps.profileLevels ?: return false
            return when (codecId) {
                CODEC_HEVC -> profiles.any {
                    it.profile == MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10 ||
                        (
                            Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q &&
                                it.profile ==
                                MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10HDR10
                            )
                }

                CODEC_VP9 -> profiles.any {
                    it.profile == MediaCodecInfo.CodecProfileLevel.VP9Profile2 ||
                        it.profile == MediaCodecInfo.CodecProfileLevel.VP9Profile2HDR
                }

                CODEC_AV1 -> Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && profiles.any {
                    it.profile == MediaCodecInfo.CodecProfileLevel.AV1ProfileMain10
                }

                else -> false
            }
        }
    }
}
