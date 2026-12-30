package com.github.asl.sys.camera

import android.content.Context
import android.graphics.ImageFormat
import android.graphics.SurfaceTexture
import android.hardware.camera2.CameraAccessException
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraManager
import android.hardware.camera2.params.StreamConfigurationMap
import android.util.Log
import android.util.Size
import com.github.asl.sys.camera.bindings.NativeCameraDeviceInfo
import com.github.asl.sys.camera.bindings.NativeCameraSize

/**
 * Read-only Android [CameraManager] metadata discovery and deterministic ordering (`BACK` = 0,
 * `FRONT` = 1, `EXTERNAL` / additional = 2+). Never opens camera hardware or initializes CameraX.
 */
internal object CameraDeviceDiscovery {
    private const val MAX_WIRE_SIZES = 12
    private const val MIN_DIM_W = 160
    private const val MIN_DIM_H = 120
    private const val MAX_DIM_W = 3840
    private const val MAX_DIM_H = 2160
    private const val DEFAULT_FPS = 30u
    private const val MIN_FPS = 15
    private const val MAX_FPS = 60
    private const val PREFERRED_W = 1280u
    private const val PREFERRED_H = 720u
    private const val FALLBACK_W = 640u
    private const val FALLBACK_H = 480u
    private const val NANOS_PER_SECOND = 1_000_000_000L
    private val STANDARD_SIZES: List<Pair<UInt, UInt>> = listOf(
        PREFERRED_W to PREFERRED_H,
        1920u to 1080u,
        FALLBACK_W to FALLBACK_H,
        320u to 240u,
    )

    data class RawCameraEntry(
        val cameraId: String,
        val facing: UInt,
        val sensorOrientation: UInt,
        val sizes: List<NativeCameraSize>,
        val supportsHwZeroCopy: Boolean,
        val fpsRanges: List<Pair<Int, Int>> = emptyList(),
    )

    data class DiscoveredCamera(
        val cameraId: String,
        val info: NativeCameraDeviceInfo,
        val fpsRanges: List<Pair<Int, Int>> = emptyList(),
    )

    /** Queries [CameraManager] characteristics without opening any camera device. */
    fun discover(context: Context): List<DiscoveredCamera> {
        val manager = context.getSystemService(CameraManager::class.java) ?: return emptyList()
        val ids = try {
            manager.cameraIdList
        } catch (error: CameraAccessException) {
            Log.w(CameraService.TAG, "CameraManager.cameraIdList failed", error)
            return emptyList()
        } catch (error: RuntimeException) {
            Log.w(CameraService.TAG, "CameraManager unavailable", error)
            return emptyList()
        }

        val rawEntries = ArrayList<RawCameraEntry>(ids.size)
        for (cameraId in ids) {
            val entry = readRawEntry(manager, cameraId)
            if (entry != null) {
                rawEntries.add(entry)
            }
        }
        return orderCameras(rawEntries)
    }

    /**
     * Sorts discovered cameras deterministically: primary rear (`BACK`) at index 0, primary front
     * (`FRONT`) at index 1, followed by additional rear/front lenses and external cameras so
     * `/dev/video0` and `/dev/video1` stay stable on multi-lens phones.
     */
    fun orderCameras(entries: List<RawCameraEntry>): List<DiscoveredCamera> {
        val byNumericId = compareBy<RawCameraEntry>(
            { it.cameraId.toIntOrNull() ?: Int.MAX_VALUE },
            { it.cameraId },
        )
        val backs =
            entries.filter { it.facing == CameraRotation.FACING_BACK }.sortedWith(byNumericId)
        val fronts =
            entries.filter { it.facing == CameraRotation.FACING_FRONT }.sortedWith(byNumericId)
        val externals = entries
            .filter {
                it.facing != CameraRotation.FACING_BACK && it.facing != CameraRotation.FACING_FRONT
            }
            .sortedWith(byNumericId)

        val sorted = ArrayList<RawCameraEntry>(entries.size)
        backs.firstOrNull()?.let(sorted::add)
        fronts.firstOrNull()?.let(sorted::add)
        sorted.addAll(backs.drop(1))
        sorted.addAll(fronts.drop(1))
        sorted.addAll(externals)
        val facingTotals = sorted.groupingBy { it.facing }.eachCount()
        val facingSeen = HashMap<UInt, Int>()

        return sorted.mapIndexed { index, entry ->
            val seenOrdinal = (facingSeen[entry.facing] ?: 0) + 1
            facingSeen[entry.facing] = seenOrdinal
            val sizes = selectWireSizes(entry.sizes)
            val minW = sizes.minOf { it.width }
            val minH = sizes.minOf { it.height }
            val maxW = sizes.maxOf { it.width }
            val maxH = sizes.maxOf { it.height }
            val name = formatCameraName(
                facing = entry.facing,
                ordinal = seenOrdinal,
                totalOfFacing = facingTotals[entry.facing] ?: 1,
            )
            DiscoveredCamera(
                cameraId = entry.cameraId,
                info = NativeCameraDeviceInfo(
                    cameraIndex = index.toUInt(),
                    facing = entry.facing,
                    sensorOrientation = (entry.sensorOrientation % 360u),
                    minWidth = minW,
                    minHeight = minH,
                    maxWidth = maxW,
                    maxHeight = maxH,
                    supportsHwZeroCopy = entry.supportsHwZeroCopy,
                    name = name,
                    sizes = sizes,
                ),
                fpsRanges = entry.fpsRanges,
            )
        }
    }

