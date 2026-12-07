package com.github.rosetta.app

import android.animation.ValueAnimator
import android.content.ClipData
import android.content.ClipboardManager
import android.graphics.RectF
import android.os.Build
import android.widget.Toast
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.Image
import androidx.compose.foundation.LocalIndication
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.wrapContentSize
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State as ComposeState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.RoundRect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Outline
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.layout
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.layout.positionInRoot
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTag
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.graphics.Insets
import com.github.rosetta.app.RosettaTheme.scaleOf
import java.text.NumberFormat
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/** Launch and restore status capsule: avatar, stage, progress line, and expandable error card. */
internal object DashboardStatusCapsule {
    const val TAG_CAPSULE = "rosetta_status_capsule"
    const val TAG_FAILURE_DETAILS = "rosetta_failure_details"
    const val TAG_RETRY_BUTTON = "rosetta_retry_button"

    private const val ROW_HEIGHT_DP = 56f
    private const val AVATAR_SIZE_DP = 54f
    private const val TEXT_FADE_MS = 60
    private const val RESIZE_MS = 240
    private const val HINT_IN_DELAY_MS = 60
    private const val HINT_IN_MS = 180
    private const val HINT_OUT_MS = 96
    private const val SWEEP_MS = 1_400
    private val StandardEasing = CubicBezierEasing(0.2f, 0f, 0f, 1f)
    private val AccelerateDecelerate = CubicBezierEasing(0.42f, 0f, 0.58f, 1f)
    private val ActionShape = RosettaTheme.Shapes.lg
    private val DetailsShape = RosettaTheme.Shapes.lg

    @Immutable
    data class Failure(val stageText: String, val detail: String)

    @Immutable
    data class State(
        val statusLabel: String = "",
        val hint: String? = null,
        val fraction: Float? = null,
        val busy: Boolean = true,
        val failure: Failure? = null,
    )

    @Immutable
    data class Placement(val leftPx: Int, val bottomMarginPx: Int, val widthPx: Int)

    fun computePlacement(windowWidthPx: Int, density: Float, insets: Insets): Placement {
        val windowWidthDp = windowWidthPx / density.coerceAtLeast(1f)
        val marginPx = (24f * density).roundToInt()
        val navGapPx = (10f * density).roundToInt()
        if (windowWidthDp < 600f) {
            val widthPx = min(windowWidthPx * 0.98f, 448f * density).roundToInt().coerceAtLeast(1)
            val leftPx = (windowWidthPx - widthPx) / 2
            val bottomPx = max(marginPx, insets.bottom + navGapPx)
            return Placement(leftPx, bottomPx, widthPx)
        }
        val gapPx = (8f * density).roundToInt()
        val sidebarDp = if (windowWidthDp >= 840f) 288f else 64f
        val leftBound = insets.left + (sidebarDp * density).roundToInt()
        val rightBound = windowWidthPx - insets.right - gapPx
        val widthPx = min((360f * density).roundToInt(), rightBound - leftBound - marginPx * 2)
            .coerceAtLeast(1)
        val leftPx = (leftBound + rightBound) / 2 - widthPx / 2
        val statusBarPx = (32f * density).roundToInt()
        val bottomPx = insets.bottom + statusBarPx + gapPx + marginPx
        return Placement(leftPx, bottomPx, widthPx)
    }

    private data class RevealShape(val width: Float, val height: Float, val radius: Float) :
        Shape {
        override fun createOutline(
            size: Size,
            layoutDirection: LayoutDirection,
            density: Density,
        ): Outline = Outline.Rounded(
            RoundRect(
                left = 0f,
                top = 0f,
                right = width.coerceAtLeast(1f),
                bottom = height.coerceAtLeast(1f),
                cornerRadius = CornerRadius(radius, radius),
            ),
        )
    }

    private fun resolveRevealBounds(
        size: Size,
        rowHeightPx: Float,
        baseRadiusPx: Float,
        reveal: Float,
        morphTarget: RectF?,
        morphTargetRadiusPx: Float,
        morphProgress: Float,
    ): RevealShape {
        val mp = if (morphTarget != null) morphProgress.coerceIn(0f, 1f) else 0f
        val rev = if (morphTarget != null && mp > 0f) 1f else reveal.coerceIn(0f, 1f)
        val shownW = if (rev >= 1f) size.width else rowHeightPx + (size.width - rowHeightPx) * rev
        val shownH = if (rev >= 1f) size.height else rowHeightPx + (size.height - rowHeightPx) * rev
        val rawCorner = if (morphTarget != null && mp > 0f) {
            lerp(baseRadiusPx, morphTargetRadiusPx, mp)
        } else {
            baseRadiusPx
        }
        return RevealShape(shownW, shownH, min(rawCorner, shownH / 2f))
    }

