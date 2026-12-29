package com.github.asl.rosetta.graphics.controls

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.absolutePadding
import androidx.compose.foundation.layout.displayCutout
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.github.asl.rosetta.graphics.R
import com.github.asl.rosetta.ui.theme.RosettaTheme
import com.github.asl.rosetta.ui.theme.RosettaTheme.elevatedSurface
import com.github.asl.sys.graphics.client.DisplayClient
import kotlin.math.roundToInt

/**
 * Top safe-area plug-in guide banner displayed when an external monitor is connected and at least
 * one graphics container is active, offering one-tap projection, settings, and dismissal.
 */
internal object DisplayExternalBanner {
    @Composable
    fun Content(
        display: DisplayClient.ExternalDisplayInfo,
        onProject: () -> Unit,
        onOpenSettings: () -> Unit,
        onDismiss: () -> Unit,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        val density = LocalDensity.current
        val layoutDirection = LocalLayoutDirection.current
        val statusBars = WindowInsets.statusBars
        val cutout = WindowInsets.displayCutout
        val topPad = with(density) {
            maxOf(statusBars.getTop(density), cutout.getTop(density)).toDp()
        } + 8.dp
        val leftPad = with(density) {
            maxOf(
                statusBars.getLeft(density, layoutDirection),
                cutout.getLeft(density, layoutDirection),
            ).toDp()
        } + 12.dp
        val rightPad = with(density) {
            maxOf(
                statusBars.getRight(density, layoutDirection),
                cutout.getRight(density, layoutDirection),
            ).toDp()
        } + 12.dp

        Column(
            modifier = modifier
                .absolutePadding(left = leftPad, top = topPad, right = rightPad)
                .widthIn(max = 520.dp)
                .fillMaxWidth()
                .elevatedSurface(
                    shape = RosettaTheme.Shapes.xxl,
                    backgroundColor = tokens.card.copy(alpha = 0.97f),
                    borderColor = tokens.borderStrong,
                    topHighlightColor = tokens.topHighlight,
                    elevation = 14.dp,
                )
                .padding(horizontal = 14.dp, vertical = 12.dp),
        ) {
            BannerHeaderRow(display = display, onDismiss = onDismiss)
            Spacer(Modifier.height(10.dp))
            BannerActionRow(onProject = onProject, onOpenSettings = onOpenSettings)
        }
    }

    @Composable
    private fun BannerHeaderRow(
        display: DisplayClient.ExternalDisplayInfo,
        onDismiss: () -> Unit,
    ) {
        val tokens = RosettaTheme.tokens
        val monitorTitle = display.name.ifBlank {
            stringResource(R.string.display_ext_monitor_default)
        }
        val specsLine = stringResource(
            R.string.display_ext_banner_specs,
            display.width,
            display.height,
            display.refreshHz.roundToInt().coerceAtLeast(1),
        )

        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = Modifier
                    .size(34.dp)
                    .background(tokens.primarySoft, CircleShape)
                    .border(1.dp, tokens.primary.copy(alpha = 0.25f), CircleShape),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    painter = painterResource(R.drawable.ic_display_external_monitor),
                    contentDescription = null,
                    tint = tokens.primary,
                    modifier = Modifier.size(18.dp),
                )
            }
            Spacer(Modifier.width(10.dp))
            Column(modifier = Modifier.weight(1f)) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Text(
                        text = monitorTitle,
                        color = tokens.ink,
                        fontSize = 13.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f, fill = false),
                    )
                    if (display.isSimulated) {
                        Text(
                            text = stringResource(R.string.display_ext_monitor_simulated),
                            color = tokens.primary,
                            fontSize = 10.sp,
                            fontWeight = FontWeight.SemiBold,
                            modifier = Modifier
                                .background(tokens.primarySoft, RosettaTheme.Shapes.pill)
                                .padding(horizontal = 6.dp, vertical = 1.dp),
                        )
                    }
                }
                Text(
                    text = specsLine,
                    color = tokens.inkMuted,
                    fontFamily = RosettaTheme.MonoFontFamily,
                    fontSize = 11.5.sp,
                    maxLines = 1,
                )
            }
            Spacer(Modifier.width(8.dp))
            DisplayBottomSheet.HeaderIconButton(
                iconRes = R.drawable.ic_display_close,
                contentDescription = stringResource(R.string.display_ext_dismiss_cd),
                iconSize = 14.dp,
                onClick = onDismiss,
            )
        }
    }

    @Composable
    private fun BannerActionRow(onProject: () -> Unit, onOpenSettings: () -> Unit) {
        val tokens = RosettaTheme.tokens
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = RosettaTheme.pressableSurface(
                    shape = RosettaTheme.Shapes.lg,
                    backgroundColor = tokens.primary,
                    modifier = Modifier.weight(1f),
                    onClick = onProject,
                ).padding(horizontal = 12.dp, vertical = 8.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = stringResource(R.string.display_ext_project_action),
                    color = tokens.onPrimary,
                    fontSize = 12.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Box(
                modifier = RosettaTheme.pressableSurface(
                    shape = RosettaTheme.Shapes.lg,
                    backgroundColor = tokens.surfaceSubtle,
                    borderColor = tokens.border,
                    onClick = onOpenSettings,
                ).padding(horizontal = 14.dp, vertical = 8.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = stringResource(R.string.display_action_settings),
                    color = tokens.ink,
                    fontSize = 12.5.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                )
            }
        }
    }
}
