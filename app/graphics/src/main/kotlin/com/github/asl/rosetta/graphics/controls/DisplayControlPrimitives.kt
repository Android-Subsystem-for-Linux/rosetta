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
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.SliderState
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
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
        fontWeight: FontWeight = FontWeight.SemiBold,
        inactiveBg: Color = RosettaTheme.tokens.surfaceSubtle,
        inactiveBorder: Color = RosettaTheme.tokens.border,
        inactiveInk: Color = RosettaTheme.tokens.ink,
        contentDescription: String? = null,
    ) {
        val tokens = RosettaTheme.tokens
        val haptic = LocalHapticFeedback.current
        Box(
            modifier = RosettaTheme.pressableSurface(
                shape = shape,
                backgroundColor = if (active) tokens.primary else inactiveBg,
                modifier = modifier.defaultMinSize(minWidth = minWidth, minHeight = minHeight),
                borderColor = if (active) tokens.primary else inactiveBorder,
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
                color = if (active) tokens.onPrimary else inactiveInk,
                fontFamily = RosettaTheme.MonoFontFamily,
                fontSize = fontSize,
                fontWeight = fontWeight,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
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
        badgeColor: Color? = null,
    ) {
        val tokens = RosettaTheme.tokens
        val haptic = LocalHapticFeedback.current
        val bg = bgOverride ?: if (active) tokens.primary else tokens.surfaceSubtle
        val border = borderOverride ?: if (active) tokens.primary else tokens.border
        val tint = tintOverride ?: if (active) tokens.onPrimary else tokens.ink
        Box(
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
            contentAlignment = Alignment.Center,
        ) {
            IconTileBody(
                iconRes = iconRes,
                label = label,
                active = active,
                tint = tint,
                iconSize = iconSize,
                iconLabelSpacing = iconLabelSpacing,
                fontSize = fontSize,
                inactiveFontWeight = inactiveFontWeight,
                softWrap = softWrap,
            )
            if (badgeColor != null) {
                Box(
                    modifier = Modifier
                        .align(Alignment.TopEnd)
                        .size(6.dp)
                        .background(badgeColor, CircleShape),
                )
            }
        }
    }

    @Composable
    private fun IconTileBody(
        @DrawableRes iconRes: Int,
        label: String,
        active: Boolean,
        tint: Color,
        iconSize: Dp,
        iconLabelSpacing: Dp,
        fontSize: TextUnit,
        inactiveFontWeight: FontWeight,
        softWrap: Boolean,
    ) {
        Column(horizontalAlignment = Alignment.CenterHorizontally) {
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

    @Composable
    fun ActionPill(
        label: String,
        onClick: () -> Unit,
        modifier: Modifier = Modifier,
        backgroundColor: Color = RosettaTheme.tokens.primary,
        contentColor: Color = RosettaTheme.tokens.onPrimary,
        borderColor: Color? = null,
        shape: Shape = RosettaTheme.Shapes.lg,
        contentPadding: PaddingValues = PaddingValues(horizontal = 14.dp, vertical = 7.dp),
        fontSize: TextUnit = 12.5.sp,
        fontWeight: FontWeight = FontWeight.SemiBold,
        @DrawableRes iconRes: Int? = null,
        iconSize: Dp = 14.dp,
    ) {
        Row(
            modifier = RosettaTheme.pressableSurface(
                shape = shape,
                backgroundColor = backgroundColor,
                modifier = modifier,
                borderColor = borderColor,
                onClick = onClick,
            ).padding(contentPadding),
            horizontalArrangement = Arrangement.Center,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (iconRes != null) {
                Icon(
                    painter = painterResource(iconRes),
                    contentDescription = null,
                    tint = contentColor,
                    modifier = Modifier.size(iconSize),
                )
                Spacer(Modifier.width(5.dp))
            }
            Text(
                text = label,
                color = contentColor,
                fontSize = fontSize,
                fontWeight = fontWeight,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }

    @Composable
    fun SectionCard(title: String, content: @Composable () -> Unit) {
        val tokens = RosettaTheme.tokens
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .background(tokens.surfaceSubtle, RosettaTheme.Shapes.xl)
                .border(1.dp, tokens.border, RosettaTheme.Shapes.xl)
                .padding(13.dp),
        ) {
            Text(
                text = title,
                color = tokens.primary,
                fontSize = 11.5.sp,
                letterSpacing = 0.04.em,
                fontWeight = FontWeight.SemiBold,
                modifier = Modifier.padding(bottom = 8.dp),
            )
            content()
        }
    }

    @Composable
    fun FieldLabel(text: String, modifier: Modifier = Modifier) {
        Text(
            text = text,
            color = RosettaTheme.tokens.ink,
            fontSize = 12.5.sp,
            fontWeight = FontWeight.Medium,
            modifier = modifier.padding(bottom = 6.dp),
        )
    }

    @Composable
    fun SectionDivider() {
        HorizontalDivider(color = RosettaTheme.tokens.border, thickness = 0.75.dp)
    }

    @Composable
    fun <T> ChoicePillGrid(
        items: List<T>,
        selected: T,
        labelFor: @Composable (T) -> String,
        monoFor: (T) -> Boolean,
        onSelect: (T) -> Unit,
        columns: Int = 3,
    ) {
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            for (rowItems in items.chunked(columns)) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    for (item in rowItems) {
                        ChoicePill(
                            label = labelFor(item),
                            selected = item == selected,
                            mono = monoFor(item),
                            onClick = { onSelect(item) },
                            modifier = Modifier.weight(1f),
                        )
                    }
                }
            }
        }
    }

    @Composable
    fun ChoicePill(
        label: String,
        selected: Boolean,
        mono: Boolean,
        onClick: () -> Unit,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        Box(
            modifier = RosettaTheme.pressableSurface(
                shape = RosettaTheme.Shapes.pill,
                backgroundColor = if (selected) tokens.primary else tokens.card,
                modifier = modifier,
                borderColor = if (selected) tokens.primary else tokens.border,
                key = label,
                selected = selected,
                onClick = onClick,
            ).padding(horizontal = 10.dp, vertical = 7.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = label,
                color = if (selected) tokens.onPrimary else tokens.ink,
                fontFamily = if (mono) RosettaTheme.MonoFontFamily else RosettaTheme.SansFontFamily,
                fontSize = 12.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }

    @Composable
    fun <T> SegmentedChoiceRow(
        options: List<Pair<T, String>>,
        selected: T,
        onSelect: (T) -> Unit,
    ) {
        SegmentedRow(
            options = options.map { (value, label) -> SegmentOption(value, label) },
            selected = selected,
            onSelect = onSelect,
            containerColor = RosettaTheme.tokens.card,
        )
    }

    @OptIn(ExperimentalMaterial3Api::class)
    @Composable
    fun ValueSlider(
        value: Float,
        valueRange: ClosedFloatingPointRange<Float>,
        onValueChange: (Float) -> Unit,
    ) {
        val tokens = RosettaTheme.tokens
        val sliderState = remember(valueRange) {
            SliderState(value = value.coerceIn(valueRange), trackRange = valueRange)
        }
        LaunchedEffect(value) {
            if (!sliderState.isDragging && sliderState.value != value) {
                sliderState.value = value.coerceIn(valueRange)
            }
        }
        Slider(
            state = sliderState,
            onValueChange = { next ->
                sliderState.value = next
                onValueChange(next)
            },
            colors = SliderDefaults.colors(
                thumbColor = tokens.primary,
                activeTrackColor = tokens.primary,
                inactiveTrackColor = tokens.borderStrong,
            ),
        )
    }

    @Composable
    fun SwitchRow(
        title: String,
        subtitle: String,
        checked: Boolean,
        onCheckedChange: (Boolean) -> Unit,
    ) {
        val tokens = RosettaTheme.tokens
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .toggleable(
                    value = checked,
                    role = Role.Switch,
                    onValueChange = onCheckedChange,
                )
                .padding(vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = title,
                    color = tokens.ink,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.Medium,
                )
                Text(
                    text = subtitle,
                    color = tokens.inkMuted,
                    fontSize = 11.5.sp,
                )
            }
            Spacer(Modifier.width(12.dp))
            Switch(
                checked = checked,
                onCheckedChange = null,
                colors = SwitchDefaults.colors(
                    checkedThumbColor = tokens.onPrimary,
                    checkedTrackColor = tokens.primary,
                    uncheckedThumbColor = tokens.inkMuted,
                    uncheckedTrackColor = tokens.card,
                    uncheckedBorderColor = tokens.borderStrong,
                ),
            )
        }
    }
}