    @Composable
    fun Content(
        state: State,
        windowWidthPx: Int,
        windowHeightPx: Int,
        insets: Insets,
        visible: Boolean,
        ready: Boolean,
        capsuleAlpha: () -> Float,
        reveal: () -> Float,
        contentAlpha: () -> Float,
        avatarAlpha: () -> Float,
        morphTarget: RectF?,
        morphTargetRadiusPx: Float,
        morphProgress: () -> Float,
        onAvatarLayout: (center: Offset, sizePx: Int) -> Unit,
        onRetry: () -> Unit,
        modifier: Modifier = Modifier,
    ) {
        if (!visible || windowWidthPx <= 0 || windowHeightPx <= 0) return
        val density = LocalDensity.current
        val tokens = RosettaTheme.tokens
        val placement = computePlacement(windowWidthPx, density.density, insets)
        val rowHeightPx = with(density) { ROW_HEIGHT_DP.dp.toPx() }
        val baseRadiusPx = min(with(density) { 26.dp.toPx() }, rowHeightPx / 2f)
        val baseShape = remember(baseRadiusPx) { RoundedCornerShape(baseRadiusPx) }
        val strokePx = density.density.coerceAtLeast(1f)
        val animatorsOn = ValueAnimator.areAnimatorsEnabled()
        val canAnimate = ready && animatorsOn

        val runSweep = ready && state.busy && state.fraction == null && animatorsOn
        val sweepState: ComposeState<Float>? = if (runSweep) {
            val transition = rememberInfiniteTransition(label = "capsule_sweep")
            transition.animateFloat(
                initialValue = 0f,
                targetValue = 1f,
                animationSpec = infiniteRepeatable(
                    animation = tween(durationMillis = SWEEP_MS, easing = AccelerateDecelerate),
                    repeatMode = RepeatMode.Restart,
                ),
                label = "sweep_progress",
            )
        } else {
            null
        }

        val wantFailure = state.failure != null
        val wantHint = state.hint != null && !wantFailure
        var renderedHint by remember { mutableStateOf(state.hint.takeIf { !wantFailure }) }
        var renderedFailure by remember { mutableStateOf(state.failure) }
        var measuredHintH by remember { mutableIntStateOf(0) }
        var measuredFailureH by remember { mutableIntStateOf(0) }
        if (wantFailure && renderedFailure != state.failure) {
            renderedFailure = state.failure
            renderedHint = null
            measuredHintH = 0
        } else if (wantHint && renderedHint != state.hint) {
            renderedHint = state.hint
        }

        val pendingMeasure =
            (wantFailure && measuredFailureH == 0) || (wantHint && measuredHintH == 0)
        val targetHeightPx = when {
            wantFailure && measuredFailureH > 0 -> rowHeightPx + measuredFailureH
            wantHint && measuredHintH > 0 -> rowHeightPx + measuredHintH
            else -> rowHeightPx
        }
        val animatedHeight = remember { Animatable(rowHeightPx) }
        var heightInitialized by remember { mutableStateOf(false) }
        val hintAlpha = remember { Animatable(if (wantHint) 1f else 0f) }

        LaunchedEffect(wantHint, canAnimate) {
            if (!canAnimate) {
                hintAlpha.snapTo(if (wantHint) 1f else 0f)
            } else if (wantHint) {
                hintAlpha.animateTo(
                    targetValue = 1f,
                    animationSpec = tween(
                        durationMillis = HINT_IN_MS,
                        delayMillis = HINT_IN_DELAY_MS,
                        easing = StandardEasing,
                    ),
                )
            } else {
                hintAlpha.animateTo(
                    targetValue = 0f,
                    animationSpec = tween(durationMillis = HINT_OUT_MS),
                )
            }
        }

        LaunchedEffect(targetHeightPx, pendingMeasure, wantHint, wantFailure, canAnimate) {
            if (pendingMeasure) return@LaunchedEffect
            if (!heightInitialized || !canAnimate) {
                animatedHeight.snapTo(targetHeightPx)
                heightInitialized = true
            } else if (abs(animatedHeight.value - targetHeightPx) >= 0.5f) {
                animatedHeight.animateTo(
                    targetValue = targetHeightPx,
                    animationSpec = tween(durationMillis = RESIZE_MS, easing = StandardEasing),
                )
            }
            if (!wantHint) {
                renderedHint = null
                measuredHintH = 0
            }
            if (!wantFailure) {
                renderedFailure = null
                measuredFailureH = 0
            }
        }

        val naturalWidthDp = with(density) { placement.widthPx.toDp() }

        Layout(
            content = {
                Box(
                    modifier = Modifier
                        .semantics { testTag = TAG_CAPSULE }
                        .graphicsLayer {
                            val a = capsuleAlpha()
                            val bounds = resolveRevealBounds(
                                size = size,
                                rowHeightPx = rowHeightPx,
                                baseRadiusPx = baseRadiusPx,
                                reveal = reveal(),
                                morphTarget = morphTarget,
                                morphTargetRadiusPx = morphTargetRadiusPx,
                                morphProgress = morphProgress(),
                            )
                            alpha = a
                            shadowElevation = if (a > 0f) 6.dp.toPx() else 0f
                            shape = if (abs(bounds.width - size.width) < 0.01f &&
                                abs(bounds.height - size.height) < 0.01f &&
                                abs(bounds.radius - baseRadiusPx) < 0.01f
                            ) {
                                baseShape
                            } else {
                                bounds
                            }
                            clip = true
                        }
                        .background(tokens.card)
                        .drawBehind {
                            val bounds = resolveRevealBounds(
                                size = size,
                                rowHeightPx = rowHeightPx,
                                baseRadiusPx = baseRadiusPx,
                                reveal = reveal(),
                                morphTarget = morphTarget,
                                morphTargetRadiusPx = morphTargetRadiusPx,
                                morphProgress = morphProgress(),
                            )
                            val half = strokePx / 2f
                            drawRoundRect(
                                color = tokens.borderStrong,
                                topLeft = Offset(half, half),
                                size = Size(
                                    (bounds.width - strokePx).coerceAtLeast(0f),
                                    (bounds.height - strokePx).coerceAtLeast(0f),
                                ),
                                cornerRadius = CornerRadius(bounds.radius, bounds.radius),
                                style = Stroke(width = strokePx),
                            )
                            val inset = min(bounds.radius, bounds.width * 0.25f)
                            if (bounds.width > inset * 2f) {
                                drawLine(
                                    color = tokens.topHighlight,
                                    start = Offset(inset, strokePx),
                                    end = Offset(bounds.width - inset, strokePx),
                                    strokeWidth = strokePx,
                                )
                            }
                        },
                ) {
                    Column(
                        modifier = Modifier
                            .wrapContentSize(align = Alignment.TopStart, unbounded = true)
                            .width(naturalWidthDp),
                    ) {
                        CapsuleTopRow(
                            state = state,
                            animateText = canAnimate,
                            liveAnnouncement = ready,
                            contentAlpha = contentAlpha,
                            avatarAlpha = avatarAlpha,
                            onAvatarLayout = onAvatarLayout,
                        )
                        val hintText = renderedHint
                        if (hintText != null) {
                            CapsuleHint(
                                text = hintText,
                                contentAlpha = contentAlpha,
                                hintAlpha = { hintAlpha.value },
                                onHeightMeasured = { measuredHintH = it },
                            )
                        }
                        val failure = renderedFailure
                        if (failure != null) {
                            CapsuleFailureBody(
                                statusLabel = state.statusLabel,
                                failure = failure,
                                contentAlpha = contentAlpha,
                                onRetry = onRetry,
                                onHeightMeasured = { measuredFailureH = it },
                            )
                        }
                    }
                    if (state.busy) {
                        Box(
                            modifier = Modifier
                                .align(Alignment.BottomStart)
                                .fillMaxWidth()
                                .height(2.5.dp)
                                .graphicsLayer {}
                                .drawBehind {
                                    val pColor = tokens.primary.copy(
                                        alpha = contentAlpha().coerceIn(0f, 1f),
                                    )
                                    val share = state.fraction
                                    if (share != null) {
                                        drawRect(
                                            color = pColor,
                                            topLeft = Offset.Zero,
                                            size = Size(
                                                size.width * share.coerceIn(0f, 1f),
                                                size.height,
                                            ),
                                        )
                                    } else if (sweepState != null) {
                                        val seg = size.width * 0.32f
                                        val x = -seg + (size.width + seg) * sweepState.value
                                        drawRect(
                                            color = pColor,
                                            topLeft = Offset(x, 0f),
                                            size = Size(seg, size.height),
                                        )
                                    }
                                },
                        )
                    }
                }
            },
            modifier = modifier.fillMaxSize(),
        ) { measurables, constraints ->
            val baseH = animatedHeight.value.coerceAtLeast(rowHeightPx)
            val mp = if (morphTarget != null) morphProgress().coerceIn(0f, 1f) else 0f

            val natLeft = placement.leftPx.toFloat()
            val natBottom = (windowHeightPx - placement.bottomMarginPx).toFloat()
            val natTop = natBottom - baseH
            val natRight = natLeft + placement.widthPx

            val targetLeft: Int
            val targetTop: Int
            val boxW: Int
            val boxH: Int
            if (morphTarget != null && mp > 0f) {
                targetLeft = lerp(natLeft, morphTarget.left, mp).roundToInt()
                targetTop = lerp(natTop, morphTarget.top, mp).roundToInt()
                val right = lerp(natRight, morphTarget.right, mp).roundToInt()
                val bottom = lerp(natBottom, morphTarget.bottom, mp).roundToInt()
                boxW = (right - targetLeft).coerceAtLeast(1)
                boxH = (bottom - targetTop).coerceAtLeast(1)
            } else {
                boxW = placement.widthPx.coerceAtLeast(1)
                boxH = baseH.roundToInt().coerceAtLeast(1)
                targetLeft = placement.leftPx
                targetTop = natTop.roundToInt()
            }
            val placeable = measurables.single().measure(Constraints.fixed(boxW, boxH))
            layout(constraints.maxWidth, constraints.maxHeight) {
                placeable.place(targetLeft, targetTop)
            }
        }
    }

