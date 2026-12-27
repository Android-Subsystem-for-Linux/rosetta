package com.github.asl.rosetta.ui.theme

import android.content.Context
import android.graphics.Typeface
import android.graphics.fonts.Font as AndroidGraphicsFont
import android.graphics.fonts.FontFamily as AndroidGraphicsFontFamily
import android.graphics.fonts.FontStyle as AndroidFontStyle
import android.graphics.fonts.FontVariationAxis
import androidx.compose.ui.text.font.AndroidFont
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontLoadingStrategy
import androidx.compose.ui.text.font.FontStyle as ComposeFontStyle
import androidx.compose.ui.text.font.FontVariation
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Density
import com.github.asl.foundation.io.ErofsArchive
import java.io.InputStream
import java.nio.ByteBuffer

/**
 * Process-local font registry reading the shared `fonts.erofs` image (`libasl.erofs.fonts.so`) for
 * both Jetpack Compose (zero-copy direct [ByteBuffer] via [ErofsArchive.mapEntryByteBuffer]) and the
 * dashboard WebView (`/__rosetta_fonts/` sequential streams).
 */
object AppFonts {
    private const val ARCHIVE_ASSET = "fonts.erofs"
    private const val HARMONY_REGULAR = "harmonyos-sans/HarmonyOS_Sans_SC_Regular.ttf"
    private const val HARMONY_MEDIUM = "harmonyos-sans/HarmonyOS_Sans_SC_Medium.ttf"
    private const val HARMONY_BOLD = "harmonyos-sans/HarmonyOS_Sans_SC_Bold.ttf"
    private const val JETBRAINS_MONO = "jetbrains-mono/JetBrainsMono-Variable.ttf"

    private val archive: ErofsArchive by lazy {
        ErofsArchive.openAsset(ARCHIVE_ASSET)
    }

    val sans: FontFamily by lazy {
        val regular = archive.mapEntryByteBuffer(HARMONY_REGULAR)
        val medium = archive.mapEntryByteBuffer(HARMONY_MEDIUM)
        val bold = archive.mapEntryByteBuffer(HARMONY_BOLD)
        FontFamily(
            erofsFont(HARMONY_REGULAR, regular, FontWeight.Thin, "sans-serif"),
            erofsFont(HARMONY_REGULAR, regular, FontWeight.ExtraLight, "sans-serif"),
            erofsFont(HARMONY_REGULAR, regular, FontWeight.Light, "sans-serif"),
            erofsFont(HARMONY_REGULAR, regular, FontWeight.Normal, "sans-serif"),
            erofsFont(HARMONY_MEDIUM, medium, FontWeight.Medium, "sans-serif"),
            erofsFont(HARMONY_BOLD, bold, FontWeight.SemiBold, "sans-serif"),
            erofsFont(HARMONY_BOLD, bold, FontWeight.Bold, "sans-serif"),
            erofsFont(HARMONY_BOLD, bold, FontWeight.ExtraBold, "sans-serif"),
            erofsFont(HARMONY_BOLD, bold, FontWeight.Black, "sans-serif"),
        )
    }

    val mono: FontFamily by lazy {
        val variable = archive.mapEntryByteBuffer(JETBRAINS_MONO)
        FontFamily(
            listOf(
                FontWeight.Normal,
                FontWeight.Medium,
                FontWeight.SemiBold,
                FontWeight.Bold,
            ).map { weight ->
                erofsFont(
                    erofsPath = JETBRAINS_MONO,
                    buffer = variable,
                    weight = weight,
                    fallbackFamily = "monospace",
                    variationSettings = FontVariation.Settings(FontVariation.weight(weight.weight)),
                )
            },
        )
    }

    fun openWebFontStream(erofsPath: String): InputStream = archive.openEntryStream(erofsPath)

    private fun erofsFont(
        erofsPath: String,
        buffer: ByteBuffer,
        weight: FontWeight,
        fallbackFamily: String,
        style: ComposeFontStyle = ComposeFontStyle.Normal,
        variationSettings: FontVariation.Settings = FontVariation.Settings(),
    ): AndroidFont = ErofsAndroidFont(
        erofsPath = erofsPath,
        buffer = buffer,
        weight = weight,
        style = style,
        fallbackFamily = fallbackFamily,
        variationSettings = variationSettings,
    )

    private class ErofsAndroidFont(
        val erofsPath: String,
        val buffer: ByteBuffer,
        override val weight: FontWeight,
        override val style: ComposeFontStyle,
        val fallbackFamily: String,
        variationSettings: FontVariation.Settings,
    ) : AndroidFont(FontLoadingStrategy.Blocking, ErofsFontLoader, variationSettings) {
        override fun equals(other: Any?): Boolean {
            if (this === other) return true
            if (other !is ErofsAndroidFont) return false
            return erofsPath == other.erofsPath &&
                weight == other.weight &&
                style == other.style &&
                fallbackFamily == other.fallbackFamily &&
                variationSettings == other.variationSettings
        }

        override fun hashCode(): Int {
            var result = erofsPath.hashCode()
            result = 31 * result + weight.hashCode()
            result = 31 * result + style.hashCode()
            result = 31 * result + fallbackFamily.hashCode()
            result = 31 * result + variationSettings.hashCode()
            return result
        }
    }

    private object ErofsFontLoader : AndroidFont.TypefaceLoader {
        override fun loadBlocking(context: Context, font: AndroidFont): Typeface? {
            val erofsFont = font as? ErofsAndroidFont ?: return null
            val slant = if (erofsFont.style == ComposeFontStyle.Italic) {
                AndroidFontStyle.FONT_SLANT_ITALIC
            } else {
                AndroidFontStyle.FONT_SLANT_UPRIGHT
            }
            // Duplicate the shared MappedByteBuffer so concurrent weight loads never race position/limit.
            val builder = AndroidGraphicsFont.Builder(erofsFont.buffer.duplicate())
                .setWeight(erofsFont.weight.weight)
                .setSlant(slant)
            val axes = erofsFont.variationSettings.settings
            if (axes.isNotEmpty()) {
                val density = Density(context)
                builder.setFontVariationSettings(
                    Array(axes.size) { index ->
                        val setting = axes[index]
                        FontVariationAxis(setting.axisName, setting.toVariationValue(density))
                    },
                )
            }
            val graphicsFont = builder.build()
            return Typeface.CustomFallbackBuilder(
                AndroidGraphicsFontFamily.Builder(graphicsFont).build(),
            )
                .setStyle(AndroidFontStyle(erofsFont.weight.weight, slant))
                .setSystemFallback(erofsFont.fallbackFamily)
                .build()
        }

        override suspend fun awaitLoad(context: Context, font: AndroidFont): Typeface? =
            loadBlocking(context, font)
    }
}
