package com.github.asl.rosetta.ui.theme

import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontVariation
import androidx.compose.ui.text.font.FontWeight
import com.github.asl.foundation.io.ErofsArchive
import java.io.InputStream

/**
 * Process-local font registry reading the single shared `assets/fonts.erofs` image for both
 * Jetpack Compose (offset-0 AppFuse [android.os.ParcelFileDescriptor] via [ErofsArchive]) and
 * Arcane WebView (`/__rosetta_fonts/` sequential streams).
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
        val regular = archive.getSharedEntryFd(HARMONY_REGULAR)
        val medium = archive.getSharedEntryFd(HARMONY_MEDIUM)
        val bold = archive.getSharedEntryFd(HARMONY_BOLD)
        FontFamily(
            Font(fileDescriptor = regular, weight = FontWeight.Thin),
            Font(fileDescriptor = regular, weight = FontWeight.ExtraLight),
            Font(fileDescriptor = regular, weight = FontWeight.Light),
            Font(fileDescriptor = regular, weight = FontWeight.Normal),
            Font(fileDescriptor = medium, weight = FontWeight.Medium),
            Font(fileDescriptor = bold, weight = FontWeight.SemiBold),
            Font(fileDescriptor = bold, weight = FontWeight.Bold),
            Font(fileDescriptor = bold, weight = FontWeight.ExtraBold),
            Font(fileDescriptor = bold, weight = FontWeight.Black),
        )
    }

    val mono: FontFamily by lazy {
        val variable = archive.getSharedEntryFd(JETBRAINS_MONO)
        FontFamily(
            Font(
                fileDescriptor = variable,
                weight = FontWeight.Normal,
                variationSettings = FontVariation.Settings(
                    FontVariation.weight(FontWeight.Normal.weight),
                ),
            ),
            Font(
                fileDescriptor = variable,
                weight = FontWeight.Medium,
                variationSettings = FontVariation.Settings(
                    FontVariation.weight(FontWeight.Medium.weight),
                ),
            ),
            Font(
                fileDescriptor = variable,
                weight = FontWeight.SemiBold,
                variationSettings = FontVariation.Settings(
                    FontVariation.weight(FontWeight.SemiBold.weight),
                ),
            ),
            Font(
                fileDescriptor = variable,
                weight = FontWeight.Bold,
                variationSettings = FontVariation.Settings(
                    FontVariation.weight(FontWeight.Bold.weight),
                ),
            ),
        )
    }

    fun openWebFontStream(erofsPath: String): InputStream = archive.openEntryStream(erofsPath)
}
