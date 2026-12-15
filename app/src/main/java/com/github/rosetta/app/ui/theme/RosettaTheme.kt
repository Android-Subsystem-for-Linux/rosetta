package com.github.rosetta.app.ui.theme

import android.content.res.AssetManager
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.foundation.LocalIndication
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.interaction.InteractionSource
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.State
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.addOutline
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontVariation
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import com.github.rosetta.app.R

/**
 * Shared Material 3 theme, typography, concentric radius scale, and Rose-Plum color tokens
 * matching Arcane WebUI 1:1 on the dashboard and remote display.
 */
internal object RosettaTheme {
    @Immutable
    data class Tokens(
        val page: Color,
        val card: Color,
        val surfaceSubtle: Color,
        val ink: Color,
        val inkMuted: Color,
        val primary: Color,
        val primarySoft: Color,
        val onPrimary: Color,
        val border: Color,
        val borderStrong: Color,
        val topHighlight: Color,
        val skeletonBar: Color,
        val splashBackground: Color,
        val canvasBackdrop: Color,
        val glassDarkSurface: Color,
        val glassDarkBorder: Color,
        val glassDarkInk: Color,
        val glassDarkMuted: Color,
        val scrim: Color,
        val dangerBg: Color,
        val dangerInk: Color,
        val success: Color,
        val warning: Color,
    )

    /** Concentric corner radii matching Arcane's `--radius-{xs..4xl}` in CSS px (1px = 1dp). */
    object Shapes {
        val xs = RoundedCornerShape(6.dp)
        val sm = RoundedCornerShape(8.dp)
        val md = RoundedCornerShape(10.dp)
        val lg = RoundedCornerShape(12.dp)
        val xl = RoundedCornerShape(16.dp)
        val xxl = RoundedCornerShape(20.dp)
        val xxxl = RoundedCornerShape(26.dp)
        val pill = RoundedCornerShape(999.dp)
    }

    private const val HARMONY_FONT_DIR = "fonts/harmonyos-sans"

    @Volatile
    private var cachedSansFontFamily: FontFamily? = null

    private fun sansFontFamily(assets: AssetManager): FontFamily =
        cachedSansFontFamily ?: synchronized(this) {
            cachedSansFontFamily ?: FontFamily(
                Font("$HARMONY_FONT_DIR/HarmonyOS_Sans_SC_Thin.ttf", assets, FontWeight.Thin),
                Font("$HARMONY_FONT_DIR/HarmonyOS_Sans_SC_Thin.ttf", assets, FontWeight.ExtraLight),
                Font("$HARMONY_FONT_DIR/HarmonyOS_Sans_SC_Light.ttf", assets, FontWeight.Light),
                Font("$HARMONY_FONT_DIR/HarmonyOS_Sans_SC_Regular.ttf", assets, FontWeight.Normal),
                Font("$HARMONY_FONT_DIR/HarmonyOS_Sans_SC_Medium.ttf", assets, FontWeight.Medium),
                Font("$HARMONY_FONT_DIR/HarmonyOS_Sans_SC_Bold.ttf", assets, FontWeight.SemiBold),
                Font("$HARMONY_FONT_DIR/HarmonyOS_Sans_SC_Bold.ttf", assets, FontWeight.Bold),
                Font("$HARMONY_FONT_DIR/HarmonyOS_Sans_SC_Black.ttf", assets, FontWeight.ExtraBold),
                Font("$HARMONY_FONT_DIR/HarmonyOS_Sans_SC_Black.ttf", assets, FontWeight.Black),
            ).also { cachedSansFontFamily = it }
        }

    private val LocalSansFontFamily = staticCompositionLocalOf<FontFamily> { FontFamily.SansSerif }

    val SansFontFamily: FontFamily
        @Composable
        get() = LocalSansFontFamily.current

