package com.github.rosetta.app

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color

/** Shared Material 3 theme and Rose-Plum color tokens for [MainActivity] and [DisplayActivity]. */
internal object RosettaTheme {
    @Immutable
    data class Tokens(
        val page: Color,
        val card: Color,
        val surfaceSubtle: Color,
        val ink: Color,
        val inkMuted: Color,
        val primary: Color,
        val onPrimary: Color,
        val border: Color,
        val borderStrong: Color,
        val skeletonBar: Color,
        val splashBackground: Color,
        val canvasBackdrop: Color,
        val scrim: Color,
        val dangerBg: Color,
        val dangerInk: Color,
        val success: Color,
        val warning: Color,
    )

    val lightTokens = Tokens(
        page = Color(0xFFFBECEF),
        card = Color(0xFFFFF8FA),
        surfaceSubtle = Color(0xFFF7E4EC),
        ink = Color(0xFF61354E),
        inkMuted = Color(0xFF723B5C),
        primary = Color(0xFFC2185B),
        onPrimary = Color(0xFFFFFFFF),
        border = Color(0xFFECC5D4),
        borderStrong = Color(0xFFE5B4C8),
        skeletonBar = Color(0x1261354E),
        splashBackground = Color(0xFFFAD2E8),
        canvasBackdrop = Color(0xFF18121E),
        scrim = Color(0x66241B2B),
        dangerBg = Color(0xFFFCE2EA),
        dangerInk = Color(0xFFB71C4A),
        success = Color(0xFF2E8B57),
        warning = Color(0xFFD98636),
    )

    val darkTokens = Tokens(
        page = Color(0xFF241B2B),
        card = Color(0xFF2E2336),
        surfaceSubtle = Color(0xFF3A2D44),
        ink = Color(0xFFFBECEF),
        inkMuted = Color(0xFFD7B6C7),
        primary = Color(0xFFFB639B),
        onPrimary = Color(0xFF241B2B),
        border = Color(0x24FAD2E8),
        borderStrong = Color(0x38FAD2E8),
        skeletonBar = Color(0x17FBECEF),
        splashBackground = Color(0xFFFAD2E8),
        canvasBackdrop = Color(0xFF140F19),
        scrim = Color(0x88100A14),
        dangerBg = Color(0xFF472130),
        dangerInk = Color(0xFFFF93B0),
        success = Color(0xFF4ADE80),
        warning = Color(0xFFFBBF24),
    )

    val oledTokens = Tokens(
        page = Color(0xFF000000),
        card = Color(0xFF121212),
        surfaceSubtle = Color(0xFF1F1F1F),
        ink = Color(0xFFFBECEF),
        inkMuted = Color(0xFFD7B6C7),
        primary = Color(0xFFFB639B),
        onPrimary = Color(0xFF000000),
        border = Color(0x33FAD2E8),
        borderStrong = Color(0x40FAD2E8),
        skeletonBar = Color(0x17FBECEF),
        splashBackground = Color(0xFFFAD2E8),
        canvasBackdrop = Color(0xFF000000),
        scrim = Color(0x99000000),
        dangerBg = Color(0xFF3A1824),
        dangerInk = Color(0xFFFF8AA8),
        success = Color(0xFF4ADE80),
        warning = Color(0xFFFBBF24),
    )

    private val LocalTokens = staticCompositionLocalOf { lightTokens }

    val tokens: Tokens
        @Composable
        get() = LocalTokens.current

    fun tokensFor(dark: Boolean, oled: Boolean): Tokens = when {
        oled -> oledTokens
        dark -> darkTokens
        else -> lightTokens
    }

    @Composable
    operator fun invoke(
        dark: Boolean = isSystemInDarkTheme(),
        oled: Boolean = false,
        content: @Composable () -> Unit,
    ) {
        val current = tokensFor(dark, oled)
        val colorScheme = if (dark || oled) {
            darkColorScheme(
                primary = current.primary,
                onPrimary = current.onPrimary,
                primaryContainer = current.surfaceSubtle,
                onPrimaryContainer = current.ink,
                secondary = current.primary,
                onSecondary = current.onPrimary,
                secondaryContainer = current.surfaceSubtle,
                onSecondaryContainer = current.ink,
                background = current.page,
                onBackground = current.ink,
                surface = current.card,
                onSurface = current.ink,
                surfaceVariant = current.surfaceSubtle,
                onSurfaceVariant = current.inkMuted,
                outline = current.borderStrong,
                outlineVariant = current.border,
                error = current.dangerInk,
                onError = current.onPrimary,
                errorContainer = current.dangerBg,
                onErrorContainer = current.dangerInk,
                surfaceContainerHighest = current.surfaceSubtle,
                surfaceContainerHigh = current.card,
                surfaceContainer = current.card,
                surfaceContainerLow = current.page,
                surfaceContainerLowest = current.page,
            )
        } else {
            lightColorScheme(
                primary = current.primary,
                onPrimary = current.onPrimary,
                primaryContainer = current.surfaceSubtle,
                onPrimaryContainer = current.ink,
                secondary = current.primary,
                onSecondary = current.onPrimary,
                secondaryContainer = current.surfaceSubtle,
                onSecondaryContainer = current.ink,
                background = current.page,
                onBackground = current.ink,
                surface = current.card,
                onSurface = current.ink,
                surfaceVariant = current.surfaceSubtle,
                onSurfaceVariant = current.inkMuted,
                outline = current.borderStrong,
                outlineVariant = current.border,
                error = current.dangerInk,
                onError = Color.White,
                errorContainer = current.dangerBg,
                onErrorContainer = current.dangerInk,
                surfaceContainerHighest = current.surfaceSubtle,
                surfaceContainerHigh = current.card,
                surfaceContainer = current.card,
                surfaceContainerLow = current.page,
                surfaceContainerLowest = current.page,
            )
        }
        CompositionLocalProvider(LocalTokens provides current) {
            MaterialTheme(colorScheme = colorScheme, content = content)
        }
    }
}
