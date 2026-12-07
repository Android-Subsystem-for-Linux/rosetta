package com.github.rosetta.app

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
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import com.github.rosetta.app.RosettaTheme.elevatedSurface
import com.github.rosetta.app.RosettaTheme.scaleOf

/**
 * Connecting and session-unavailable overlay for [DisplayActivity]. Always renders as a dark glass
 * card over the dark Wayland canvas backdrop so entering a desktop never flashes a light surface.
 */
internal object DisplayConnectionOverlay {
    private val DangerBadgeBg = Color(0xFF472130)
    private val DangerBadgeInk = Color(0xFFFF93B0)
    private val SubtleActionBg = Color(0x1FFAD2E8)

    @Composable
    fun Content(
        containerName: String,
        unavailable: Boolean,
        onRetry: () -> Unit,
        onExit: () -> Unit,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        val cardShape = RosettaTheme.Shapes.xxl
        val buttonShape = RosettaTheme.Shapes.lg
        val backInteraction = remember { MutableInteractionSource() }
        val retryInteraction = remember { MutableInteractionSource() }
        val backScale = RosettaTheme.rememberPressScale(backInteraction)
        val retryScale = RosettaTheme.rememberPressScale(retryInteraction)

        Box(
            modifier = modifier
                .fillMaxSize()
                .background(tokens.canvasBackdrop)
                .pointerInput(Unit) {
                    awaitPointerEventScope {
                        while (true) awaitPointerEvent()
                    }
                }
                .padding(24.dp),
            contentAlignment = Alignment.Center,
        ) {
            Column(
                modifier = Modifier
                    .widthIn(min = 264.dp, max = 344.dp)
                    .elevatedSurface(
                        shape = cardShape,
                        backgroundColor = tokens.glassDarkSurface,
                        borderColor = tokens.glassDarkBorder,
                        topHighlightColor = Color(0x1AFFFFFF),
                        elevation = 16.dp,
                    )
                    .padding(horizontal = 24.dp, vertical = 24.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                if (unavailable) {
                    Box(
                        modifier = Modifier
                            .size(44.dp)
                            .background(DangerBadgeBg, RosettaTheme.Shapes.lg)
                            .border(
                                1.dp,
                                DangerBadgeInk.copy(alpha = 0.28f),
                                RosettaTheme.Shapes.lg,
                            ),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = DisplayIcons.Close,
                            contentDescription = null,
                            tint = DangerBadgeInk,
                            modifier = Modifier.size(20.dp),
                        )
                    }
                } else {
                    CircularProgressIndicator(
                        color = Color(0xFFFB639B),
                        trackColor = Color(0x24FAD2E8),
                        strokeWidth = 3.dp,
                        modifier = Modifier.size(36.dp),
                    )
                }
                if (containerName.isNotBlank()) {
                    Spacer(Modifier.height(14.dp))
                    Text(
                        text = containerName,
                        color = tokens.glassDarkInk,
                        fontSize = 16.sp,
                        letterSpacing = (-0.01).em,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Spacer(Modifier.height(6.dp))
                val statusRes = if (unavailable) {
                    R.string.display_unavailable
                } else {
                    R.string.display_connecting
                }
                Text(
                    text = stringResource(statusRes),
                    color = tokens.glassDarkMuted,
                    fontSize = 13.5.sp,
                    lineHeight = 19.sp,
                    textAlign = TextAlign.Center,
                )
                Spacer(Modifier.height(20.dp))
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    Row(
                        modifier = Modifier
                            .scaleOf(backScale)
                            .defaultMinSize(minHeight = 40.dp)
                            .clip(buttonShape)
                            .background(SubtleActionBg)
                            .border(1.dp, tokens.glassDarkBorder, buttonShape)
                            .clickable(
                                interactionSource = backInteraction,
                                indication = LocalIndication.current,
                                onClick = onExit,
                            )
                            .padding(horizontal = 16.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Icon(
                            imageVector = DisplayIcons.ArrowBack,
                            contentDescription = null,
                            tint = tokens.glassDarkInk,
                            modifier = Modifier.size(16.dp),
                        )
                        Spacer(Modifier.width(6.dp))
                        Text(
                            text = stringResource(R.string.display_back),
                            color = tokens.glassDarkInk,
                            fontSize = 13.5.sp,
                            fontWeight = FontWeight.Medium,
                        )
                    }
                    if (unavailable) {
                        Row(
                            modifier = Modifier
                                .scaleOf(retryScale)
                                .defaultMinSize(minHeight = 40.dp)
                                .clip(buttonShape)
                                .background(Color(0xFFFB639B))
                                .clickable(
                                    interactionSource = retryInteraction,
                                    indication = LocalIndication.current,
                                    onClick = onRetry,
                                )
                                .padding(horizontal = 18.dp, vertical = 8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Icon(
                                imageVector = DisplayIcons.Refresh,
                                contentDescription = null,
                                tint = Color(0xFF241B2B),
                                modifier = Modifier.size(16.dp),
                            )
                            Spacer(Modifier.width(6.dp))
                            Text(
                                text = stringResource(R.string.action_retry),
                                color = Color(0xFF241B2B),
                                fontSize = 13.5.sp,
                                fontWeight = FontWeight.SemiBold,
                            )
                        }
                    }
                }
            }
        }
    }
}
