package com.github.rosetta.app

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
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
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/** Connecting and session-unavailable overlay for [DisplayActivity] with Back and Retry actions. */
internal object DisplayConnectionOverlay {
    private val CardShape = RoundedCornerShape(24.dp)
    private val ButtonShape = RoundedCornerShape(20.dp)

    @Composable
    fun Content(
        containerName: String,
        unavailable: Boolean,
        onRetry: () -> Unit,
        onExit: () -> Unit,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        Box(
            modifier = modifier
                .fillMaxSize()
                .background(tokens.page)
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
                    .widthIn(min = 260.dp, max = 340.dp)
                    .background(tokens.card, CardShape)
                    .border(1.dp, tokens.borderStrong, CardShape)
                    .padding(horizontal = 24.dp, vertical = 22.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                if (unavailable) {
                    Box(
                        modifier = Modifier
                            .size(44.dp)
                            .background(tokens.dangerBg, RoundedCornerShape(14.dp)),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = DisplayIcons.Close,
                            contentDescription = null,
                            tint = tokens.dangerInk,
                            modifier = Modifier.size(22.dp),
                        )
                    }
                } else {
                    CircularProgressIndicator(
                        color = tokens.primary,
                        trackColor = tokens.surfaceSubtle,
                        strokeWidth = 3.dp,
                        modifier = Modifier.size(36.dp),
                    )
                }
                if (containerName.isNotBlank()) {
                    Spacer(Modifier.height(14.dp))
                    Text(
                        text = containerName,
                        color = tokens.ink,
                        fontSize = 16.sp,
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
                    color = tokens.inkMuted,
                    fontSize = 13.5.sp,
                    textAlign = TextAlign.Center,
                )
                Spacer(Modifier.height(18.dp))
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    Row(
                        modifier = Modifier
                            .defaultMinSize(minHeight = 40.dp)
                            .clip(ButtonShape)
                            .background(tokens.surfaceSubtle)
                            .clickable(onClick = onExit)
                            .padding(horizontal = 16.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Icon(
                            imageVector = DisplayIcons.ArrowBack,
                            contentDescription = null,
                            tint = tokens.ink,
                            modifier = Modifier.size(16.dp),
                        )
                        Spacer(Modifier.width(6.dp))
                        Text(
                            text = stringResource(R.string.display_back),
                            color = tokens.ink,
                            fontSize = 13.5.sp,
                            fontWeight = FontWeight.Medium,
                        )
                    }
                    if (unavailable) {
                        Row(
                            modifier = Modifier
                                .defaultMinSize(minHeight = 40.dp)
                                .clip(ButtonShape)
                                .background(tokens.primary)
                                .clickable(onClick = onRetry)
                                .padding(horizontal = 18.dp, vertical = 8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Icon(
                                imageVector = DisplayIcons.Refresh,
                                contentDescription = null,
                                tint = tokens.onPrimary,
                                modifier = Modifier.size(16.dp),
                            )
                            Spacer(Modifier.width(6.dp))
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
        }
    }
}
