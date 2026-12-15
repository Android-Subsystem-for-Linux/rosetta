package com.github.rosetta.app.display.controls

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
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
import androidx.compose.foundation.selection.toggleable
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
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import com.github.rosetta.app.R
import com.github.rosetta.app.display.DisplayUiState
import com.github.rosetta.app.preferences.DisplayPreferences
import com.github.rosetta.app.ui.theme.RosettaTheme
import com.github.rosetta.app.ui.theme.RosettaTheme.elevatedSurface
import com.github.rosetta.sys.display.activity.TouchMode
import java.util.Locale
import kotlin.math.roundToInt

/**
 * Responsive Material 3 settings sheet for `DisplayController`:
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
        R.string.display_gesture_overview_k to R.string.display_gesture_overview_v,
        R.string.display_gesture_panel_k to R.string.display_gesture_panel_v,
        R.string.display_gesture_switch_k to R.string.display_gesture_switch_v,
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
                    .widthIn(max = 520.dp)
                    .fillMaxWidth()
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
                RosettaTheme.SheetDragHandle(
                    onDismiss = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
                )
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

        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = RosettaTheme.pressableSurface(
                    shape = RosettaTheme.Shapes.md,
                    backgroundColor = tokens.surfaceSubtle,
                    modifier = Modifier.size(32.dp),
                    borderColor = tokens.border,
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
                    text = state.logicalStatusText(),
                    color = tokens.inkMuted,
                    fontFamily = RosettaTheme.MonoFontFamily,
                    fontSize = 11.5.sp,
                )
            }
            Box(
                modifier = RosettaTheme.pressableSurface(
                    shape = RosettaTheme.Shapes.lg,
                    backgroundColor = tokens.primary,
                    onClick = onDone,
                ).padding(horizontal = 14.dp, vertical = 7.dp),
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
            DisplayPreferences.SCALE_AUTO to stringResource(R.string.display_auto),
            1.0f to "1.0×",
            1.5f to "1.5×",
            2.0f to "2.0×",
            2.5f to "2.5×",
            3.0f to "3.0×",
        )
        SectionCard(title = stringResource(R.string.display_section_display)) {
            FieldLabel(stringResource(R.string.display_scale_label))
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                for (rowPresets in scalePresets.chunked(3)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        for ((value, label) in rowPresets) {
                            ChoicePill(
                                label = label,
                                selected = state.prefs.scaleChoice == value,
                                mono = value > 0f,
                                onClick = { actions.onSelectScale(value) },
                                modifier = Modifier.weight(1f),
                            )
                        }
                    }
                }
            }

            Spacer(Modifier.height(12.dp))
            FieldLabel(stringResource(R.string.display_orientation_label))
            SegmentedChoiceRow(
                options = listOf(
                    DisplayPreferences.OrientationMode.AUTO to
                        stringResource(R.string.display_auto),
                    DisplayPreferences.OrientationMode.LANDSCAPE to
                        stringResource(R.string.display_orient_land),
                    DisplayPreferences.OrientationMode.PORTRAIT to
                        stringResource(R.string.display_orient_port),
                ),
                selected = state.prefs.orientation,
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
                        label = stringResource(R.string.display_action_zoom_reset),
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
        val modeDesc = when (state.prefs.touchMode) {
            TouchMode.TOUCHPAD -> stringResource(R.string.display_mode_pad_desc)
            TouchMode.TOUCH_POINTER -> stringResource(R.string.display_mode_pointer_desc)
            TouchMode.MULTITOUCH -> stringResource(R.string.display_mode_multitouch_desc)
        }
        SectionCard(title = stringResource(R.string.display_section_input)) {
            FieldLabel(stringResource(R.string.display_input_label))
            SegmentedChoiceRow(
                options = listOf(
                    TouchMode.TOUCHPAD to stringResource(R.string.display_mode_pad),
                    TouchMode.TOUCH_POINTER to stringResource(R.string.display_mode_pointer),
                    TouchMode.MULTITOUCH to stringResource(R.string.display_mode_multitouch),
                ),
                selected = state.prefs.touchMode,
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
                    text = String.format(Locale.US, "%.1f×", state.prefs.sensitivity),
                    color = tokens.primary,
                    fontFamily = RosettaTheme.MonoFontFamily,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
            ValueSlider(
                value = state.prefs.sensitivity,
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
                checked = state.prefs.naturalScroll,
                onCheckedChange = actions::onSetNaturalScroll,
            )
            HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
            SwitchRow(
                title = stringResource(R.string.display_virtual_mouse_setting),
                subtitle = stringResource(R.string.display_virtual_mouse_desc),
                checked = state.prefs.showVirtualMouse,
                onCheckedChange = actions::onSetVirtualMouse,
            )
            HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
            SwitchRow(
                title = stringResource(R.string.display_auto_keyboard),
                subtitle = stringResource(R.string.display_auto_keyboard_desc),
                checked = state.prefs.autoShowKeyboard,
                onCheckedChange = actions::onSetAutoShowKeyboard,
            )
            HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
            SwitchRow(
                title = stringResource(R.string.display_edge_peek),
                subtitle = stringResource(R.string.display_edge_peek_desc),
                checked = state.prefs.edgePeekHandle,
                onCheckedChange = actions::onSetEdgePeekHandle,
            )
            HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
            SwitchRow(
                title = stringResource(R.string.display_mt_long_press),
                subtitle = stringResource(R.string.display_mt_long_press_desc),
                checked = state.prefs.multitouchLongPress,
                onCheckedChange = actions::onSetMultitouchLongPress,
            )
            HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
            Spacer(Modifier.height(10.dp))
            FieldLabel(stringResource(R.string.display_back_action_label))
            SegmentedChoiceRow(
                options = listOf(
                    DisplayPreferences.BackKeyAction.ESC to
                        stringResource(R.string.display_back_action_esc),
                    DisplayPreferences.BackKeyAction.ALT_LEFT to
                        stringResource(R.string.display_back_action_alt_left),
                    DisplayPreferences.BackKeyAction.SUPER to
                        stringResource(R.string.display_shortcut_overview),
                ),
                selected = state.prefs.backKeyAction,
                onSelect = actions::onSelectBackKeyAction,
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
        val hudText = stringResource(R.string.display_hud_format, renderer)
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
    private fun ChoicePill(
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
                Box(
                    modifier = RosettaTheme.pressableSurface(
                        shape = RosettaTheme.Shapes.md,
                        backgroundColor = if (active) tokens.primary else tokens.card,
                        modifier = Modifier.weight(1f),
                        key = value,
                        selected = active,
                        onClick = { onSelect(value) },
                    ).padding(vertical = 7.dp, horizontal = 4.dp),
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
