package com.github.asl.sys.graphics.client

import android.app.Activity
import android.content.Context
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.hardware.display.DisplayManager
import android.os.Build
import android.util.DisplayMetrics as AndroidDisplayMetrics
import android.view.Display
import com.github.asl.sys.graphics.DisplayMetrics
import java.util.Locale
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/**
 * Pure policy and display-metrics sanitization for external display selection, resolution presets,
 * peak refresh-rate mode choice, and desktop-mode auto-yield.
 */
internal object ExternalDisplayPolicy {
    private const val MIN_DISPLAY_DIMENSION_PX = 240
    private const val MIN_KMS_DIMENSION_PX = 240
    private const val HIGH_REFRESH_THRESHOLD_HZ = 59.0f
    private const val REFRESH_EPSILON_HZ = 0.5f

    private const val FIT_720P_LONG = 1280
    private const val FIT_720P_SHORT = 720
    private const val FIT_1080P_LONG = 1920
    private const val FIT_1080P_SHORT = 1080
    private const val FIT_1440P_LONG = 2560
    private const val FIT_1440P_SHORT = 1440

    private const val EXT_MIN_DPI = 60f
    private const val EXT_MAX_DPI = 320f
    private const val EXT_FALLBACK_DPI = 96f
    private const val EXT_MIN_DIAG_IN = 5f
    private const val EXT_MAX_DIAG_IN = 120f
    private const val MAX_DPI_ASPECT_RATIO = 1.25f

    private const val PHONE_MIN_DPI = 80f
    private const val PHONE_MAX_DPI = 800f
    private const val PHONE_DEFAULT_DPI = 160f
    private const val PHONE_DENSITY_TRUST_RATIO = 1.5f

    private const val MM_PER_INCH = 25.4f
    private const val DEFAULT_REFRESH_HZ = 60f

    private val SIMULATED_OVERLAY_REGEX = Regex("^Overlay #\\d+$", RegexOption.IGNORE_CASE)

    data class DisplayModeCandidate(
        val modeId: Int,
        val width: Int,
        val height: Int,
        val refreshHz: Float,
    )

    data class DisplayCandidate(
        val displayId: Int,
        val name: String,
        val flags: Int,
        val isValid: Boolean,
        val currentMode: DisplayModeCandidate,
        val supportedModes: List<DisplayModeCandidate>,
        val isBuiltIn: Boolean = false,
    ) {
        fun toDisplayInfo(): DisplayClient.ExternalDisplayInfo = DisplayClient.ExternalDisplayInfo(
            displayId = displayId,
            name = name,
            width = currentMode.width,
            height = currentMode.height,
            refreshHz = currentMode.refreshHz,
            isSimulated = isSimulatedDisplay(name),
        )
    }

    data class DesktopSignals(
        val isDeskUiMode: Boolean,
        val hasPcFeature: Boolean,
        val activityDisplayId: Int,
        val isInMultiWindowMode: Boolean,
    )

    data class ResolvedExternalPlan(
        val surfaceWidth: Int,
        val surfaceHeight: Int,
        val kmsWidth: Int,
        val kmsHeight: Int,
        val refreshMhz: Int,
        val scale: Float,
        val preferredModeId: Int,
        val physWidthMm: Int,
        val physHeightMm: Int,
    )

    data class SanitizedDpi(val xdpi: Float, val ydpi: Float)

    fun isSimulatedDisplay(name: String): Boolean = SIMULATED_OVERLAY_REGEX.matches(name.trim())

    fun isExcludedVirtualDisplay(name: String): Boolean =
        name.trim().lowercase(Locale.ROOT).startsWith("scrcpy")