    val MonoFontFamily: FontFamily = FontFamily(
        Font(
            resId = R.font.jetbrains_mono,
            weight = FontWeight.Normal,
            variationSettings = FontVariation.Settings(
                FontVariation.weight(FontWeight.Normal.weight),
            ),
        ),
        Font(
            resId = R.font.jetbrains_mono,
            weight = FontWeight.Medium,
            variationSettings = FontVariation.Settings(
                FontVariation.weight(FontWeight.Medium.weight),
            ),
        ),
        Font(
            resId = R.font.jetbrains_mono,
            weight = FontWeight.SemiBold,
            variationSettings = FontVariation.Settings(
                FontVariation.weight(FontWeight.SemiBold.weight),
            ),
        ),
        Font(
            resId = R.font.jetbrains_mono,
            weight = FontWeight.Bold,
            variationSettings = FontVariation.Settings(
                FontVariation.weight(FontWeight.Bold.weight),
            ),
        ),
    )

    private fun buildTypography(sans: FontFamily): Typography = Typography(
        headlineSmall = TextStyle(
            fontFamily = sans,
            fontWeight = FontWeight.Bold,
            fontSize = 22.sp,
            lineHeight = 28.sp,
            letterSpacing = (-0.02).em,
        ),
        titleLarge = TextStyle(
            fontFamily = sans,
            fontWeight = FontWeight.SemiBold,
            fontSize = 19.sp,
            lineHeight = 25.sp,
            letterSpacing = (-0.015).em,
        ),
        titleMedium = TextStyle(
            fontFamily = sans,
            fontWeight = FontWeight.SemiBold,
            fontSize = 16.sp,
            lineHeight = 22.sp,
            letterSpacing = (-0.01).em,
        ),
        titleSmall = TextStyle(
            fontFamily = sans,
            fontWeight = FontWeight.SemiBold,
            fontSize = 14.sp,
            lineHeight = 20.sp,
        ),
        bodyLarge = TextStyle(
            fontFamily = sans,
            fontWeight = FontWeight.Normal,
            fontSize = 15.sp,
            lineHeight = 22.sp,
        ),
        bodyMedium = TextStyle(
            fontFamily = sans,
            fontWeight = FontWeight.Normal,
            fontSize = 14.sp,
            lineHeight = 20.sp,
        ),
        bodySmall = TextStyle(
            fontFamily = sans,
            fontWeight = FontWeight.Normal,
            fontSize = 12.sp,
            lineHeight = 17.sp,
        ),
        labelLarge = TextStyle(
            fontFamily = sans,
            fontWeight = FontWeight.Medium,
            fontSize = 14.sp,
            lineHeight = 20.sp,
        ),
        labelMedium = TextStyle(
            fontFamily = sans,
            fontWeight = FontWeight.Medium,
            fontSize = 12.sp,
            lineHeight = 16.sp,
        ),
        labelSmall = TextStyle(
            fontFamily = sans,
            fontWeight = FontWeight.Medium,
            fontSize = 11.sp,
            lineHeight = 14.sp,
        ),
    )

    val lightTokens = Tokens(
        page = Color(0xFFFBECEF),
        card = Color(0xFFFFF8FA),
        surfaceSubtle = Color(0xFFF5DEE6),
        ink = Color(0xFF61354E),
        inkMuted = Color(0xFF723B5C),
        primary = Color(0xFFC2185B),
        primarySoft = Color(0x1EC2185B),
        onPrimary = Color(0xFFFFFFFF),
        border = Color(0xFFECC5D4),
        borderStrong = Color(0xFFE5B4C8),
        topHighlight = Color(0xB8FFFFFF),
        skeletonBar = Color(0x1261354E),
        splashBackground = Color(0xFFFAD2E8),
        canvasBackdrop = Color(0xFF140F19),
        glassDarkSurface = Color(0xEA221A2A),
        glassDarkBorder = Color(0x2EFAD2E8),
        glassDarkInk = Color(0xFFFBECEF),
        glassDarkMuted = Color(0xFFD7B6C7),
        scrim = Color(0x66241B2B),
        dangerBg = Color(0xFFFCE2EA),
        dangerInk = Color(0xFFB71C4A),
        success = Color(0xFF2E8B57),
        warning = Color(0xFFEC972A),
    )

