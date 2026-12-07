package com.github.rosetta.app

import androidx.compose.foundation.LocalIndication
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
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
import androidx.compose.runtime.FloatState
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import com.github.rosetta.app.RosettaTheme.elevatedSurface
import com.github.rosetta.app.RosettaTheme.scaleOf
import com.github.rosetta.sys.display.DisplayInputBridge
import java.util.Locale
import kotlin.math.roundToInt

/**
 * Responsive Material 3 settings sheet for [DisplayActivity]:
 * grouped cards with DPI scale, orientation, zoom & sensitivity sliders, switches,
 * structured gesture reference, and live Wayland/GPU diagnostics.
 */
internal object DisplaySettingsSheet {
    private val GESTURE_ITEMS = listOf(
        R.string.display_gesture_move_k to R.string.display_gesture_move_v,
        R.string.display_gesture_left_k to R.string.display_gesture_left_v,
        R.string.display_gesture_right_k to R.string.display_gesture_right_v,
        R.string.display_gesture_drag_k to R.string.display_gesture_drag_v,
        R.string.display_gesture_scroll_k to R.string.display_gesture_scroll_v,
        R.string.display_gesture_zoom_k to R.string.display_gesture_zoom_v,
        R.string.display_gesture_ime_k to R.string.display_gesture_ime_v,
    )

