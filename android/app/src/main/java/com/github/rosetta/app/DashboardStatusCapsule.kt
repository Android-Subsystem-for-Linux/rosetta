package com.github.rosetta.app

import android.animation.ValueAnimator
import android.content.ClipData
import android.content.ClipboardManager
import android.graphics.RectF
import android.os.Build
import android.widget.Toast
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.animateContentSize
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
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.RoundRect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Outline
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.ContentScale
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
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.graphics.Insets
import java.text.NumberFormat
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
    private const val SWEEP_MS = 1_400
    private val StandardEasing = CubicBezierEasing(0.2f, 0f, 0f, 1f)
    private val AccelerateDecelerate = CubicBezierEasing(0.42f, 0f, 0.58f, 1f)
    private val ActionShape = RoundedCornerShape(20.dp)
    private val DetailsShape = RoundedCornerShape(12.dp)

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

    data class Placement(val leftPx: Int, val bottomMarginPx: Int, val widthPx: Int)

    fun computePlacement(windowWidthPx: Int, density: Float, insets: Insets): Placement {
        val windowWidthDp = windowWidthPx / density.coerceAtLeast(1f)
        val marginPx = (24f * density).roundToInt()
        if (windowWidthDp < 600f) {
            val widthPx = min(windowWidthPx * 0.98f, 448f * density).roundToInt().coerceAtLeast(1)
            val leftPx = (windowWidthPx - widthPx) / 2
            val bottomPx = max(marginPx, insets.bottom)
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

    @Composable
    fun Content(
        state: State,
        windowWidthPx: Int,
        windowHeightPx: Int,
        insets: Insets,
        visible: Boolean,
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
        val context = LocalContext.current
        val density = LocalDensity.current
        val tokens = RosettaTheme.tokens
        val placement = computePlacement(windowWidthPx, density.density, insets)
        var measuredHeightPx by remember {
            mutableIntStateOf(with(density) { ROW_HEIGHT_DP.dp.roundToPx() })
        }
        val rowHeightPx = with(density) { ROW_HEIGHT_DP.dp.toPx() }
        val baseRadiusPx = rowHeightPx / 2f
        val strokePx = density.density.coerceAtLeast(1f)
        val animatorsOn = ValueAnimator.areAnimatorsEnabled()

        val runSweep = state.busy && state.fraction == null && animatorsOn
        val sweepPhase = if (runSweep) {
            val transition = rememberInfiniteTransition(label = "capsule_sweep")
            val phase by transition.animateFloat(
                initialValue = 0f,
                targetValue = 1f,
                animationSpec = infiniteRepeatable(
                    animation = tween(durationMillis = SWEEP_MS, easing = AccelerateDecelerate),
                    repeatMode = RepeatMode.Restart,
                ),
                label = "sweep_progress",
            )
            phase
        } else {
            0f
        }

        val mp = if (morphTarget != null) morphProgress().coerceIn(0f, 1f) else 0f
        val naturalLeft = placement.leftPx.toFloat()
        val naturalBottom = (windowHeightPx - placement.bottomMarginPx).toFloat()
        val naturalTop = naturalBottom - measuredHeightPx
        val naturalRight = naturalLeft + placement.widthPx

        val currentLeft: Int
        val currentTop: Int
        val currentWidthPx: Int
        val forcedHeightPx: Int?
        val currentRadiusPx: Float
        if (morphTarget != null && mp > 0f) {
            currentLeft = lerp(naturalLeft, morphTarget.left, mp).roundToInt()
            currentTop = lerp(naturalTop, morphTarget.top, mp).roundToInt()
            val right = lerp(naturalRight, morphTarget.right, mp).roundToInt()
            val bottom = lerp(naturalBottom, morphTarget.bottom, mp).roundToInt()
            currentWidthPx = (right - currentLeft).coerceAtLeast(1)
            forcedHeightPx = (bottom - currentTop).coerceAtLeast(1)
            currentRadiusPx = lerp(baseRadiusPx, morphTargetRadiusPx, mp)
        } else {
            currentLeft = placement.leftPx
            currentTop = naturalTop.roundToInt()
            currentWidthPx = placement.widthPx
            forcedHeightPx = null
            currentRadiusPx = baseRadiusPx
        }

        val widthDp = with(density) { currentWidthPx.toDp() }
        val sizeModifier = if (forcedHeightPx != null) {
            Modifier.size(widthDp, with(density) { forcedHeightPx.toDp() })
        } else {
            Modifier
                .width(widthDp)
                .then(
                    if (animatorsOn) {
                        Modifier.animateContentSize(
                            animationSpec = tween(
                                durationMillis = RESIZE_MS,
                                easing = StandardEasing,
                            ),
                        )
                    } else {
                        Modifier
                    },
                )
        }

        val revealVal = reveal().coerceIn(0f, 1f)
        val capsuleShape = remember(rowHeightPx, revealVal, currentRadiusPx) {
            RevealPillShape(rowHeightPx, revealVal, currentRadiusPx)
        }

        val percentFormat = remember { NumberFormat.getPercentInstance() }
        val percentText = state.fraction?.let { percentFormat.format(it) }
        val announcedTenth = state.fraction?.let { (it * 10f).toInt() }
        val statusAnnouncement = if (announcedTenth != null && percentText != null) {
            stringResource(R.string.status_image_progress, state.statusLabel, percentText)
        } else {
            state.statusLabel
        }

        Column(
            modifier = modifier
                .offset { IntOffset(currentLeft, currentTop) }
                .then(sizeModifier)
                .onSizeChanged { if (forcedHeightPx == null) measuredHeightPx = it.height }
                .semantics { testTag = TAG_CAPSULE }
                .graphicsLayer {
                    alpha = capsuleAlpha()
                    shadowElevation = 6.dp.toPx()
                    shape = capsuleShape
                    clip = true
                }
                .background(tokens.card)
                .drawWithContent {
                    drawContent()
                    if (state.busy) {
                        val lineH = 2.5.dp.toPx()
                        val pColor = tokens.primary.copy(alpha = contentAlpha().coerceIn(0f, 1f))
                        val share = state.fraction
                        if (share != null) {
                            drawRect(
                                color = pColor,
                                topLeft = Offset(0f, size.height - lineH),
                                size = Size(size.width * share.coerceIn(0f, 1f), lineH),
                            )
                        } else if (runSweep) {
                            val seg = size.width * 0.32f
                            val x = -seg + (size.width + seg) * sweepPhase
                            drawRect(
                                color = pColor,
                                topLeft = Offset(x, size.height - lineH),
                                size = Size(seg, lineH),
                            )
                        }
                    }
                    val shownW = rowHeightPx + (size.width - rowHeightPx) * revealVal
                    val shownH = rowHeightPx + (size.height - rowHeightPx) * revealVal
                    val r = min(currentRadiusPx, shownH / 2f)
                    val half = strokePx / 2f
                    drawRoundRect(
                        color = tokens.border,
                        topLeft = Offset(half, half),
                        size = Size(
                            (shownW - strokePx).coerceAtLeast(0f),
                            (shownH - strokePx).coerceAtLeast(0f),
                        ),
                        cornerRadius = CornerRadius(r, r),
                        style = Stroke(width = strokePx),
                    )
                },
        ) {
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
                            liveRegion = LiveRegionMode.Polite
                            contentDescription = statusAnnouncement
                        },
                ) {
                    if (animatorsOn && contentAlpha() >= 1f) {
                        AnimatedContent(
                            targetState = state.statusLabel,
                            transitionSpec = {
                                fadeIn(tween(TEXT_FADE_MS)) togetherWith
                                    fadeOut(tween(TEXT_FADE_MS))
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
                    } else {
                        Text(
                            text = state.statusLabel,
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
                            fontSize = 14.sp,
                            fontFeatureSettings = "tnum",
                        ),
                        modifier = Modifier
                            .padding(start = 8.dp)
                            .graphicsLayer { alpha = contentAlpha() },
                    )
                }
            }

            AnimatedVisibility(
                visible = state.hint != null && state.failure == null,
                enter = fadeIn(tween(if (animatorsOn) 180 else 0)),
                exit = fadeOut(tween(if (animatorsOn) 96 else 0)),
            ) {
                Text(
                    text = state.hint.orEmpty(),
                    color = tokens.inkMuted,
                    fontSize = 13.sp,
                    modifier = Modifier
                        .fillMaxWidth()
                        .offset(y = (-8).dp)
                        .padding(start = 59.dp, end = 18.dp, bottom = 14.dp)
                        .graphicsLayer { alpha = contentAlpha() },
                )
            }

            val failure = state.failure
            if (failure != null) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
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
                            fontFamily = FontFamily.Monospace,
                            fontSize = 12.sp,
                            lineHeight = 16.sp,
                            modifier = Modifier
                                .fillMaxWidth()
                                .heightIn(max = 152.dp)
                                .background(tokens.page, DetailsShape)
                                .verticalScroll(rememberScrollState())
                                .padding(12.dp)
                                .semantics { testTag = TAG_FAILURE_DETAILS },
                        )
                    }
                    Spacer(Modifier.height(14.dp))
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.End,
                    ) {
                        Box(
                            modifier = Modifier
                                .defaultMinSize(minHeight = 40.dp)
                                .clip(ActionShape)
                                .clickable {
                                    val full = "${failure.stageText}\n${failure.detail}"
                                    context.getSystemService(ClipboardManager::class.java)
                                        .setPrimaryClip(
                                            ClipData.newPlainText(state.statusLabel, full),
                                        )
                                    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
                                        Toast.makeText(
                                            context,
                                            R.string.details_copied,
                                            Toast.LENGTH_SHORT,
                                        ).show()
                                    }
                                }
                                .padding(horizontal = 18.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = stringResource(R.string.action_copy_details),
                                color = tokens.primary,
                                fontSize = 14.sp,
                                fontWeight = FontWeight.Medium,
                            )
                        }
                        Spacer(Modifier.width(8.dp))
                        Box(
                            modifier = Modifier
                                .defaultMinSize(minHeight = 40.dp)
                                .clip(ActionShape)
                                .background(tokens.primary)
                                .clickable(onClick = onRetry)
                                .padding(horizontal = 18.dp)
                                .semantics { testTag = TAG_RETRY_BUTTON },
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = stringResource(R.string.action_retry),
                                color = tokens.onPrimary,
                                fontSize = 14.sp,
                                fontWeight = FontWeight.Medium,
                            )
                        }
                    }
                }
            }
        }
    }

    private class RevealPillShape(
        private val rowHeightPx: Float,
        private val reveal: Float,
        private val radiusPx: Float,
    ) : Shape {
        override fun createOutline(
            size: Size,
            layoutDirection: LayoutDirection,
            density: Density,
        ): Outline {
            val shownW = rowHeightPx + (size.width - rowHeightPx) * reveal
            val shownH = rowHeightPx + (size.height - rowHeightPx) * reveal
            val r = min(radiusPx, shownH / 2f)
            return Outline.Rounded(
                RoundRect(
                    left = 0f,
                    top = 0f,
                    right = shownW.coerceAtLeast(0f),
                    bottom = shownH.coerceAtLeast(0f),
                    cornerRadius = CornerRadius(r, r),
                ),
            )
        }
    }

    private fun lerp(from: Float, to: Float, t: Float): Float = from + (to - from) * t
}
