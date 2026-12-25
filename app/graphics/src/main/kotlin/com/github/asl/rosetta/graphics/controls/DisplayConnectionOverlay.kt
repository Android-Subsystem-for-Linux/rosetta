package com.github.asl.rosetta.graphics.controls

import androidx.compose.foundation.background
import androidx.compose.foundation.border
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
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import com.github.asl.rosetta.R as BaseR
import com.github.asl.rosetta.graphics.R
import com.github.asl.rosetta.ui.TouchModifiers.consumeAllTouches
import com.github.asl.rosetta.ui.theme.RosettaTheme
import com.github.asl.rosetta.ui.theme.RosettaTheme.elevatedSurface
import com.github.asl.sys.graphics.client.DisplayClient

/**
 * Connecting and session-unavailable overlay for `DisplayController`. Always renders as a dark glass
 * card over the dark Wayland canvas backdrop so entering a desktop never flashes a light surface.
 */
internal object DisplayConnectionOverlay {
    private val DangerBadgeBg = Color(0xFF472130)
    private val DangerBadgeInk = Color(0xFFFF93B0)
    private val SubtleActionBg = Color(0x1FFAD2E8)

    @Composable
    fun Content(
        containerName: String,
        unavailableReason: DisplayClient.UnavailableReason?,
        onRetry: () -> Unit,
        onExit: () -> Unit,
        modifier: Modifier = Modifier,
    ) {
        val unavailable = unavailableReason != null
        val tokens = RosettaTheme.tokens
        val cardShape = RosettaTheme.Shapes.xxl
        val buttonShape = RosettaTheme.Shapes.lg

        Box(
            modifier = modifier
                .fillMaxSize()
                .background(tokens.canvasBackdrop)
                .consumeAllTouches()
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
                            painter = painterResource(R.drawable.ic_display_close),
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
                val statusRes = when (unavailableReason) {
                    DisplayClient.UnavailableReason.BIND_FAILED ->
                        R.string.display_unavailable_bind

                    DisplayClient.UnavailableReason.NOT_FOUND ->
                        R.string.display_unavailable_not_found

                    DisplayClient.UnavailableReason.DISCONNECTED ->
                        R.string.display_unavailable_disconnected

                    null -> R.string.display_connecting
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
                        modifier = RosettaTheme.pressableSurface(
                            shape = buttonShape,
                            backgroundColor = SubtleActionBg,
                            modifier = Modifier.defaultMinSize(minHeight = 40.dp),
                            borderColor = tokens.glassDarkBorder,
                            onClick = onExit,
                        ).padding(horizontal = 16.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Icon(
                            painter = painterResource(R.drawable.ic_display_arrow_back),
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
                            modifier = RosettaTheme.pressableSurface(
                                shape = buttonShape,
                                backgroundColor = Color(0xFFFB639B),
                                modifier = Modifier.defaultMinSize(minHeight = 40.dp),
                                onClick = onRetry,
                            )
                                .padding(horizontal = 18.dp, vertical = 8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Icon(
                                painter = painterResource(R.drawable.ic_display_refresh),
                                contentDescription = null,
                                tint = Color(0xFF241B2B),
                                modifier = Modifier.size(16.dp),
                            )
                            Spacer(Modifier.width(6.dp))
                            Text(
                                text = stringResource(BaseR.string.action_retry),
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
