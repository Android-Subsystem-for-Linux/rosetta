package com.github.asl.rosetta.graphics.controls

import androidx.annotation.DrawableRes
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import com.github.asl.rosetta.graphics.R
import com.github.asl.rosetta.ui.theme.RosettaTheme
import com.github.asl.rosetta.ui.theme.RosettaTheme.elevatedSurface

/** Shared bottom-sheet card shell, scrim backdrop, and header chrome for Display control panels. */
internal object DisplayBottomSheet {
    @Composable
    fun ScrimBackdrop(
        onDismiss: () -> Unit,
        modifier: Modifier = Modifier,
        color: Color = RosettaTheme.tokens.scrim,
    ) {
        Box(
            modifier = modifier
                .fillMaxSize()
                .then(if (color != Color.Transparent) Modifier.background(color) else Modifier)
                .clickable(
                    interactionSource = remember { MutableInteractionSource() },
                    indication = null,
                    onClick = onDismiss,
                ),
        )
    }

    @Composable
    fun ResponsiveContainer(
        portraitMaxWidth: Dp,
        landscapeMaxWidth: Dp,
        portraitMaxHeight: (availableHeight: Dp) -> Dp,
        landscapeMaxHeight: (availableHeight: Dp) -> Dp,
        onDismiss: () -> Unit,
        modifier: Modifier = Modifier,
        portraitBottomPadding: Dp = 16.dp,
        landscapeBottomPadding: Dp = 12.dp,
        content: @Composable ColumnScope.(landscapeCompact: Boolean) -> Unit,
    ) {
        BoxWithConstraints(
            modifier = modifier.fillMaxWidth(),
            contentAlignment = Alignment.BottomCenter,
        ) {
            val landscapeCompact = maxWidth >= 560.dp && maxHeight < 480.dp
            Container(
                maxWidth = if (landscapeCompact) landscapeMaxWidth else portraitMaxWidth,
                maxHeight = if (landscapeCompact) {
                    landscapeMaxHeight(maxHeight)
                } else {
                    portraitMaxHeight(maxHeight)
                },
                onDismiss = onDismiss,
                bottomPadding = if (landscapeCompact) {
                    landscapeBottomPadding
                } else {
                    portraitBottomPadding
                },
            ) {
                content(landscapeCompact)
            }
        }
    }

    @Composable
    fun Container(
        maxWidth: Dp,
        maxHeight: Dp,
        onDismiss: () -> Unit,
        modifier: Modifier = Modifier,
        bottomPadding: Dp = 16.dp,
        content: @Composable ColumnScope.() -> Unit,
    ) {
        val tokens = RosettaTheme.tokens
        Column(
            modifier = modifier
                .widthIn(max = maxWidth)
                .fillMaxWidth()
                .heightIn(max = maxHeight)
                .elevatedSurface(
                    shape = RosettaTheme.Shapes.xxxl,
                    backgroundColor = tokens.card,
                    borderColor = tokens.borderStrong,
                    topHighlightColor = tokens.topHighlight,
                    elevation = 16.dp,
                )
                .clickable(
                    interactionSource = remember { MutableInteractionSource() },
                    indication = null,
                    onClick = {},
                )
                .padding(start = 16.dp, top = 10.dp, end = 16.dp, bottom = bottomPadding),
        ) {
            RosettaTheme.SheetDragHandle(onDismiss = onDismiss)
            content()
        }
    }

    @Composable
    fun SubHeader(
        title: String,
        onBack: () -> Unit,
        subtitle: String? = null,
        trailing: @Composable () -> Unit,
    ) {
        val tokens = RosettaTheme.tokens
        Row(modifier = Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            HeaderIconButton(
                iconRes = R.drawable.ic_display_arrow_back,
                contentDescription = stringResource(R.string.display_back),
                iconSize = 16.dp,
                onClick = onBack,
            )
            Spacer(Modifier.width(10.dp))
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = title,
                    color = tokens.ink,
                    fontSize = 15.5.sp,
                    letterSpacing = (-0.01).em,
                    fontWeight = FontWeight.SemiBold,
                )
                if (subtitle != null) {
                    Text(
                        text = subtitle,
                        color = tokens.inkMuted,
                        fontFamily = RosettaTheme.MonoFontFamily,
                        fontSize = 11.5.sp,
                    )
                }
            }
            trailing()
        }
    }

    @Composable
    fun HeaderIconButton(
        @DrawableRes iconRes: Int,
        contentDescription: String,
        iconSize: Dp,
        onClick: () -> Unit,
    ) {
        val tokens = RosettaTheme.tokens
        Box(
            modifier = RosettaTheme.pressableSurface(
                shape = RosettaTheme.Shapes.md,
                backgroundColor = tokens.surfaceSubtle,
                modifier = Modifier.size(32.dp),
                borderColor = tokens.border,
                onClick = onClick,
            ),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                painter = painterResource(iconRes),
                contentDescription = contentDescription,
                tint = tokens.ink,
                modifier = Modifier.size(iconSize),
            )
        }
    }
}
