package com.github.asl.rosetta.graphics.controls

import androidx.annotation.DrawableRes
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.github.asl.rosetta.ui.theme.RosettaTheme

/** Shared Compose building blocks for the Display HUD controls and bottom sheets. */
internal object DisplayControlPrimitives {
    data class SegmentOption<T>(
        val value: T,
        val label: String,
        @param:DrawableRes val iconRes: Int? = null,
    )

    @Composable
    fun <T> SegmentedRow(
        options: List<SegmentOption<T>>,
        selected: T,
        onSelect: (T) -> Unit,
        containerColor: Color,
        containerShape: Shape = RosettaTheme.Shapes.lg,
        itemShape: Shape = RosettaTheme.Shapes.md,
        containerPadding: Dp = 3.dp,
        spacing: Dp = 3.dp,
        itemPadding: PaddingValues = PaddingValues(horizontal = 4.dp, vertical = 7.dp),
        fontSize: TextUnit = 12.sp,
        hapticFeedback: Boolean = false,
    ) {
        val tokens = RosettaTheme.tokens
        val haptic = LocalHapticFeedback.current
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(containerColor, containerShape)
                .border(1.dp, tokens.border, containerShape)
                .padding(containerPadding),
            horizontalArrangement = Arrangement.spacedBy(spacing),
        ) {
            for (option in options) {
                val active = option.value == selected
                Row(
                    modifier = RosettaTheme.pressableSurface(
                        shape = itemShape,
                        backgroundColor = if (active) tokens.primary else containerColor,
                        modifier = Modifier.weight(1f),
                        key = option.value,
                        selected = active,
                    ) {
                        if (hapticFeedback) {
                            haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                        }
                        onSelect(option.value)
                    }.padding(itemPadding),
                    horizontalArrangement = Arrangement.Center,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    if (option.iconRes != null) {
                        Icon(
                            painter = painterResource(option.iconRes),
                            contentDescription = null,
                            tint = if (active) tokens.onPrimary else tokens.inkMuted,
                            modifier = Modifier.size(16.dp),
                        )
                        Spacer(Modifier.width(5.dp))
                    }
                    Text(
                        text = option.label,
                        color = if (active) tokens.onPrimary else tokens.ink,
                        fontSize = fontSize,
                        fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }

    @Composable
    fun KeyCap(
        label: String,
        active: Boolean,
        onClick: () -> Unit,
        modifier: Modifier = Modifier,
        shape: Shape = RosettaTheme.Shapes.md,
        minWidth: Dp = Dp.Unspecified,
        minHeight: Dp = 40.dp,
        contentPadding: PaddingValues = PaddingValues(horizontal = 6.dp, vertical = 8.dp),
        pressedScale: Float = 0.95f,
        fontSize: TextUnit = 12.sp,
        contentDescription: String? = null,
    ) {
        val tokens = RosettaTheme.tokens
        val haptic = LocalHapticFeedback.current
        Box(
            modifier = RosettaTheme.pressableSurface(
                shape = shape,
                backgroundColor = if (active) tokens.primary else tokens.surfaceSubtle,
                modifier = modifier.defaultMinSize(minWidth = minWidth, minHeight = minHeight),
                borderColor = if (active) tokens.primary else tokens.border,
                pressedScale = pressedScale,
                key = label,
                selected = active,
                contentDescription = contentDescription,
            ) {
                haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                onClick()
            }.padding(contentPadding),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = label,
                color = if (active) tokens.onPrimary else tokens.ink,
                fontFamily = RosettaTheme.MonoFontFamily,
                fontSize = fontSize,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
            )
        }
    }

    @Composable
    fun IconActionTile(
        @DrawableRes iconRes: Int,
        label: String,
        active: Boolean,
        onClick: () -> Unit,
        modifier: Modifier = Modifier,
        shape: Shape = RosettaTheme.Shapes.xl,
        pressedScale: Float = 0.96f,
        contentPadding: PaddingValues = PaddingValues(horizontal = 4.dp, vertical = 11.dp),
        iconSize: Dp = 21.dp,
        iconLabelSpacing: Dp = 6.dp,
        fontSize: TextUnit = 11.5.sp,
        inactiveFontWeight: FontWeight = FontWeight.Medium,
        softWrap: Boolean = true,
        key: Any? = null,
        contentDescription: String? = null,
        tintOverride: Color? = null,
        bgOverride: Color? = null,
        borderOverride: Color? = null,
    ) {
        val tokens = RosettaTheme.tokens
        val haptic = LocalHapticFeedback.current
        val bg = bgOverride ?: if (active) tokens.primary else tokens.surfaceSubtle
        val border = borderOverride ?: if (active) tokens.primary else tokens.border
        val tint = tintOverride ?: if (active) tokens.onPrimary else tokens.ink
        Column(
            modifier = RosettaTheme.pressableSurface(
                shape = shape,
                backgroundColor = bg,
                modifier = modifier,
                borderColor = border,
                pressedScale = pressedScale,
                key = key,
                selected = active,
                contentDescription = contentDescription,
            ) {
                haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                onClick()
            }.padding(contentPadding),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Icon(
                painter = painterResource(iconRes),
                contentDescription = null,
                tint = tint,
                modifier = Modifier.size(iconSize),
            )
            Spacer(Modifier.height(iconLabelSpacing))
            Text(
                text = label,
                color = tint,
                fontSize = fontSize,
                fontWeight = if (active) FontWeight.SemiBold else inactiveFontWeight,
                textAlign = TextAlign.Center,
                maxLines = 1,
                softWrap = softWrap,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}
