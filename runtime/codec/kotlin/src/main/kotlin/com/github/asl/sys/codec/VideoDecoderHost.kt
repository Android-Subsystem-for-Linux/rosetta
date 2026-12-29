package com.github.asl.sys.codec

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import android.view.Surface
import com.github.asl.foundation.os.LibAndroid
import com.github.asl.foundation.os.QueuedWork
import com.github.asl.sys.codec.bindings.NativeCodecSession
import com.github.asl.sys.codec.bindings.NativeVideoCodec
import com.github.asl.sys.codec.bindings.NativeVideoCodecCap
import com.github.asl.sys.codec.bindings.NativeVideoCommand
import com.github.asl.sys.codec.bindings.NativeVideoEncoderCap
import kotlinx.coroutines.withContext

/**
 * Hardware-only Android [MediaCodec] discovery and asynchronous decoder host for [CodecService].
 *
 * Decoder commands and [MediaCodec.Callback] events serialize on [QueuedWork] (dedicated to this
 * `CodecService` Employee process). Bitstream input is filled zero-copy into [MediaCodec]'s direct
 * `ByteBuffer` via UniFFI `&mut [u8]`; decoded frames render directly into Rust's
 * `asl_media::MediaImageReader` via [LibAndroid.nativeWindowToSurface].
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

    // Accessed exclusively on the process's QueuedWork Looper thread.
    private val decoders = HashMap<ULong, DecoderEntry>()

    fun discoverHardwareCaps(): Pair<List<NativeVideoCodecCap>, List<NativeVideoEncoderCap>> {
        val codecInfos = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
        return discoverHardwareCodecs(codecInfos) to discoverHardwareEncoders(codecInfos)
    }

    private fun discoverHardwareCodecs(
        codecInfos: Array<MediaCodecInfo>,
    ): List<NativeVideoCodecCap> {
        codecsById.clear()
        for (info in codecInfos) {
            if (info.isEncoder || !isHardwareCodec(info)) continue
            for (type in info.supportedTypes) {
                val codec = mimeToDecoderCodec(type) ?: continue
                if (codecsById.containsKey(codec)) continue
                val caps = runCatching { info.getCapabilitiesForType(type) }.getOrNull() ?: continue
                val videoCaps = caps.videoCapabilities ?: continue
                val maxW = videoCaps.supportedWidths.upper.coerceAtLeast(MIN_DIMENSION).toUInt()
                val maxH = videoCaps.supportedHeights.upper.coerceAtLeast(MIN_DIMENSION).toUInt()
                val cap = NativeVideoCodecCap(
                    codec = codec,
                    maxWidth = maxW,
                    maxHeight = maxH,
                    tenBitP010 = supportsTenBit(codec, caps),
                    lowLatency = supportsLowLatency(caps),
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

    private fun discoverHardwareEncoders(
        codecInfos: Array<MediaCodecInfo>,
    ): List<NativeVideoEncoderCap> {
        val byCodec = LinkedHashMap<NativeVideoCodec, NativeVideoEncoderCap>()
        for (info in codecInfos) {
            if (!info.isEncoder || !isHardwareCodec(info)) continue
            for (type in info.supportedTypes) {
                val codec = mimeToEncoderCodec(type) ?: continue
                if (byCodec.containsKey(codec)) continue
                val caps = runCatching { info.getCapabilitiesForType(type) }.getOrNull() ?: continue
                val supportsSurface = caps.colorFormats.contains(
                    MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface,
                )
                if (!supportsSurface) continue
                val videoCaps = caps.videoCapabilities ?: continue
                val encCaps = caps.encoderCapabilities
                val cbr = encCaps?.isBitrateModeSupported(
                    MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR,
                ) ?: false
                val vbr = encCaps?.isBitrateModeSupported(
                    MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_VBR,
                ) ?: true
                byCodec[codec] = buildEncoderCap(
                    codec = codec,
                    codecName = info.name,
                    minWidth = videoCaps.supportedWidths.lower,
                    maxWidth = videoCaps.supportedWidths.upper,
                    minHeight = videoCaps.supportedHeights.lower,
                    maxHeight = videoCaps.supportedHeights.upper,
                    widthAlignment = videoCaps.widthAlignment,
                    heightAlignment = videoCaps.heightAlignment,
                    maxBitrate = videoCaps.bitrateRange.upper,
                    maxFps = videoCaps.supportedFrameRates.upper,
                    cbrSupported = cbr,
                    vbrSupported = vbr,
                    lowLatency = supportsLowLatency(caps),
                )
            }
        }
        val discovered = byCodec.values.sortedBy { it.codec.ordinal }
        if (Log.isLoggable(TAG, Log.INFO)) {
            Log.i(
                TAG,
                "Hardware video encoders discovered (${discovered.size}): " +
                    discovered.joinToString {
                        "${it.codec}=${it.codecName}(${it.minWidth}x${it.minHeight}.." +
                            "${it.maxWidth}x${it.maxHeight}, align=" +
                            "${it.widthAlignment}x${it.heightAlignment})"
                    },
            )
        }
        return discovered
    }

    /**
     * Runs the decoder command loop serially on [QueuedWork.dispatcher] until [session] closes its
     * command stream or the enclosing coroutine is cancelled.
     */
    suspend fun run(session: NativeCodecSession) {
        withContext(QueuedWork.dispatcher) {
            try {
                while (true) {
                    val cmd = session.nextVideoCommand() ?: break
                    handleCommand(session, cmd)
                }
            } finally {
                releaseAllDecoders()
                session.videoHostClosed()
            }
        }
    }

    private fun handleCommand(session: NativeCodecSession, cmd: NativeVideoCommand) {
        when (cmd) {
            is NativeVideoCommand.Create -> {
                val error = try {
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
                    null
                } catch (err: Throwable) {
                    "MediaCodec create(codec=${cmd.codec}) failed: ${err.message}"
                }
                session.videoCompleteCommand(cmd.requestId, error)
            }

            is NativeVideoCommand.FeedInput -> handleFeedInput(session, cmd)

            is NativeVideoCommand.ReleaseOutput -> handleReleaseOutput(session, cmd)

            is NativeVideoCommand.Flush -> {
                val error = try {
                    val entry = decoders[cmd.decoderId]
                    if (entry != null) {
                        entry.generation = cmd.generation
                        entry.codec.flush()
                        // Async MediaCodec requires start() after flush() to resume callbacks.
                        entry.codec.start()
                    }
                    null
                } catch (err: Throwable) {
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

    private fun handleFeedInput(session: NativeCodecSession, cmd: NativeVideoCommand.FeedInput) {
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
            val meta = session.videoFillInputBuffer(cmd.decoderId, cmd.mcIndex, dst)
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
        session: NativeCodecSession,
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
            runCatching { entry.codec.stop() }
                .onFailure { Log.w(TAG, "MediaCodec stop($decoderId) failed: ${it.message}") }
            runCatching { entry.codec.release() }
                .onFailure { Log.w(TAG, "MediaCodec release($decoderId) failed: ${it.message}") }
            entry.surface.release()
        }
    }

    private fun releaseAllDecoders() {
        for (id in decoders.keys.toList()) {
            destroyDecoder(id)
        }
    }

    private fun createDecoder(
        session: NativeCodecSession,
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
            runCatching { codec?.release() }
                .onFailure { Log.w(TAG, "MediaCodec release($decoderId) failed: ${it.message}") }
            surface.release()
            throw t
        }
    }

    private fun buildTunedFormat(binding: CodecBinding, width: Int, height: Int): MediaFormat {
        val format = MediaFormat.createVideoFormat(binding.mimeType, width, height)
        // Non-realtime (best-effort) priority lets concurrent decode+encode share VPU clocks
        // without double-booking strict realtime MB/s admission budgets (e.g. QC2V4l2Codec -ENOMEM).
        format.setInteger(MediaFormat.KEY_PRIORITY, NON_REALTIME_PRIORITY)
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
            runCatching { codec.release() }
                .onFailure { Log.w(TAG, "MediaCodec release failed: ${it.message}") }
            throw t
        }
        runCatching { codec.release() }
            .onFailure { Log.w(TAG, "MediaCodec release before fallback failed: ${it.message}") }
        val fallbackCodec = MediaCodec.createByCodecName(binding.codecName)
        try {
            fallbackCodec.setCallback(callback, QueuedWork.handler)
            val plainFormat = MediaFormat.createVideoFormat(binding.mimeType, width, height)
            fallbackCodec.configure(plainFormat, surface, null, 0)
            return fallbackCodec
        } catch (t: Throwable) {
            runCatching { fallbackCodec.release() }
                .onFailure { Log.w(TAG, "Fallback MediaCodec release failed: ${it.message}") }
            throw t
        }
    }

    private fun createCallback(
        session: NativeCodecSession,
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
        private const val TAG = "AslCodec"

        private const val MIN_DIMENSION = 16
        private const val MIN_ALIGNMENT = 2
        private const val MIN_BITRATE = 64_000
        private const val NON_REALTIME_PRIORITY = 1
        private const val MIN_TUNED_OPERATING_RATE = 30
        private const val MAX_TUNED_OPERATING_RATE = 60

        private fun intOrZero(format: MediaFormat, key: String): Int =
            if (format.containsKey(key)) format.getInteger(key) else 0

        fun isSoftwareCodecName(name: String): Boolean {
            val lower = name.lowercase()
            return lower.startsWith("omx.google.") ||
                lower.startsWith("c2.android.") ||
                lower.contains(".sw.") ||
                lower.contains("ffmpeg")
        }

        private fun isHardwareCodec(info: MediaCodecInfo): Boolean {
            if (isSoftwareCodecName(info.name)) return false
            return info.isHardwareAccelerated && !info.isSoftwareOnly
        }

        fun mimeToDecoderCodec(mime: String): NativeVideoCodec? = when (mime.lowercase()) {
            MediaFormat.MIMETYPE_VIDEO_AVC -> NativeVideoCodec.H264
            MediaFormat.MIMETYPE_VIDEO_HEVC -> NativeVideoCodec.HEVC
            MediaFormat.MIMETYPE_VIDEO_VP8 -> NativeVideoCodec.VP8
            MediaFormat.MIMETYPE_VIDEO_VP9 -> NativeVideoCodec.VP9
            MediaFormat.MIMETYPE_VIDEO_AV1 -> NativeVideoCodec.AV1
            else -> null
        }

        fun mimeToEncoderCodec(mime: String): NativeVideoCodec? = when (mime.lowercase()) {
            MediaFormat.MIMETYPE_VIDEO_AVC -> NativeVideoCodec.H264
            MediaFormat.MIMETYPE_VIDEO_HEVC -> NativeVideoCodec.HEVC
            else -> null
        }

        fun buildEncoderCap(
            codec: NativeVideoCodec,
            codecName: String,
            minWidth: Int,
            maxWidth: Int,
            minHeight: Int,
            maxHeight: Int,
            widthAlignment: Int,
            heightAlignment: Int,
            maxBitrate: Int,
            maxFps: Int,
            cbrSupported: Boolean,
            vbrSupported: Boolean,
            lowLatency: Boolean,
        ): NativeVideoEncoderCap {
            val safeMinW = minWidth.coerceAtLeast(MIN_DIMENSION)
            val safeMaxW = maxWidth.coerceAtLeast(safeMinW)
            val safeMinH = minHeight.coerceAtLeast(MIN_DIMENSION)
            val safeMaxH = maxHeight.coerceAtLeast(safeMinH)
            return NativeVideoEncoderCap(
                codec = codec,
                codecName = codecName,
                minWidth = safeMinW.toUInt(),
                maxWidth = safeMaxW.toUInt(),
                minHeight = safeMinH.toUInt(),
                maxHeight = safeMaxH.toUInt(),
                widthAlignment = widthAlignment.coerceAtLeast(MIN_ALIGNMENT).toUInt(),
                heightAlignment = heightAlignment.coerceAtLeast(MIN_ALIGNMENT).toUInt(),
                maxBitrate = maxBitrate.coerceAtLeast(MIN_BITRATE).toUInt(),
                maxFps = maxFps.coerceAtLeast(1).toUInt(),
                cbrSupported = cbrSupported,
                vbrSupported = vbrSupported || !cbrSupported,
                lowLatency = lowLatency,
            )
        }

        private fun supportsLowLatency(caps: MediaCodecInfo.CodecCapabilities): Boolean =
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
                caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency)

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

                NativeVideoCodec.H264, NativeVideoCodec.VP8 -> false
            }
        }
    }
}