    fun isEligibleExternalDisplay(candidate: DisplayCandidate, activityDisplayId: Int): Boolean {
        if (!candidate.isValid) return false
        if (candidate.displayId == activityDisplayId) return false
        if (candidate.isBuiltIn) return false
        if ((candidate.flags and Display.FLAG_PRESENTATION) == 0) return false
        if ((candidate.flags and Display.FLAG_PRIVATE) != 0) return false
        if (isExcludedVirtualDisplay(candidate.name)) return false
        val mode = candidate.currentMode
        return mode.width >= MIN_DISPLAY_DIMENSION_PX && mode.height >= MIN_DISPLAY_DIMENSION_PX
    }

    fun selectBestExternalDisplay(
        candidates: List<DisplayCandidate>,
        activityDisplayId: Int,
    ): DisplayCandidate? = candidates
        .filter { isEligibleExternalDisplay(it, activityDisplayId) }
        .minWithOrNull(DISPLAY_RANK_COMPARATOR)

    fun shouldYieldToSystemDesktop(
        mode: DisplayClient.ExternalDisplayMode,
        signals: DesktopSignals,
    ): Boolean = when (mode) {
        DisplayClient.ExternalDisplayMode.FORCE_PRESENTATION -> false

        DisplayClient.ExternalDisplayMode.NATIVE_DESKTOP -> true

        DisplayClient.ExternalDisplayMode.AUTO ->
            signals.isDeskUiMode ||
                signals.hasPcFeature ||
                signals.activityDisplayId != Display.DEFAULT_DISPLAY ||
                signals.isInMultiWindowMode
    }

    fun selectDisplayMode(
        currentMode: DisplayModeCandidate,
        supportedModes: List<DisplayModeCandidate>,
        preset: DisplayClient.ExternalResolutionPreset,
    ): DisplayModeCandidate {
        val validModes = supportedModes
            .filter {
                it.width >= MIN_DISPLAY_DIMENSION_PX &&
                    it.height >= MIN_DISPLAY_DIMENSION_PX &&
                    it.refreshHz.isFinite() &&
                    it.refreshHz > 0f
            }
            .ifEmpty { listOf(currentMode) }

        val currentLandscape = currentMode.width >= currentMode.height
        val oriented = validModes
            .filter { (it.width >= it.height) == currentLandscape }
            .ifEmpty { validModes }

        val fitBounds = fitBoundsFor(preset)
        if (fitBounds == null) {
            return oriented.maxWithOrNull(NATIVE_MODE_COMPARATOR) ?: currentMode
        }

        val (fitLong, fitShort) = fitBounds
        val highRefreshModes = oriented.filter { it.refreshHz >= HIGH_REFRESH_THRESHOLD_HZ }
        val adequateHighRefresh = highRefreshModes.filter { mode ->
            val longEdge = max(mode.width, mode.height)
            val shortEdge = min(mode.width, mode.height)
            longEdge >= fitLong && shortEdge >= fitShort
        }

        return when {
            adequateHighRefresh.isNotEmpty() ->
                adequateHighRefresh.maxWithOrNull(FIT_HIGH_REFRESH_COMPARATOR) ?: currentMode

            highRefreshModes.isNotEmpty() ->
                highRefreshModes.maxWithOrNull(FIT_FALLBACK_HIGH_REFRESH_COMPARATOR) ?: currentMode

            else -> oriented.maxWithOrNull(FIT_HIGH_REFRESH_COMPARATOR) ?: currentMode
        }
    }

    fun computeKmsDimensions(
        surfaceWidth: Int,
        surfaceHeight: Int,
        preset: DisplayClient.ExternalResolutionPreset,
    ): Pair<Int, Int> {
        val safeW = surfaceWidth.coerceAtLeast(MIN_KMS_DIMENSION_PX)
        val safeH = surfaceHeight.coerceAtLeast(MIN_KMS_DIMENSION_PX)
        val fitBounds = fitBoundsFor(preset) ?: return safeW to safeH
        val (maxLong, maxShort) = fitBounds
        val isLandscape = safeW >= safeH
        val boundW = if (isLandscape) maxLong else maxShort
        val boundH = if (isLandscape) maxShort else maxLong
        if (safeW <= boundW && safeH <= boundH) {
            return safeW to safeH
        }
        val ratio = minOf(boundW.toDouble() / safeW, boundH.toDouble() / safeH)
        val kmsW = roundEven((safeW * ratio).roundToInt()).coerceIn(MIN_KMS_DIMENSION_PX, safeW)
        val kmsH = roundEven((safeH * ratio).roundToInt()).coerceIn(MIN_KMS_DIMENSION_PX, safeH)
        return kmsW to kmsH
    }