    private fun readRawEntry(manager: CameraManager, cameraId: String): RawCameraEntry? {
        val chars = try {
            manager.getCameraCharacteristics(cameraId)
        } catch (error: CameraAccessException) {
            Log.w(CameraService.TAG, "Skipping camera $cameraId: characteristics failed", error)
            return null
        } catch (error: IllegalArgumentException) {
            Log.w(CameraService.TAG, "Skipping invalid camera $cameraId", error)
            return null
        }

        val facing = when (chars.get(CameraCharacteristics.LENS_FACING)) {
            CameraCharacteristics.LENS_FACING_BACK -> CameraRotation.FACING_BACK
            CameraCharacteristics.LENS_FACING_FRONT -> CameraRotation.FACING_FRONT
            else -> CameraRotation.FACING_EXTERNAL
        }
        val sensorOrientation = (chars.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 0)
            .let { ((it % 360) + 360) % 360 }
            .toUInt()
        val configMap = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
        val yuvSizes = extractSizes(configMap)
        val hwSizes = configMap?.getOutputSizes(SurfaceTexture::class.java)
        val supportsHwZeroCopy = !hwSizes.isNullOrEmpty()
        val fpsRanges = chars
            .get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
            ?.map { range -> range.lower to range.upper }
            .orEmpty()
        return RawCameraEntry(
            cameraId = cameraId,
            facing = facing,
            sensorOrientation = sensorOrientation,
            sizes = yuvSizes,
            supportsHwZeroCopy = supportsHwZeroCopy,
            fpsRanges = fpsRanges,
        )
    }

    /**
     * Picks the best supported AE FPS range for [requestedFps]: preferring an exact fixed range,
     * then ranges covering [requestedFps] with upper closest to [requestedFps] (breaking ties by
     * higher lower bound for steadier pacing), or otherwise the closest available upper bound.
     */
    fun selectTargetFpsRange(
        requestedFps: UInt,
        availableRanges: List<Pair<Int, Int>>,
    ): Pair<Int, Int>? {
        val target = requestedFps.toInt()
        if (target <= 0 || availableRanges.isEmpty()) return null
        val valid = availableRanges.filter { (low, high) -> low > 0 && high >= low }
        if (valid.isEmpty()) return null
        return valid.minWith(
            compareBy(
                { (low, high) -> if (low == target && high == target) 0 else 1 },
                { (low, high) -> if (target in low..high) 0 else 1 },
                { (_, high) -> kotlin.math.abs(high - target) },
                { (low, _) -> -low },
            ),
        )
    }

    private fun extractSizes(configMap: StreamConfigurationMap?): List<NativeCameraSize> {
        if (configMap == null) return emptyList()
        val raw = configMap.getOutputSizes(ImageFormat.YUV_420_888)
            ?: configMap.getOutputSizes(SurfaceTexture::class.java)
            ?: return emptyList()
        return raw.mapNotNull { size -> toWireSize(configMap, size) }
    }

    private fun toWireSize(configMap: StreamConfigurationMap, size: Size): NativeCameraSize? {
        val w = size.width
        val h = size.height
        if (w < MIN_DIM_W || h < MIN_DIM_H || w > MAX_DIM_W || h > MAX_DIM_H) return null
        if (w % 2 != 0 || h % 2 != 0) return null
        val minDurationNs = try {
            configMap.getOutputMinFrameDuration(ImageFormat.YUV_420_888, size)
        } catch (_: IllegalArgumentException) {
            0L
        }
        val maxFps = if (minDurationNs > 0L) {
            (NANOS_PER_SECOND / minDurationNs).toInt().coerceIn(MIN_FPS, MAX_FPS).toUInt()
        } else {
            DEFAULT_FPS
        }
        return NativeCameraSize(width = w.toUInt(), height = h.toUInt(), maxFps = maxFps)
    }

    private fun selectWireSizes(input: List<NativeCameraSize>): List<NativeCameraSize> {
        val unique = LinkedHashMap<Pair<UInt, UInt>, NativeCameraSize>()
        for (sz in input) {
            if (sz.width == 0u || sz.height == 0u) continue
            val key = sz.width to sz.height
            val existing = unique[key]
            if (existing == null || sz.maxFps > existing.maxFps) {
                unique[key] = sz.copy(maxFps = if (sz.maxFps == 0u) DEFAULT_FPS else sz.maxFps)
            }
        }
        if (unique.isEmpty()) {
            return listOf(
                NativeCameraSize(PREFERRED_W, PREFERRED_H, DEFAULT_FPS),
                NativeCameraSize(FALLBACK_W, FALLBACK_H, DEFAULT_FPS),
            )
        }
        val preferred = ArrayList<NativeCameraSize>(MAX_WIRE_SIZES)
        val pickedKeys = HashSet<Pair<UInt, UInt>>(STANDARD_SIZES.size)
        for (std in STANDARD_SIZES) {
            val match = unique[std]
            if (match != null) {
                preferred.add(match)
                pickedKeys.add(std)
            }
        }
        val remaining = unique.entries
            .filter { it.key !in pickedKeys }
            .map { it.value }
            .sortedWith(
                compareByDescending<NativeCameraSize> {
                    it.width.toLong() * it.height.toLong()
                }.thenByDescending { it.width },
            )
        preferred.addAll(remaining.take((MAX_WIRE_SIZES - preferred.size).coerceAtLeast(0)))
        return preferred
    }

    private fun formatCameraName(facing: UInt, ordinal: Int, totalOfFacing: Int): String {
        val base = when (facing) {
            CameraRotation.FACING_BACK -> "ASL Back Camera"
            CameraRotation.FACING_FRONT -> "ASL Front Camera"
            else -> "ASL External Camera"
        }
        return if (totalOfFacing > 1) "$base $ordinal" else base
    }
}
