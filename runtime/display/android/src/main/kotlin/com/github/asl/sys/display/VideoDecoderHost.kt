package com.github.asl.sys.display

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import android.view.Surface
import com.github.asl.compat.jna.LibAndroid
import com.github.asl.foundation.QueuedWork
import kotlinx.coroutines.withContext

/**
 * Hardware-only Android [MediaCodec] asynchronous decoder host driven by a structured coroutine on
 * [QueuedWork.dispatcher] (the exact same [android.os.Looper] thread as [QueuedWork.handler] where
 * [MediaCodec.Callback] executes). Bitstream input is filled zero-copy into [MediaCodec]'s native
 * direct `ByteBuffer` via UniFFI 0.33.0 `&mut [u8]`; decoded frames land directly in Rust's NDK
 * `AImageReader` via [LibAndroid.nativeWindowToSurface].
 */
internal class VideoDecoderHost {

    private data class CodecBinding(
        val codec: NativeVideoCodec,
        val mimeType: String,
        val codecName: String,
        val cap: NativeVideoCodecCap,
        val videoCaps: MediaCodecInfo.VideoCapabilities,
    )

    private class DecoderEntry(
        val codec: MediaCodec,
        val surface: Surface,
        var generation: ULong = 1uL,
    )

    private val codecsById = HashMap<NativeVideoCodec, CodecBinding>()

    // Accessed exclusively on QueuedWork.dispatcher / QueuedWork.handler.
    private val decoders = HashMap<ULong, DecoderEntry>()