    fun scaleForPreset(preset: DisplayClient.ExternalResolutionPreset): Float = when (preset) {
        DisplayClient.ExternalResolutionPreset.NATIVE_2X -> 2.0f

        DisplayClient.ExternalResolutionPreset.AUTO,
        DisplayClient.ExternalResolutionPreset.FIT_1080P,
        DisplayClient.ExternalResolutionPreset.FIT_1440P,
        DisplayClient.ExternalResolutionPreset.FIT_720P,
        DisplayClient.ExternalResolutionPreset.NATIVE_1X,
        -> 1.0f
    }

    fun resolveExternalPlan(
        currentMode: DisplayModeCandidate,
        supportedModes: List<DisplayModeCandidate>,
        preset: DisplayClient.ExternalResolutionPreset,
        rawXdpi: Float,
        rawYdpi: Float,
        densityDpi: Int,
        actualSurfaceWidth: Int = 0,
        actualSurfaceHeight: Int = 0,
    ): ResolvedExternalPlan {
        val preferredMode = selectDisplayMode(currentMode, supportedModes, preset)
        val hasLiveSurface = actualSurfaceWidth > 0 && actualSurfaceHeight > 0
        val surfaceW = if (hasLiveSurface) actualSurfaceWidth else preferredMode.width
        val surfaceH = if (hasLiveSurface) actualSurfaceHeight else preferredMode.height
        val (kmsW, kmsH) = computeKmsDimensions(surfaceW, surfaceH, preset)
        val preferredRefresh = preferredMode.refreshHz.takeIf { it.isFinite() && it > 0f }
        val liveRefresh = currentMode.refreshHz.takeIf { it.isFinite() && it > 0f }
        // When a live surface is attached/reconfigured, pace VBlank at the monitor's actual active
        // refresh rate so ignoring preferredDisplayModeId never overdrives VsyncPresenter.
        val refreshHz = if (hasLiveSurface) {
            liveRefresh ?: preferredRefresh ?: DEFAULT_REFRESH_HZ
        } else {
            preferredRefresh ?: liveRefresh ?: DEFAULT_REFRESH_HZ
        }
        val (physW, physH) = sanitizeExternalPhysicalSizeMm(
            widthPx = surfaceW,
            heightPx = surfaceH,
            rawXdpi = rawXdpi,
            rawYdpi = rawYdpi,
            densityDpi = densityDpi,
        )
        return ResolvedExternalPlan(
            surfaceWidth = surfaceW,
            surfaceHeight = surfaceH,
            kmsWidth = kmsW,
            kmsHeight = kmsH,
            refreshMhz = DisplayMetrics.refreshRateMilliHz(refreshHz),
            scale = scaleForPreset(preset),
            preferredModeId = preferredMode.modeId,
            physWidthMm = physW,
            physHeightMm = physH,
        )
    }

