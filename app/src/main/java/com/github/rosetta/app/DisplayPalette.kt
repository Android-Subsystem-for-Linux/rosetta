package com.github.rosetta.app

import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.widget.TextView
import kotlin.math.roundToInt

/**
 * Solid zero-blur color tokens and pill helpers shared across [DisplayActivity] overlay controls.
 */
internal data class DisplayPalette(
    val canvasBackdrop: Int,
    val connectingBg: Int,
    val cardBg: Int,
    val chipBg: Int,
    val scrim: Int,
    val border: Int,
    val ink: Int,
    val muted: Int,
    val primary: Int,
    val onPrimary: Int,
    val dangerBg: Int,
    val dangerInk: Int,
) {
    fun pillDrawable(density: Float, fill: Int, stroke: Int, radiusDp: Float): GradientDrawable =
        GradientDrawable().apply {
            setColor(fill)
            setStroke(density.roundToInt().coerceAtLeast(1), stroke)
            cornerRadius = radiusDp * density
        }

    fun styleChip(view: TextView, density: Float, active: Boolean) {
        view.setTextColor(if (active) onPrimary else ink)
        view.background = pillDrawable(
            density = density,
            fill = if (active) primary else chipBg,
            stroke = if (active) primary else border,
            radiusDp = 999f,
        )
    }

    fun styleDangerChip(view: TextView, density: Float) {
        view.setTextColor(dangerInk)
        view.background = pillDrawable(
            density = density,
            fill = dangerBg,
            stroke = border,
            radiusDp = 999f,
        )
    }

    companion object {
        fun forTheme(dark: Boolean, oled: Boolean): DisplayPalette = when {
            oled -> DisplayPalette(
                canvasBackdrop = Color.BLACK,
                connectingBg = Color.BLACK,
                cardBg = 0xFF121212.toInt(),
                chipBg = 0xFF1F1F1F.toInt(),
                scrim = 0x99000000.toInt(),
                border = 0x33FAD2E8,
                ink = 0xFFFBECEF.toInt(),
                muted = 0xFFD7B6C7.toInt(),
                primary = 0xFFFB639B.toInt(),
                onPrimary = Color.BLACK,
                dangerBg = 0xFF3A1824.toInt(),
                dangerInk = 0xFFFF8AA8.toInt(),
            )

            dark -> DisplayPalette(
                canvasBackdrop = 0xFF140F19.toInt(),
                connectingBg = 0xFF241B2B.toInt(),
                cardBg = 0xFF2B2034.toInt(),
                chipBg = 0xFF3A2D44.toInt(),
                scrim = 0x88100A14.toInt(),
                border = 0x33FAD2E8,
                ink = 0xFFFBECEF.toInt(),
                muted = 0xFFD7B6C7.toInt(),
                primary = 0xFFFB639B.toInt(),
                onPrimary = 0xFF241B2B.toInt(),
                dangerBg = 0xFF472130.toInt(),
                dangerInk = 0xFFFF93B0.toInt(),
            )

            else -> DisplayPalette(
                canvasBackdrop = 0xFF18121E.toInt(),
                connectingBg = 0xFFFBECEF.toInt(),
                cardBg = 0xFFFFF8FA.toInt(),
                chipBg = 0xFFF7E4EC.toInt(),
                scrim = 0x66241B2B.toInt(),
                border = 0xFFECC5D4.toInt(),
                ink = 0xFF61354E.toInt(),
                muted = 0xFF723B5C.toInt(),
                primary = 0xFFC2185B.toInt(),
                onPrimary = Color.WHITE,
                dangerBg = 0xFFFCE2EA.toInt(),
                dangerInk = 0xFFB71C4A.toInt(),
            )
        }
    }
}