    val darkTokens = Tokens(
        page = Color(0xFF241B2B),
        card = Color(0xFF2E2336),
        surfaceSubtle = Color(0xFF35283E),
        ink = Color(0xFFFBECEF),
        inkMuted = Color(0xFFD7B6C7),
        primary = Color(0xFFFB639B),
        primarySoft = Color(0x24FB639B),
        onPrimary = Color(0xFF241B2B),
        border = Color(0x24FAD2E8),
        borderStrong = Color(0x38FAD2E8),
        topHighlight = Color(0x14FFFFFF),
        skeletonBar = Color(0x17FBECEF),
        splashBackground = Color(0xFFFAD2E8),
        canvasBackdrop = Color(0xFF140F19),
        glassDarkSurface = Color(0xEA221A2A),
        glassDarkBorder = Color(0x2EFAD2E8),
        glassDarkInk = Color(0xFFFBECEF),
        glassDarkMuted = Color(0xFFD7B6C7),
        scrim = Color(0x8F100A14),
        dangerBg = Color(0xFF472130),
        dangerInk = Color(0xFFFF93B0),
        success = Color(0xFF4ADE80),
        warning = Color(0xFFFBBF24),
    )

    val oledTokens = Tokens(
        page = Color(0xFF000000),
        card = Color(0xFF110E14),
        surfaceSubtle = Color(0xFF1A1520),
        ink = Color(0xFFFBECEF),
        inkMuted = Color(0xFFD7B6C7),
        primary = Color(0xFFFB639B),
        primarySoft = Color(0x29FB639B),
        onPrimary = Color(0xFF000000),
        border = Color(0x2EFAD2E8),
        borderStrong = Color(0x42FAD2E8),
        topHighlight = Color(0x1AFFFFFF),
        skeletonBar = Color(0x17FBECEF),
        splashBackground = Color(0xFFFAD2E8),
        canvasBackdrop = Color(0xFF000000),
        glassDarkSurface = Color(0xEE110E14),
        glassDarkBorder = Color(0x36FAD2E8),
        glassDarkInk = Color(0xFFFBECEF),
        glassDarkMuted = Color(0xFFD7B6C7),
        scrim = Color(0xAD000000),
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

    /** Floating card/sheet materiality matching WebUI `--shadow-surface-float` + specular top edge. */
    fun Modifier.elevatedSurface(
        shape: Shape,
        backgroundColor: Color,
        borderColor: Color,
        topHighlightColor: Color,
        elevation: Dp = 12.dp,
    ): Modifier = this
        .shadow(elevation = elevation, shape = shape, clip = false)
        .background(backgroundColor, shape)
        .border(1.dp, borderColor, shape)
        .drawWithContent {
            drawContent()
            val outline = shape.createOutline(size, layoutDirection, this)
            val clip = Path().apply { addOutline(outline) }
            val inset = 16.dp.toPx().coerceAtMost(size.width * 0.25f)
            clipPath(clip) {
                drawLine(
                    color = topHighlightColor,
                    start = Offset(inset, 1.dp.toPx()),
                    end = Offset(size.width - inset, 1.dp.toPx()),
                    strokeWidth = 1.dp.toPx(),
                )
            }
        }

    /**
     * Spring press-scale state mirroring WebUI `active:scale-98` / `active:scale-96`.
     * Pair with [scaleOf] so animation ticks stay in the graphics-layer phase without recomposing.
     */
    @Composable
    private fun rememberPressScale(
        interactionSource: InteractionSource,
        pressedScale: Float = 0.975f,
    ): State<Float> {
        val pressed by interactionSource.collectIsPressedAsState()
        return animateFloatAsState(
            targetValue = if (pressed) pressedScale else 1f,
            animationSpec = spring(dampingRatio = 0.72f, stiffness = 900f),
            label = "tactile_press_scale",
        )
    }

    /** Applies [scale] in the graphics-layer phase without triggering recomposition. */
    fun Modifier.scaleOf(scale: State<Float>): Modifier = graphicsLayer {
        val s = scale.value
        scaleX = s
        scaleY = s
    }

    /**
     * Tactile press-scale + ripple clickable modifier for a clipped surface.
     * Keeps animated scale reads strictly inside [scaleOf]'s `graphicsLayer` draw phase.
     */
    @Composable
    fun pressableSurface(
        shape: Shape,
        backgroundColor: Color,
        modifier: Modifier = Modifier,
        borderColor: Color? = null,
        pressedScale: Float = 0.975f,
        key: Any? = Unit,
        role: Role = Role.Button,
        selected: Boolean? = null,
        contentDescription: String? = null,
        onClick: () -> Unit,
    ): Modifier {
        val interaction = remember(key) { MutableInteractionSource() }
        val scale = rememberPressScale(interaction, pressedScale)
        val bordered = if (borderColor != null) {
            Modifier.border(1.dp, borderColor, shape)
        } else {
            Modifier
        }
        val semanticMod = if (selected != null || contentDescription != null) {
            Modifier.semantics {
                selected?.let { this.selected = it }
                contentDescription?.let { this.contentDescription = it }
            }
        } else {
            Modifier
        }
        return modifier
            .scaleOf(scale)
            .clip(shape)
            .background(backgroundColor)
            .then(bordered)
            .then(semanticMod)
            .clickable(
                interactionSource = interaction,
                indication = LocalIndication.current,
                role = role,
                onClick = onClick,
            )
    }

    /** Crisp 4dp × 40dp bottom-sheet drag handle with swipe-down dismiss gesture. */
    @Composable
    fun SheetDragHandle(modifier: Modifier = Modifier, onDismiss: (() -> Unit)? = null) {
        val pill = @Composable {
            Box(
                modifier = Modifier
                    .width(40.dp)
                    .height(4.dp)
                    .background(tokens.ink.copy(alpha = 0.20f), Shapes.pill),
            )
        }
        if (onDismiss == null) {
            Box(modifier = modifier) { pill() }
            return
        }
        Box(
            modifier = modifier
                .fillMaxWidth()
                .pointerInput(onDismiss) {
                    val thresholdPx = 36.dp.toPx()
                    var dragged = 0f
                    detectVerticalDragGestures(
                        onDragStart = { dragged = 0f },
                        onDragCancel = { dragged = 0f },
                        onDragEnd = {
                            if (dragged >= thresholdPx) onDismiss()
                            dragged = 0f
                        },
                        onVerticalDrag = { _, dragAmount ->
                            if (dragAmount > 0f) dragged += dragAmount
                        },
                    )
                }
                .padding(top = 2.dp, bottom = 10.dp),
            contentAlignment = Alignment.Center,
        ) {
            pill()
        }
    }

    @Composable
    operator fun invoke(
        dark: Boolean = isSystemInDarkTheme(),
        oled: Boolean = false,
        content: @Composable () -> Unit,
    ) {
        val current = tokensFor(dark, oled)
        val baseScheme = if (dark || oled) darkColorScheme() else lightColorScheme()
        val colorScheme = baseScheme.copy(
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
        val assets = LocalContext.current.applicationContext.assets
        val sans = remember(assets) { sansFontFamily(assets) }
        val typography = remember(sans) { buildTypography(sans) }
        CompositionLocalProvider(
            LocalTokens provides current,
            LocalSansFontFamily provides sans,
        ) {
            MaterialTheme(
                colorScheme = colorScheme,
                typography = typography,
                content = content,
            )
        }
    }
}