    fun sanitizeExternalPhysicalSizeMm(
        widthPx: Int,
        heightPx: Int,
        rawXdpi: Float,
        rawYdpi: Float,
        densityDpi: Int,
    ): Pair<Int, Int> {
        val safeW = widthPx.coerceAtLeast(1)
        val safeH = heightPx.coerceAtLeast(1)
        val xdpiValid = rawXdpi.isFinite() && rawXdpi in EXT_MIN_DPI..EXT_MAX_DPI
        val ydpiValid = rawYdpi.isFinite() && rawYdpi in EXT_MIN_DPI..EXT_MAX_DPI
        if (xdpiValid && ydpiValid && isAspectRatioConsistent(rawXdpi, rawYdpi)) {
            val widthIn = safeW / rawXdpi
            val heightIn = safeH / rawYdpi
            val diagIn = hypot(widthIn.toDouble(), heightIn.toDouble()).toFloat()
            if (diagIn in EXT_MIN_DIAG_IN..EXT_MAX_DIAG_IN) {
                return inchesToMmPair(widthIn, heightIn)
            }
        }
        val densityFallback = densityDpi.toFloat()
        if (densityFallback in EXT_MIN_DPI..EXT_MAX_DPI) {
            val widthIn = safeW / densityFallback
            val heightIn = safeH / densityFallback
            val diagIn = hypot(widthIn.toDouble(), heightIn.toDouble()).toFloat()
            if (diagIn in EXT_MIN_DIAG_IN..EXT_MAX_DIAG_IN) {
                return inchesToMmPair(widthIn, heightIn)
            }
        }
        var widthIn = safeW / EXT_FALLBACK_DPI
        var heightIn = safeH / EXT_FALLBACK_DPI
        val diagIn = hypot(widthIn.toDouble(), heightIn.toDouble()).toFloat()
        if (diagIn > 0f && diagIn !in EXT_MIN_DIAG_IN..EXT_MAX_DIAG_IN) {
            val clampedDiag = diagIn.coerceIn(EXT_MIN_DIAG_IN, EXT_MAX_DIAG_IN)
            val factor = clampedDiag / diagIn
            widthIn *= factor
            heightIn *= factor
        }
        return inchesToMmPair(widthIn, heightIn)
    }

    fun sanitizePhoneDpi(rawXdpi: Float, rawYdpi: Float, densityDpi: Int): SanitizedDpi {
        val fallback = if (densityDpi > 0) {
            densityDpi.toFloat().coerceIn(PHONE_MIN_DPI, PHONE_MAX_DPI)
        } else {
            PHONE_DEFAULT_DPI
        }
        val xOk = rawXdpi.isFinite() && rawXdpi in PHONE_MIN_DPI..PHONE_MAX_DPI
        val yOk = rawYdpi.isFinite() && rawYdpi in PHONE_MIN_DPI..PHONE_MAX_DPI
        return when {
            xOk && yOk -> {
                if (isAspectRatioConsistent(rawXdpi, rawYdpi)) {
                    SanitizedDpi(rawXdpi, rawYdpi)
                } else {
                    val chosen = pickConsistentAxisDpi(rawXdpi, rawYdpi, fallback)
                    SanitizedDpi(chosen, chosen)
                }
            }

            xOk -> SanitizedDpi(rawXdpi, rawXdpi)

            yOk -> SanitizedDpi(rawYdpi, rawYdpi)

            else -> SanitizedDpi(fallback, fallback)
        }
    }

    fun sanitizePhonePhysicalSizeMm(
        widthPx: Int,
        heightPx: Int,
        rawXdpi: Float,
        rawYdpi: Float,
        densityDpi: Int,
    ): Pair<Int, Int> {
        val dpi = sanitizePhoneDpi(rawXdpi, rawYdpi, densityDpi)
        val widthMm = (widthPx.coerceAtLeast(1) / dpi.xdpi * MM_PER_INCH)
            .roundToInt()
            .coerceAtLeast(1)
        val heightMm = (heightPx.coerceAtLeast(1) / dpi.ydpi * MM_PER_INCH)
            .roundToInt()
            .coerceAtLeast(1)
        return widthMm to heightMm
    }