    fun discoverHardwareCodecs(): List<NativeVideoCodecCap> {
        codecsById.clear()
        val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
        for (info in list.codecInfos) {
            if (info.isEncoder || !isHardwareDecoder(info)) continue
            for (type in info.supportedTypes) {
                val codec = mimeToCodec(type) ?: continue
                if (codecsById.containsKey(codec)) continue
                val caps = runCatching { info.getCapabilitiesForType(type) }.getOrNull() ?: continue
                val videoCaps = caps.videoCapabilities ?: continue
                val maxW = videoCaps.supportedWidths.upper.coerceAtLeast(16).toUInt()
                val maxH = videoCaps.supportedHeights.upper.coerceAtLeast(16).toUInt()
                val supports10Bit = supportsTenBit(codec, caps)
                val supportsLowLatency = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
                    caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency)
                val cap = NativeVideoCodecCap(
                    codec = codec,
                    maxWidth = maxW,
                    maxHeight = maxH,
                    tenBitP010 = supports10Bit,
                    lowLatency = supportsLowLatency,
                )
                codecsById[codec] = CodecBinding(codec, type, info.name, cap, videoCaps)
            }
        }
        val discovered = codecsById.values.sortedBy { it.codec.ordinal }
        if (Log.isLoggable(TAG, Log.INFO)) {
            Log.i(
                TAG,
                "Hardware video decoders discovered (${discovered.size}): " +
                    discovered.joinToString {
                        "${it.mimeType}=${it.codecName}(${it.cap.maxWidth}x${it.cap.maxHeight})"
                    },
            )
        }
        return discovered.map { it.cap }
    }

    /**
     * Runs the decoder command loop serially on [QueuedWork.dispatcher] until [session] closes its
     * video command stream or the enclosing coroutine is cancelled.
     */
    suspend fun run(session: NativeDisplaySession) = withContext(QueuedWork.dispatcher) {
        try {
            while (true) {
                val cmd = session.nextVideoCommand() ?: break
                handleCommand(session, cmd)
            }
        } finally {
            session.videoHostClosed()
            releaseAllDecoders()
        }
    }

    private fun handleCommand(session: NativeDisplaySession, cmd: NativeVideoCommand) {
        when (cmd) {
            is NativeVideoCommand.Create -> {
                val error = runCatching {
                    val binding = codecsById[cmd.codec]
                        ?: error("No hardware decoder for codec=${cmd.codec}")
                    createDecoder(
                        session = session,
                        decoderId = cmd.decoderId,
                        binding = binding,
                        width = cmd.width,
                        height = cmd.height,
                        surfaceWindow = cmd.surfaceWindow,
                    )
                }.exceptionOrNull()?.let { err ->
                    "MediaCodec create(codec=${cmd.codec}) failed: ${err.message}"
                }
                session.videoCompleteCommand(cmd.requestId, error)
            }

            is NativeVideoCommand.FeedInput -> handleFeedInput(session, cmd)

            is NativeVideoCommand.ReleaseOutput -> handleReleaseOutput(session, cmd)

            is NativeVideoCommand.Flush -> {
                val error = runCatching {
                    val entry = decoders[cmd.decoderId] ?: return@runCatching
                    entry.generation = cmd.generation
                    entry.codec.flush()
                    // Async MediaCodec requires start() after flush() to resume callbacks.
                    entry.codec.start()
                }.exceptionOrNull()?.let { err ->
                    Log.w(TAG, "MediaCodec flush(${cmd.decoderId}) failed: ${err.message}")
                    err.message ?: "MediaCodec flush failed"
                }
                session.videoCompleteCommand(cmd.requestId, error)
            }

            is NativeVideoCommand.Destroy -> {
                destroyDecoder(cmd.decoderId)
                session.videoCompleteCommand(cmd.requestId, null)
            }
        }
    }

    private fun handleFeedInput(session: NativeDisplaySession, cmd: NativeVideoCommand.FeedInput) {
        val entry = decoders[cmd.decoderId]
        if (entry == null || entry.generation != cmd.generation) {
            session.videoOnFeedInputFailed(cmd.decoderId, cmd.generation, cmd.mcIndex)
            return
        }
        try {
            val dst = entry.codec.getInputBuffer(cmd.mcIndex)
            if (dst == null) {
                session.videoOnFeedInputFailed(cmd.decoderId, cmd.generation, cmd.mcIndex)
                return
            }
            dst.clear()
            val meta = session.videoFillInputBuffer(
                cmd.decoderId,
                cmd.mcIndex,
                dst,
            )
            if (meta == null) {
                session.videoOnFeedInputFailed(cmd.decoderId, cmd.generation, cmd.mcIndex)
                return
            }
            entry.codec.queueInputBuffer(
                cmd.mcIndex,
                0,
                meta.size,
                meta.ptsUs,
                meta.flags,
            )
        } catch (t: Throwable) {
            Log.w(
                TAG,
                "queueInputBuffer(${cmd.decoderId}, idx=${cmd.mcIndex}) failed: ${t.message}",
            )
            session.videoOnFeedInputFailed(cmd.decoderId, cmd.generation, cmd.mcIndex)
            session.videoOnError(
                cmd.decoderId,
                cmd.generation,
                t.message ?: "queueInputBuffer failed",
            )
        }
    }

    private fun handleReleaseOutput(
        session: NativeDisplaySession,
        cmd: NativeVideoCommand.ReleaseOutput,
    ) {
        val entry = decoders[cmd.decoderId]
        if (entry == null || entry.generation != cmd.generation) {
            session.videoOnReleaseOutputFailed(cmd.decoderId, cmd.generation, cmd.mcIndex)
            return
        }
        try {
            entry.codec.releaseOutputBuffer(cmd.mcIndex, cmd.render)
        } catch (t: Throwable) {
            Log.w(
                TAG,
                "releaseOutputBuffer(${cmd.decoderId}, idx=${cmd.mcIndex}) failed: ${t.message}",
            )
            session.videoOnReleaseOutputFailed(cmd.decoderId, cmd.generation, cmd.mcIndex)
        }
    }

    private fun destroyDecoder(decoderId: ULong) {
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
    }

    private fun releaseAllDecoders() {
        val ids = decoders.keys.toList()
        for (id in ids) {
            destroyDecoder(id)
        }
    }

    private fun createDecoder(
        session: NativeDisplaySession,
        decoderId: ULong,
        binding: CodecBinding,
        width: Int,
        height: Int,
        surfaceWindow: ULong,
    ) {
        val surface = LibAndroid.nativeWindowToSurface(surfaceWindow)
        var codec: MediaCodec? = null
        try {
            val callback = createCallback(session, decoderId)
            codec = configureWithFallback(binding, width, height, surface, callback)
            decoders[decoderId] = DecoderEntry(codec = codec, surface = surface, generation = 1uL)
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

    private fun buildTunedFormat(binding: CodecBinding, width: Int, height: Int): MediaFormat {
        val format = MediaFormat.createVideoFormat(binding.mimeType, width, height)
        format.setInteger(MediaFormat.KEY_PRIORITY, 0)
        val operatingRate = if (binding.videoCaps.isSizeSupported(width, height)) {
            try {
                binding.videoCaps.getSupportedFrameRatesFor(width, height).upper.toInt()
            } catch (e: IllegalArgumentException) {
                Log.w(
                    TAG,
                    "getSupportedFrameRatesFor(${binding.codecName}, ${width}x$height) failed: " +
                        "${e.message}",
                )
                MAX_TUNED_OPERATING_RATE
            }
        } else {
            MAX_TUNED_OPERATING_RATE
        }.coerceIn(MIN_TUNED_OPERATING_RATE, MAX_TUNED_OPERATING_RATE)
        format.setInteger(MediaFormat.KEY_OPERATING_RATE, operatingRate)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
            binding.cap.lowLatency &&
            (binding.codec == NativeVideoCodec.VP8 || binding.codec == NativeVideoCodec.VP9)
        ) {
            format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
        }
        return format
    }

    private fun configureWithFallback(
        binding: CodecBinding,
        width: Int,
        height: Int,
        surface: Surface,
        callback: MediaCodec.Callback,
    ): MediaCodec {
        val tunedFormat = buildTunedFormat(binding, width, height)
        val codec = MediaCodec.createByCodecName(binding.codecName)
        try {
            codec.setCallback(callback, QueuedWork.handler)
            codec.configure(tunedFormat, surface, null, 0)
            return codec
        } catch (e: IllegalArgumentException) {
            Log.w(
                TAG,
                "Tuned MediaCodec configure(${binding.codecName}, ${width}x$height) rejected, " +
                    "retrying plain format: ${e.message}",
            )
        } catch (e: MediaCodec.CodecException) {
            Log.w(
                TAG,
                "Tuned MediaCodec configure(${binding.codecName}, ${width}x$height) failed, " +
                    "retrying plain format: ${e.diagnosticInfo}",
            )
        } catch (t: Throwable) {
            try {
                codec.release()
            } catch (_: Throwable) {
            }
            throw t
        }
        try {
            codec.release()
        } catch (_: Throwable) {
        }
        val fallbackCodec = MediaCodec.createByCodecName(binding.codecName)
        try {
            fallbackCodec.setCallback(callback, QueuedWork.handler)
            val plainFormat = MediaFormat.createVideoFormat(binding.mimeType, width, height)
            fallbackCodec.configure(plainFormat, surface, null, 0)
            return fallbackCodec
        } catch (t: Throwable) {
            try {
                fallbackCodec.release()
            } catch (_: Throwable) {
            }
            throw t
        }
    }

    private fun createCallback(
        session: NativeDisplaySession,
        decoderId: ULong,
    ): MediaCodec.Callback = object : MediaCodec.Callback() {
        override fun onInputBufferAvailable(mc: MediaCodec, index: Int) {
            val current = decoders[decoderId] ?: return
            if (current.codec !== mc) return
            session.videoOnInputAvailable(decoderId, current.generation, index)
        }

        override fun onOutputBufferAvailable(
            mc: MediaCodec,
            index: Int,
            info: MediaCodec.BufferInfo,
        ) {
            val current = decoders[decoderId] ?: return
            if (current.codec !== mc) return
            session.videoOnOutputAvailable(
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
            session.videoOnError(decoderId, current.generation, e.diagnosticInfo)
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
            session.videoOnFormatChanged(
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
    }

    companion object {
        private const val TAG = "AslVideo"

        private const val MIN_TUNED_OPERATING_RATE = 30
        private const val MAX_TUNED_OPERATING_RATE = 60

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
            return info.isHardwareAccelerated && !info.isSoftwareOnly
        }

        private fun mimeToCodec(mime: String): NativeVideoCodec? = when (mime.lowercase()) {
            MediaFormat.MIMETYPE_VIDEO_AVC -> NativeVideoCodec.H264
            MediaFormat.MIMETYPE_VIDEO_HEVC -> NativeVideoCodec.HEVC
            MediaFormat.MIMETYPE_VIDEO_VP8 -> NativeVideoCodec.VP8
            MediaFormat.MIMETYPE_VIDEO_VP9 -> NativeVideoCodec.VP9
            MediaFormat.MIMETYPE_VIDEO_AV1 -> NativeVideoCodec.AV1
            else -> null
        }

        private fun supportsTenBit(
            codec: NativeVideoCodec,
            caps: MediaCodecInfo.CodecCapabilities,
        ): Boolean {
            val profiles = caps.profileLevels ?: return false
            return when (codec) {
                NativeVideoCodec.HEVC -> profiles.any {
                    it.profile == MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10 ||
                        it.profile == MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10HDR10
                }

                NativeVideoCodec.VP9 -> profiles.any {
                    it.profile == MediaCodecInfo.CodecProfileLevel.VP9Profile2 ||
                        it.profile == MediaCodecInfo.CodecProfileLevel.VP9Profile2HDR
                }

                NativeVideoCodec.AV1 -> profiles.any {
                    it.profile == MediaCodecInfo.CodecProfileLevel.AV1ProfileMain10
                }

                else -> false
            }
        }
    }
}