    @Composable
    private fun CapsuleTopRow(
        state: State,
        animateText: Boolean,
        liveAnnouncement: Boolean,
        contentAlpha: () -> Float,
        avatarAlpha: () -> Float,
        onAvatarLayout: (center: Offset, sizePx: Int) -> Unit,
    ) {
        val tokens = RosettaTheme.tokens
        val percentFormat = remember { NumberFormat.getPercentInstance() }
        val percentText = state.fraction?.let { percentFormat.format(it) }
        val announcedTenth = state.fraction?.let { (it * 10f).toInt() }
        val statusAnnouncement = if (announcedTenth != null) {
            val spokenPercent = remember(announcedTenth) {
                percentFormat.format(announcedTenth / 10.0)
            }
            stringResource(R.string.status_image_progress, state.statusLabel, spokenPercent)
        } else {
            state.statusLabel
        }

        Row(
            modifier = Modifier
                .fillMaxWidth()
                .height(ROW_HEIGHT_DP.dp)
                .padding(end = 18.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Image(
                painter = painterResource(R.drawable.mascot_splash_still),
                contentDescription = null,
                contentScale = ContentScale.Fit,
                modifier = Modifier
                    .padding(start = 1.dp)
                    .size(AVATAR_SIZE_DP.dp)
                    .onGloballyPositioned { coords ->
                        val pos = coords.positionInRoot()
                        val sz = coords.size
                        if (sz.width > 0 && sz.height > 0) {
                            onAvatarLayout(
                                Offset(pos.x + sz.width / 2f, pos.y + sz.height / 2f),
                                sz.width,
                            )
                        }
                    }
                    .graphicsLayer { alpha = avatarAlpha() },
            )
            Box(
                modifier = Modifier
                    .weight(1f)
                    .padding(start = 4.dp)
                    .graphicsLayer { alpha = contentAlpha() }
                    .semantics {
                        if (liveAnnouncement) {
                            liveRegion = LiveRegionMode.Polite
                            contentDescription = statusAnnouncement
                        }
                    },
            ) {
                AnimatedContent(
                    targetState = state.statusLabel,
                    transitionSpec = {
                        if (animateText) {
                            fadeIn(tween(TEXT_FADE_MS, delayMillis = TEXT_FADE_MS)) togetherWith
                                fadeOut(tween(TEXT_FADE_MS))
                        } else {
                            EnterTransition.None togetherWith ExitTransition.None
                        }
                    },
                    label = "capsule_status",
                ) { label ->
                    Text(
                        text = label,
                        color = tokens.ink,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
            if (percentText != null) {
                Text(
                    text = percentText,
                    color = tokens.inkMuted,
                    style = TextStyle(
                        fontFamily = RosettaTheme.MonoFontFamily,
                        fontSize = 13.5.sp,
                        fontWeight = FontWeight.Medium,
                        fontFeatureSettings = "tnum",
                    ),
                    modifier = Modifier
                        .padding(start = 8.dp)
                        .graphicsLayer { alpha = contentAlpha() },
                )
            }
        }
    }

    @Composable
    private fun CapsuleHint(
        text: String,
        contentAlpha: () -> Float,
        hintAlpha: () -> Float,
        onHeightMeasured: (Int) -> Unit,
    ) {
        val tokens = RosettaTheme.tokens
        Text(
            text = text,
            color = tokens.inkMuted,
            fontSize = 13.sp,
            modifier = Modifier
                .fillMaxWidth()
                .layout { measurable, constraints ->
                    val overlap = 8.dp.roundToPx()
                    val placeable = measurable.measure(constraints)
                    val height = (placeable.height - overlap).coerceAtLeast(0)
                    layout(placeable.width, height) {
                        placeable.placeRelative(0, -overlap)
                    }
                }
                .onSizeChanged { onHeightMeasured(it.height) }
                .padding(start = 59.dp, end = 18.dp, bottom = 14.dp)
                .graphicsLayer { alpha = contentAlpha() * hintAlpha() },
        )
    }

    @Composable
    private fun CapsuleFailureBody(
        statusLabel: String,
        failure: Failure,
        contentAlpha: () -> Float,
        onRetry: () -> Unit,
        onHeightMeasured: (Int) -> Unit,
    ) {
        val context = LocalContext.current
        val tokens = RosettaTheme.tokens
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .onSizeChanged { onHeightMeasured(it.height) }
                .padding(start = 18.dp, end = 18.dp, bottom = 16.dp)
                .graphicsLayer { alpha = contentAlpha() },
        ) {
            Text(
                text = failure.stageText,
                color = tokens.ink,
                fontSize = 14.sp,
            )
            Spacer(Modifier.height(10.dp))
            SelectionContainer {
                Text(
                    text = failure.detail,
                    color = tokens.ink,
                    fontFamily = RosettaTheme.MonoFontFamily,
                    fontSize = 12.sp,
                    lineHeight = 17.sp,
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(max = 152.dp)
                        .background(tokens.page, DetailsShape)
                        .border(1.dp, tokens.border, DetailsShape)
                        .verticalScroll(rememberScrollState())
                        .padding(12.dp)
                        .semantics { testTag = TAG_FAILURE_DETAILS },
                )
            }
            Spacer(Modifier.height(14.dp))
            val copyInteraction = remember { MutableInteractionSource() }
            val retryInteraction = remember { MutableInteractionSource() }
            val copyScale = RosettaTheme.rememberPressScale(copyInteraction)
            val retryScale = RosettaTheme.rememberPressScale(retryInteraction)
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.End,
            ) {
                Box(
                    modifier = Modifier
                        .scaleOf(copyScale)
                        .defaultMinSize(minHeight = 40.dp)
                        .clip(ActionShape)
                        .background(tokens.surfaceSubtle)
                        .border(1.dp, tokens.border, ActionShape)
                        .clickable(
                            interactionSource = copyInteraction,
                            indication = LocalIndication.current,
                        ) {
                            val full = "${failure.stageText}\n${failure.detail}"
                            context.getSystemService(ClipboardManager::class.java)
                                .setPrimaryClip(ClipData.newPlainText(statusLabel, full))
                            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
                                Toast.makeText(
                                    context,
                                    R.string.details_copied,
                                    Toast.LENGTH_SHORT,
                                ).show()
                            }
                        }
                        .padding(horizontal = 16.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = stringResource(R.string.action_copy_details),
                        color = tokens.ink,
                        fontSize = 13.5.sp,
                        fontWeight = FontWeight.Medium,
                    )
                }
                Spacer(Modifier.width(8.dp))
                Box(
                    modifier = Modifier
                        .scaleOf(retryScale)
                        .defaultMinSize(minHeight = 40.dp)
                        .clip(ActionShape)
                        .background(tokens.primary)
                        .clickable(
                            interactionSource = retryInteraction,
                            indication = LocalIndication.current,
                            onClick = onRetry,
                        )
                        .padding(horizontal = 18.dp)
                        .semantics { testTag = TAG_RETRY_BUTTON },
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = stringResource(R.string.action_retry),
                        color = tokens.onPrimary,
                        fontSize = 13.5.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
            }
        }
    }

    private fun lerp(from: Float, to: Float, t: Float): Float = from + (to - from) * t
}