    fun currentActivityDisplayId(activity: Activity): Int =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            activity.display?.displayId ?: Display.DEFAULT_DISPLAY
        } else {
            @Suppress("DEPRECATION") // Activity.display requires API 30.
            activity.windowManager.defaultDisplay?.displayId ?: Display.DEFAULT_DISPLAY
        }

    fun collectDesktopSignals(activity: Activity): DesktopSignals {
        val uiModeType = activity.resources.configuration.uiMode and Configuration.UI_MODE_TYPE_MASK
        return DesktopSignals(
            isDeskUiMode = uiModeType == Configuration.UI_MODE_TYPE_DESK,
            hasPcFeature = activity.packageManager.hasSystemFeature(PackageManager.FEATURE_PC),
            activityDisplayId = currentActivityDisplayId(activity),
            isInMultiWindowMode = activity.isInMultiWindowMode,
        )
    }

    fun builtInDisplayIds(displayManager: DisplayManager): Set<Int> {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.BAKLAVA ||
            Build.VERSION.SDK_INT_FULL < Build.VERSION_CODES_FULL.BAKLAVA_1
        ) {
            return emptySet()
        }
        return displayManager
            .getDisplays(DisplayManager.DISPLAY_CATEGORY_BUILT_IN_DISPLAYS)
            .mapTo(HashSet()) { it.displayId }
    }

    fun toCandidate(display: Display, builtInIds: Set<Int>): DisplayCandidate {
        val current = display.mode.toCandidate()
        val supported = display.supportedModes.map { it.toCandidate() }
        return DisplayCandidate(
            displayId = display.displayId,
            name = display.name.orEmpty(),
            flags = display.flags,
            isValid = display.isValid,
            currentMode = current,
            supportedModes = supported,
            isBuiltIn = display.displayId in builtInIds,
        )
    }

    fun readDisplayMetrics(context: Context, display: Display): AndroidDisplayMetrics =
        context.createDisplayContext(display).resources.displayMetrics

    fun resolveExternalPlanForDisplay(
        context: Context,
        display: Display,
        preset: DisplayClient.ExternalResolutionPreset,
        actualSurfaceWidth: Int = 0,
        actualSurfaceHeight: Int = 0,
    ): ResolvedExternalPlan {
        val metrics = readDisplayMetrics(context, display)
        return resolveExternalPlan(
            currentMode = display.mode.toCandidate(),
            supportedModes = display.supportedModes.map { it.toCandidate() },
            preset = preset,
            rawXdpi = metrics.xdpi,
            rawYdpi = metrics.ydpi,
            densityDpi = metrics.densityDpi,
            actualSurfaceWidth = actualSurfaceWidth,
            actualSurfaceHeight = actualSurfaceHeight,
        )
    }

    private fun Display.Mode.toCandidate(): DisplayModeCandidate = DisplayModeCandidate(
        modeId = modeId,
        width = physicalWidth,
        height = physicalHeight,
        refreshHz = refreshRate,
    )

    private fun fitBoundsFor(preset: DisplayClient.ExternalResolutionPreset): Pair<Int, Int>? =
        when (preset) {
            DisplayClient.ExternalResolutionPreset.AUTO,
            DisplayClient.ExternalResolutionPreset.FIT_1080P,
            -> FIT_1080P_LONG to FIT_1080P_SHORT

            DisplayClient.ExternalResolutionPreset.FIT_1440P -> FIT_1440P_LONG to FIT_1440P_SHORT

            DisplayClient.ExternalResolutionPreset.FIT_720P -> FIT_720P_LONG to FIT_720P_SHORT

            DisplayClient.ExternalResolutionPreset.NATIVE_1X,
            DisplayClient.ExternalResolutionPreset.NATIVE_2X,
            -> null
        }

    private fun roundEven(value: Int): Int = ((value + 1) / 2) * 2

    private fun isAspectRatioConsistent(xdpi: Float, ydpi: Float): Boolean {
        val lo = min(xdpi, ydpi)
        val hi = max(xdpi, ydpi)
        return lo > 0f && (hi / lo) <= MAX_DPI_ASPECT_RATIO
    }

    private fun pickConsistentAxisDpi(xdpi: Float, ydpi: Float, fallback: Float): Float {
        val xRatio = max(xdpi, fallback) / min(xdpi, fallback)
        val yRatio = max(ydpi, fallback) / min(ydpi, fallback)
        val xTrusted = xRatio <= PHONE_DENSITY_TRUST_RATIO
        val yTrusted = yRatio <= PHONE_DENSITY_TRUST_RATIO
        return when {
            xTrusted && !yTrusted -> xdpi
            yTrusted && !xTrusted -> ydpi
            xTrusted && yTrusted -> if (abs(xdpi - fallback) <= abs(ydpi - fallback)) xdpi else ydpi
            else -> fallback
        }
    }

    private fun inchesToMmPair(widthIn: Float, heightIn: Float): Pair<Int, Int> =
        (widthIn * MM_PER_INCH).roundToInt().coerceAtLeast(1) to
            (heightIn * MM_PER_INCH).roundToInt().coerceAtLeast(1)

    private val DISPLAY_RANK_COMPARATOR = Comparator<DisplayCandidate> { a, b ->
        // 1. Real hardware before simulated Overlay #N.
        val simCmp = isSimulatedDisplay(a.name).compareTo(isSimulatedDisplay(b.name))
        if (simCmp != 0) return@Comparator simCmp
        // 2. Landscape before portrait/square.
        val landA = a.currentMode.width > a.currentMode.height
        val landB = b.currentMode.width > b.currentMode.height
        val landCmp = landB.compareTo(landA)
        if (landCmp != 0) return@Comparator landCmp
        // 3. Higher refresh rate.
        val hzDiff = b.currentMode.refreshHz - a.currentMode.refreshHz
        if (abs(hzDiff) > REFRESH_EPSILON_HZ) return@Comparator if (hzDiff > 0f) 1 else -1
        // 4. Higher resolution.
        val areaA = a.currentMode.width.toLong() * a.currentMode.height.toLong()
        val areaB = b.currentMode.width.toLong() * b.currentMode.height.toLong()
        val areaCmp = areaB.compareTo(areaA)
        if (areaCmp != 0) return@Comparator areaCmp
        a.displayId.compareTo(b.displayId)
    }

    private val NATIVE_MODE_COMPARATOR = Comparator<DisplayModeCandidate> { a, b ->
        val areaA = a.width.toLong() * a.height.toLong()
        val areaB = b.width.toLong() * b.height.toLong()
        val areaCmp = areaA.compareTo(areaB)
        if (areaCmp != 0) return@Comparator areaCmp
        val hzCmp = a.refreshHz.compareTo(b.refreshHz)
        if (hzCmp != 0) return@Comparator hzCmp
        a.modeId.compareTo(b.modeId)
    }

    private val FIT_HIGH_REFRESH_COMPARATOR = Comparator<DisplayModeCandidate> { a, b ->
        val hzDiff = a.refreshHz - b.refreshHz
        if (abs(hzDiff) > REFRESH_EPSILON_HZ) return@Comparator if (hzDiff > 0f) 1 else -1
        val areaA = a.width.toLong() * a.height.toLong()
        val areaB = b.width.toLong() * b.height.toLong()
        val areaCmp = areaA.compareTo(areaB)
        if (areaCmp != 0) return@Comparator areaCmp
        a.modeId.compareTo(b.modeId)
    }

    private val FIT_FALLBACK_HIGH_REFRESH_COMPARATOR = Comparator<DisplayModeCandidate> { a, b ->
        val areaA = a.width.toLong() * a.height.toLong()
        val areaB = b.width.toLong() * b.height.toLong()
        val areaCmp = areaA.compareTo(areaB)
        if (areaCmp != 0) return@Comparator areaCmp
        val hzCmp = a.refreshHz.compareTo(b.refreshHz)
        if (hzCmp != 0) return@Comparator hzCmp
        a.modeId.compareTo(b.modeId)
    }
}
