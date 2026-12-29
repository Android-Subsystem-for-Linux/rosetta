package com.github.asl.rosetta.graphics.controls

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.FloatState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.github.asl.rosetta.graphics.DisplayUiState
import com.github.asl.rosetta.graphics.R
import com.github.asl.rosetta.preferences.DisplayPreferences
import com.github.asl.rosetta.ui.theme.RosettaTheme
import com.github.asl.sys.graphics.client.DisplayClient
import com.github.asl.sys.graphics.client.TouchMode
import java.util.Locale
import kotlin.math.roundToInt

/**
 * Responsive Material 3 settings sheet for `DisplayController`:
 * grouped cards with external display & companion settings, DPI scale, orientation, zoom &
 * sensitivity sliders, switches, structured gesture reference, and live Wayland/GPU diagnostics.
 */
internal object DisplaySettingsSheet {
    private val SCALE_CHOICES = listOf(
        DisplayPreferences.SCALE_AUTO,
        1.0f,
        1.5f,
        2.0f,
        2.5f,
        3.0f,
    )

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
        prefs: DisplayPreferences,
        zoomState: FloatState,
        actions: DisplayUiState.Actions,
        modifier: Modifier = Modifier,
    ) {
        DisplayBottomSheet.ResponsiveContainer(
            portraitMaxWidth = 520.dp,
            landscapeMaxWidth = 680.dp,
            portraitMaxHeight = { (it * 0.84f).coerceAtLeast(240.dp) },
            landscapeMaxHeight = { (it * 0.90f).coerceAtLeast(240.dp) },
            onDismiss = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
            modifier = modifier,
            portraitBottomPadding = 14.dp,
            landscapeBottomPadding = 12.dp,
        ) { landscapeTwoCol ->
            SheetHeader(state = state, actions = actions)
            Spacer(Modifier.height(if (landscapeTwoCol) 10.dp else 12.dp))
            if (landscapeTwoCol) {
                LandscapeBody(state, prefs, zoomState, actions)
            } else {
                PortraitBody(state, prefs, zoomState, actions)
            }
        }
    }

    @Composable
    private fun SheetHeader(state: DisplayUiState, actions: DisplayUiState.Actions) {
        val backTarget = if (state.client.isProjectingExternal) {
            DisplayUiState.ActivePanel.NONE
        } else {
            DisplayUiState.ActivePanel.HUB
        }
        DisplayBottomSheet.SubHeader(
            title = stringResource(R.string.display_sheet_title),
            subtitle = state.logicalStatusText(),
            onBack = { actions.onOpenPanel(backTarget) },
        ) {
            DisplayControlPrimitives.ActionPill(
                label = stringResource(R.string.display_done),
                onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
            )
        }
    }

    @Composable
    private fun LandscapeBody(
        state: DisplayUiState,
        prefs: DisplayPreferences,
        zoomState: FloatState,
        actions: DisplayUiState.Actions,
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .verticalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(12.dp),
            verticalAlignment = Alignment.Top,
        ) {
            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                ExternalSection(state, prefs, actions)
                DisplaySection(state, prefs, zoomState, actions)
            }
            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                InputSection(state, prefs, actions)
                GesturesSection()
                SessionSection(state)
            }
        }
    }

    @Composable
    private fun PortraitBody(
        state: DisplayUiState,
        prefs: DisplayPreferences,
        zoomState: FloatState,
        actions: DisplayUiState.Actions,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .verticalScroll(rememberScrollState()),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            ExternalSection(state, prefs, actions)
            DisplaySection(state, prefs, zoomState, actions)
            InputSection(state, prefs, actions)
            GesturesSection()
            SessionSection(state)
            Spacer(Modifier.height(2.dp))
        }
    }

    @Composable
    private fun ExternalSection(
        state: DisplayUiState,
        prefs: DisplayPreferences,
        actions: DisplayUiState.Actions,
    ) {
        DisplayExternalSettingsSection.Content(
            snapshot = state.prefs,
            prefs = prefs,
            externalDisplay = state.externalDisplay,
            pointerCaptured = state.client.pointerCaptured,
            onStartProjection = actions::onStartExternalProjection,
            onStopProjection = actions::onStopExternalProjection,
            onTogglePointerCapture = actions::onTogglePointerCapture,
            onSetOledDim = actions::onSetExtOledDim,
        )
    }

    @Composable
    private fun DisplaySection(
        state: DisplayUiState,
        prefs: DisplayPreferences,
        zoomState: FloatState,
        actions: DisplayUiState.Actions,
    ) {
        DisplayControlPrimitives.SectionCard(
            title = stringResource(R.string.display_section_display),
        ) {
            DisplayControlPrimitives.FieldLabel(stringResource(R.string.display_scale_label))
            DisplayControlPrimitives.ChoicePillGrid(
                items = SCALE_CHOICES,
                selected = state.prefs.scaleChoice,
                labelFor = { value ->
                    if (value <= 0f) {
                        stringResource(R.string.display_auto)
                    } else {
                        String.format(Locale.US, "%.1f×", value)
                    }
                },
                monoFor = { value -> value > 0f },
                onSelect = prefs::setScaleChoice,
            )

            Spacer(Modifier.height(12.dp))
            DisplayControlPrimitives.FieldLabel(stringResource(R.string.display_orientation_label))
            DisplayControlPrimitives.SegmentedChoiceRow(
                options = DisplayPreferences.OrientationMode.entries.map { mode ->
                    mode to stringResource(DisplayUiState.orientationLabelRes(mode))
                },
                selected = state.prefs.orientation,
                onSelect = prefs::setOrientation,
            )

            Spacer(Modifier.height(12.dp))
            DisplayControlPrimitives.FieldLabel(stringResource(R.string.display_cutout_label))
            DisplayControlPrimitives.SegmentedChoiceRow(
                options = listOf(
                    DisplayClient.CutoutMode.AVOID to
                        stringResource(R.string.display_cutout_avoid),
                    DisplayClient.CutoutMode.EXTEND to
                        stringResource(R.string.display_cutout_extend),
                ),
                selected = state.prefs.cutoutMode,
                onSelect = prefs::setCutoutMode,
            )

            Spacer(Modifier.height(12.dp))
            ZoomControl(zoomState = zoomState, actions = actions)
        }
    }

    @Composable
    private fun ZoomControl(zoomState: FloatState, actions: DisplayUiState.Actions) {
        val tokens = RosettaTheme.tokens
        val zoom = zoomState.floatValue
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            DisplayControlPrimitives.FieldLabel(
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
                DisplayControlPrimitives.ChoicePill(
                    label = stringResource(R.string.display_action_zoom_reset),
                    selected = true,
                    mono = false,
                    onClick = actions::onResetZoom,
                )
            }
        }
        DisplayControlPrimitives.ValueSlider(
            value = zoom.coerceIn(1.0f, 4.0f),
            valueRange = 1.0f..4.0f,
            onValueChange = actions::onSetZoom,
        )
    }

    @Composable
    private fun InputSection(
        state: DisplayUiState,
        prefs: DisplayPreferences,
        actions: DisplayUiState.Actions,
    ) {
        val tokens = RosettaTheme.tokens
        val modeDesc = when (state.prefs.touchMode) {
            TouchMode.TOUCHPAD -> stringResource(R.string.display_mode_pad_desc)
            TouchMode.TOUCH_POINTER -> stringResource(R.string.display_mode_pointer_desc)
            TouchMode.MULTITOUCH -> stringResource(R.string.display_mode_multitouch_desc)
        }
        DisplayControlPrimitives.SectionCard(
            title = stringResource(R.string.display_section_input),
        ) {
            DisplayControlPrimitives.FieldLabel(stringResource(R.string.display_input_label))
            DisplayControlPrimitives.SegmentedChoiceRow(
                options = listOf(
                    TouchMode.TOUCHPAD,
                    TouchMode.TOUCH_POINTER,
                    TouchMode.MULTITOUCH,
                ).map { mode ->
                    mode to stringResource(DisplayUiState.touchModeLabelRes(mode))
                },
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
                DisplayControlPrimitives.FieldLabel(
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
            DisplayControlPrimitives.ValueSlider(
                value = state.prefs.sensitivity,
                valueRange = DisplayPreferences.MIN_SENSITIVITY..DisplayPreferences.MAX_SENSITIVITY,
                onValueChange = { raw ->
                    prefs.setSensitivity((raw * 10f).roundToInt() / 10f)
                },
            )

            InputSwitches(snapshot = state.prefs, prefs = prefs)
        }
    }

    @Composable
    private fun InputSwitches(snapshot: DisplayPreferences.Snapshot, prefs: DisplayPreferences) {
        DisplayControlPrimitives.SectionDivider()
        DisplayControlPrimitives.SwitchRow(
            title = stringResource(R.string.display_natural_scroll),
            subtitle = stringResource(R.string.display_natural_scroll_desc),
            checked = snapshot.naturalScroll,
            onCheckedChange = prefs::setNaturalScroll,
        )
        DisplayControlPrimitives.SectionDivider()
        DisplayControlPrimitives.SwitchRow(
            title = stringResource(R.string.display_virtual_mouse_setting),
            subtitle = stringResource(R.string.display_virtual_mouse_desc),
            checked = snapshot.showVirtualMouse,
            onCheckedChange = prefs::setShowVirtualMouse,
        )
        DisplayControlPrimitives.SectionDivider()
        DisplayControlPrimitives.SwitchRow(
            title = stringResource(R.string.display_auto_keyboard),
            subtitle = stringResource(R.string.display_auto_keyboard_desc),
            checked = snapshot.autoShowKeyboard,
            onCheckedChange = prefs::setAutoShowKeyboard,
        )
        DisplayControlPrimitives.SectionDivider()
        DisplayControlPrimitives.SwitchRow(
            title = stringResource(R.string.display_edge_peek),
            subtitle = stringResource(R.string.display_edge_peek_desc),
            checked = snapshot.edgePeekHandle,
            onCheckedChange = prefs::setEdgePeekHandle,
        )
        DisplayControlPrimitives.SectionDivider()
        DisplayControlPrimitives.SwitchRow(
            title = stringResource(R.string.display_mt_long_press),
            subtitle = stringResource(R.string.display_mt_long_press_desc),
            checked = snapshot.multitouchLongPress,
            onCheckedChange = prefs::setMultitouchLongPress,
        )
        DisplayControlPrimitives.SectionDivider()
        Spacer(Modifier.height(10.dp))
        DisplayControlPrimitives.FieldLabel(stringResource(R.string.display_back_action_label))
        DisplayControlPrimitives.SegmentedChoiceRow(
            options = listOf(
                DisplayPreferences.BackKeyAction.ESC to
                    stringResource(R.string.display_back_action_esc),
                DisplayPreferences.BackKeyAction.ALT_LEFT to
                    stringResource(R.string.display_back_action_alt_left),
                DisplayPreferences.BackKeyAction.SUPER to
                    stringResource(R.string.display_shortcut_overview),
            ),
            selected = snapshot.backKeyAction,
            onSelect = prefs::setBackKeyAction,
        )
    }

    @Composable
    private fun GesturesSection() {
        val tokens = RosettaTheme.tokens
        DisplayControlPrimitives.SectionCard(
            title = stringResource(R.string.display_section_gestures),
        ) {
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
        val ds = state.client.display
        val renderer = ds.gpuRenderer.ifBlank { "GPU" }
        val hudText = stringResource(R.string.display_hud_format, renderer)
        DisplayControlPrimitives.SectionCard(
            title = stringResource(R.string.display_section_session),
        ) {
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
}