    @Composable
    fun Content(
        state: DisplayUiState,
        zoomState: FloatState,
        actions: DisplayUiState.Actions,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        BoxWithConstraints(
            modifier = modifier.fillMaxWidth(),
            contentAlignment = Alignment.BottomCenter,
        ) {
            val maxCardHeight = (maxHeight * 0.84f).coerceAtLeast(240.dp)
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .widthIn(max = 520.dp)
                    .heightIn(max = maxCardHeight)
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
                    .padding(start = 16.dp, top = 10.dp, end = 16.dp, bottom = 14.dp),
            ) {
                Box(modifier = Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
                    RosettaTheme.SheetDragHandle()
                }
                Spacer(Modifier.height(10.dp))
                SheetHeader(
                    state = state,
                    onBack = { actions.onOpenPanel(DisplayUiState.ActivePanel.HUB) },
                    onDone = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
                )
                Spacer(Modifier.height(12.dp))
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .verticalScroll(rememberScrollState()),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    DisplaySection(state, zoomState, actions)
                    InputSection(state, actions)
                    GesturesSection()
                    SessionSection(state)
                    Spacer(Modifier.height(2.dp))
                }
            }
        }
    }

    @Composable
    private fun SheetHeader(state: DisplayUiState, onBack: () -> Unit, onDone: () -> Unit) {
        val tokens = RosettaTheme.tokens
        val backInteraction = remember { MutableInteractionSource() }
        val doneInteraction = remember { MutableInteractionSource() }
        val backScale = RosettaTheme.rememberPressScale(backInteraction)
        val doneScale = RosettaTheme.rememberPressScale(doneInteraction)

        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = Modifier
                    .scaleOf(backScale)
                    .size(32.dp)
                    .clip(RosettaTheme.Shapes.md)
                    .background(tokens.surfaceSubtle)
                    .border(1.dp, tokens.border, RosettaTheme.Shapes.md)
                    .clickable(
                        interactionSource = backInteraction,
                        indication = LocalIndication.current,
                        onClick = onBack,
                    ),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = DisplayIcons.ArrowBack,
                    contentDescription = stringResource(R.string.display_back),
                    tint = tokens.ink,
                    modifier = Modifier.size(16.dp),
                )
            }
            Spacer(Modifier.width(10.dp))
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = stringResource(R.string.display_sheet_title),
                    color = tokens.ink,
                    fontSize = 15.5.sp,
                    letterSpacing = (-0.01).em,
                    fontWeight = FontWeight.SemiBold,
                )
                Text(
                    text = logicalStatusText(state),
                    color = tokens.inkMuted,
                    fontFamily = RosettaTheme.MonoFontFamily,
                    fontSize = 11.5.sp,
                )
            }
            Box(
                modifier = Modifier
                    .scaleOf(doneScale)
                    .clip(RosettaTheme.Shapes.lg)
                    .background(tokens.primary)
                    .clickable(
                        interactionSource = doneInteraction,
                        indication = LocalIndication.current,
                        onClick = onDone,
                    )
                    .padding(horizontal = 14.dp, vertical = 7.dp),
            ) {
                Text(
                    text = stringResource(R.string.display_done),
                    color = tokens.onPrimary,
                    fontSize = 12.5.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
        }
    }

    @Composable
    private fun DisplaySection(
        state: DisplayUiState,
        zoomState: FloatState,
        actions: DisplayUiState.Actions,
    ) {
        val tokens = RosettaTheme.tokens
        val zoom = zoomState.floatValue
        val scalePresets = listOf(
            DisplayPreferences.SCALE_AUTO to stringResource(R.string.display_scale_auto),
            1.0f to "1.0×",
            1.5f to "1.5×",
            2.0f to "2.0×",
            2.5f to "2.5×",
            3.0f to "3.0×",
        )
        SectionCard(title = stringResource(R.string.display_section_display)) {
            FieldLabel(stringResource(R.string.display_scale_label))
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                for ((value, label) in scalePresets) {
                    ChoicePill(
                        label = label,
                        selected = state.scaleChoice == value,
                        mono = value > 0f,
                        onClick = { actions.onSelectScale(value) },
                    )
                }
            }

            Spacer(Modifier.height(12.dp))
            FieldLabel(stringResource(R.string.display_orientation_label))
            SegmentedChoiceRow(
                options = listOf(
                    DisplayPreferences.OrientationMode.AUTO to
                        stringResource(R.string.display_orient_auto),
                    DisplayPreferences.OrientationMode.LANDSCAPE to
                        stringResource(R.string.display_orient_land),
                    DisplayPreferences.OrientationMode.PORTRAIT to
                        stringResource(R.string.display_orient_port),
                ),
                selected = state.orientation,
                onSelect = actions::onSelectOrientation,
            )

            Spacer(Modifier.height(12.dp))
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                FieldLabel(
                    text = stringResource(R.string.display_zoom_label),
                    modifier = Modifier.weight(1f),
                )
                Text(
                    text = String.format(Locale.US, "%.2f×", zoom),
                    color = tokens.primary,
                    fontFamily = RosettaTheme.MonoFontFamily,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                )
                if (zoom > 1.02f) {
                    Spacer(Modifier.width(8.dp))
                    ChoicePill(
                        label = stringResource(R.string.display_reset_zoom),
                        selected = true,
                        mono = false,
                        onClick = actions::onResetZoom,
                    )
                }
            }
            ValueSlider(
                value = zoom.coerceIn(1.0f, 4.0f),
                valueRange = 1.0f..4.0f,
                onValueChange = actions::onSetZoom,
            )
        }
    }

    @Composable
    private fun InputSection(state: DisplayUiState, actions: DisplayUiState.Actions) {
        val tokens = RosettaTheme.tokens
        val modeDesc = when (state.touchMode) {
            DisplayInputBridge.TouchMode.TOUCHPAD -> stringResource(R.string.display_mode_pad_desc)

            DisplayInputBridge.TouchMode.TOUCH_POINTER ->
                stringResource(R.string.display_mode_pointer_desc)

            DisplayInputBridge.TouchMode.MULTITOUCH ->
                stringResource(R.string.display_mode_multitouch_desc)
        }
        SectionCard(title = stringResource(R.string.display_section_input)) {
            FieldLabel(stringResource(R.string.display_input_label))
            SegmentedChoiceRow(
                options = listOf(
                    DisplayInputBridge.TouchMode.TOUCHPAD to
                        stringResource(R.string.display_mode_pad),
                    DisplayInputBridge.TouchMode.TOUCH_POINTER to
                        stringResource(R.string.display_mode_pointer),
                    DisplayInputBridge.TouchMode.MULTITOUCH to
                        stringResource(R.string.display_mode_multitouch),
                ),
                selected = state.touchMode,
                onSelect = actions::onSelectTouchMode,
            )
            Spacer(Modifier.height(6.dp))
            Text(
                text = modeDesc,
                color = tokens.inkMuted,
                fontSize = 11.5.sp,
            )

            Spacer(Modifier.height(12.dp))
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                FieldLabel(
                    text = stringResource(R.string.display_sensitivity_label),
                    modifier = Modifier.weight(1f),
                )
                Text(
                    text = String.format(Locale.US, "%.1f×", state.sensitivity),
                    color = tokens.primary,
                    fontFamily = RosettaTheme.MonoFontFamily,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
            ValueSlider(
                value = state.sensitivity,
                valueRange = DisplayPreferences.MIN_SENSITIVITY..DisplayPreferences.MAX_SENSITIVITY,
                onValueChange = { raw ->
                    val snapped = (raw * 10f).roundToInt() / 10f
                    actions.onSetSensitivity(snapped)
                },
            )

            HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
            SwitchRow(
                title = stringResource(R.string.display_natural_scroll),
                subtitle = stringResource(R.string.display_natural_scroll_desc),
                checked = state.naturalScroll,
                onCheckedChange = actions::onSetNaturalScroll,
            )
            HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
            SwitchRow(
                title = stringResource(R.string.display_virtual_mouse_setting),
                subtitle = stringResource(R.string.display_virtual_mouse_desc),
                checked = state.showVirtualMouse,
                onCheckedChange = actions::onSetVirtualMouse,
            )
            HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
            SwitchRow(
                title = stringResource(R.string.display_auto_keyboard),
                subtitle = stringResource(R.string.display_auto_keyboard_desc),
                checked = state.autoShowKeyboard,
                onCheckedChange = actions::onSetAutoShowKeyboard,
            )
            HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
            SwitchRow(
                title = stringResource(R.string.display_edge_peek),
                subtitle = stringResource(R.string.display_edge_peek_desc),
                checked = state.edgePeekHandle,
                onCheckedChange = actions::onSetEdgePeekHandle,
            )
        }
    }

    @Composable
    private fun GesturesSection() {
        val tokens = RosettaTheme.tokens
        SectionCard(title = stringResource(R.string.display_section_gestures)) {
            Column(verticalArrangement = Arrangement.spacedBy(7.dp)) {
                for ((gestureRes, descRes) in GESTURE_ITEMS) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Box(
                            modifier = Modifier
                                .background(tokens.card, RosettaTheme.Shapes.sm)
                                .border(1.dp, tokens.border, RosettaTheme.Shapes.sm)
                                .padding(horizontal = 8.dp, vertical = 4.dp),
                        ) {
                            Text(
                                text = stringResource(gestureRes),
                                color = tokens.ink,
                                fontSize = 11.5.sp,
                                fontWeight = FontWeight.SemiBold,
                            )
                        }
                        Spacer(Modifier.width(10.dp))
                        Text(
                            text = stringResource(descRes),
                            color = tokens.inkMuted,
                            fontSize = 12.sp,
                            modifier = Modifier.weight(1f),
                        )
                    }
                }
            }
        }
    }

    @Composable
    private fun SessionSection(state: DisplayUiState) {
        val tokens = RosettaTheme.tokens
        val ds = state.displayState
        val renderer = ds.gpuRenderer.ifBlank { "GPU" }
        val hudText = if (ds.pointerLocked) {
            stringResource(R.string.display_hud_locked_format, renderer)
        } else {
            stringResource(R.string.display_hud_format, renderer)
        }
        SectionCard(title = stringResource(R.string.display_section_session)) {
            if (state.containerName.isNotBlank()) {
                Text(
                    text = state.containerName,
                    color = tokens.ink,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                )
                Spacer(Modifier.height(3.dp))
            }
            Text(
                text = hudText,
                color = tokens.inkMuted,
                fontFamily = RosettaTheme.MonoFontFamily,
                fontSize = 11.5.sp,
            )
            Spacer(Modifier.height(4.dp))
            Text(
                text = stringResource(R.string.display_fonts_notice),
                color = tokens.inkMuted,
                fontSize = 11.sp,
            )
        }
    }

    @Composable
    private fun SectionCard(title: String, content: @Composable () -> Unit) {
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
    private fun FieldLabel(text: String, modifier: Modifier = Modifier) {
        Text(
            text = text,
            color = RosettaTheme.tokens.ink,
            fontSize = 12.5.sp,
            fontWeight = FontWeight.Medium,
            modifier = modifier.padding(bottom = 6.dp),
        )
    }

    @Composable
    private fun ChoicePill(label: String, selected: Boolean, mono: Boolean, onClick: () -> Unit) {
        val tokens = RosettaTheme.tokens
        val interaction = remember(label) { MutableInteractionSource() }
        val scale = RosettaTheme.rememberPressScale(interaction)
        Box(
            modifier = Modifier
                .scaleOf(scale)
                .clip(RosettaTheme.Shapes.pill)
                .background(if (selected) tokens.primary else tokens.card)
                .border(
                    1.dp,
                    if (selected) tokens.primary else tokens.border,
                    RosettaTheme.Shapes.pill,
                )
                .clickable(
                    interactionSource = interaction,
                    indication = LocalIndication.current,
                    onClick = onClick,
                )
                .padding(horizontal = 12.dp, vertical = 7.dp),
        ) {
            Text(
                text = label,
                color = if (selected) tokens.onPrimary else tokens.ink,
                fontFamily = if (mono) RosettaTheme.MonoFontFamily else RosettaTheme.SansFontFamily,
                fontSize = 12.sp,
                fontWeight = FontWeight.SemiBold,
            )
        }
    }

    @Composable
    private fun <T> SegmentedChoiceRow(
        options: List<Pair<T, String>>,
        selected: T,
        onSelect: (T) -> Unit,
    ) {
        val tokens = RosettaTheme.tokens
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(tokens.card, RosettaTheme.Shapes.lg)
                .border(1.dp, tokens.border, RosettaTheme.Shapes.lg)
                .padding(3.dp),
            horizontalArrangement = Arrangement.spacedBy(3.dp),
        ) {
            for ((value, label) in options) {
                val active = value == selected
                val interaction = remember(value) { MutableInteractionSource() }
                val scale = RosettaTheme.rememberPressScale(interaction)
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .scaleOf(scale)
                        .clip(RosettaTheme.Shapes.md)
                        .background(if (active) tokens.primary else tokens.card)
                        .clickable(
                            interactionSource = interaction,
                            indication = LocalIndication.current,
                        ) { onSelect(value) }
                        .padding(vertical = 7.dp, horizontal = 4.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = label,
                        color = if (active) tokens.onPrimary else tokens.ink,
                        fontSize = 12.sp,
                        fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }

    @OptIn(ExperimentalMaterial3Api::class)
    @Composable
    private fun ValueSlider(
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
    private fun SwitchRow(
        title: String,
        subtitle: String,
        checked: Boolean,
        onCheckedChange: (Boolean) -> Unit,
    ) {
        val tokens = RosettaTheme.tokens
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clickable { onCheckedChange(!checked) }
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
                onCheckedChange = onCheckedChange,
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

    @Composable
    private fun logicalStatusText(state: DisplayUiState): String {
        val ds = state.displayState
        val hz = if (ds.refreshMhz > 0) ds.refreshMhz / 1000 else 60
        val logicalW = (ds.width / state.resolvedScale.coerceAtLeast(1f)).roundToInt()
        val logicalH = (ds.height / state.resolvedScale.coerceAtLeast(1f)).roundToInt()
        return if (logicalW > 0 && logicalH > 0) {
            val scaleStr = String.format(Locale.US, "%.1f×", state.resolvedScale)
            stringResource(R.string.display_status_logical, logicalW, logicalH, scaleStr, hz)
        } else {
            stringResource(R.string.display_status_hz, hz)
        }
    }
}
