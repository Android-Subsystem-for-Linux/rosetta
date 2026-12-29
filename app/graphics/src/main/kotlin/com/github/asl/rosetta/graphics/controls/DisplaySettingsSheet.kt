package com.github.asl.rosetta.graphics.controls

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.HorizontalDivider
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
        val externalCallbacks = externalCallbacksFor(actions)
        BoxWithConstraints(
            modifier = modifier.fillMaxWidth(),
            contentAlignment = Alignment.BottomCenter,
        ) {
            val landscapeTwoCol = maxWidth >= 560.dp && maxHeight < 480.dp
            val maxCardHeight = (maxHeight * if (landscapeTwoCol) 0.90f else 0.84f)
                .coerceAtLeast(240.dp)
            DisplayBottomSheet.Container(
                maxWidth = if (landscapeTwoCol) 680.dp else 520.dp,
                maxHeight = maxCardHeight,
                onDismiss = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
                bottomPadding = if (landscapeTwoCol) 12.dp else 14.dp,
            ) {
                SheetHeader(state = state, actions = actions)
                Spacer(Modifier.height(if (landscapeTwoCol) 10.dp else 12.dp))
                if (landscapeTwoCol) {
                    LandscapeBody(state, zoomState, actions, externalCallbacks)
                } else {
                    PortraitBody(state, zoomState, actions, externalCallbacks)
                }
            }
        }
    }

    @Composable
    private fun SheetHeader(state: DisplayUiState, actions: DisplayUiState.Actions) {
        val tokens = RosettaTheme.tokens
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
            Box(
                modifier = RosettaTheme.pressableSurface(
                    shape = RosettaTheme.Shapes.lg,
                    backgroundColor = tokens.primary,
                    onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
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
    private fun LandscapeBody(
        state: DisplayUiState,
        zoomState: FloatState,
        actions: DisplayUiState.Actions,
        externalCallbacks: DisplayExternalSettingsSection.Callbacks,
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
                DisplayExternalSettingsSection.Content(
                    prefs = state.prefs,
                    externalDisplay = state.externalDisplay,
                    pointerCaptured = state.client.pointerCaptured,
                    callbacks = externalCallbacks,
                )
                DisplaySection(state, zoomState, actions)
            }
            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                InputSection(state, actions)
                GesturesSection()
                SessionSection(state)
            }
        }
    }

    @Composable
    private fun PortraitBody(
        state: DisplayUiState,
        zoomState: FloatState,
        actions: DisplayUiState.Actions,
        externalCallbacks: DisplayExternalSettingsSection.Callbacks,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .verticalScroll(rememberScrollState()),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            DisplayExternalSettingsSection.Content(
                prefs = state.prefs,
                externalDisplay = state.externalDisplay,
                pointerCaptured = state.client.pointerCaptured,
                callbacks = externalCallbacks,
            )
            DisplaySection(state, zoomState, actions)
            InputSection(state, actions)
            GesturesSection()
            SessionSection(state)
            Spacer(Modifier.height(2.dp))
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
        DisplayControlPrimitives.SectionCard(
            title = stringResource(R.string.display_section_display),
        ) {
            DisplayControlPrimitives.FieldLabel(stringResource(R.string.display_scale_label))
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                for (rowPresets in scalePresets.chunked(3)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        for ((value, label) in rowPresets) {
                            DisplayControlPrimitives.ChoicePill(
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
            DisplayControlPrimitives.FieldLabel(stringResource(R.string.display_orientation_label))
            DisplayControlPrimitives.SegmentedChoiceRow(
                options = DisplayPreferences.OrientationMode.entries.map { mode ->
                    mode to stringResource(DisplayUiState.orientationLabelRes(mode))
                },
                selected = state.prefs.orientation,
                onSelect = actions::onSelectOrientation,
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
                onSelect = actions::onSelectCutoutMode,
            )

            Spacer(Modifier.height(12.dp))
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
    }

    @Composable
    private fun InputSection(state: DisplayUiState, actions: DisplayUiState.Actions) {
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
                    val snapped = (raw * 10f).roundToInt() / 10f
                    actions.onSetSensitivity(snapped)
                },
            )

            InputSwitches(state = state, actions = actions)
        }
    }

    @Composable
    private fun InputSwitches(state: DisplayUiState, actions: DisplayUiState.Actions) {
        val tokens = RosettaTheme.tokens
        HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
        DisplayControlPrimitives.SwitchRow(
            title = stringResource(R.string.display_natural_scroll),
            subtitle = stringResource(R.string.display_natural_scroll_desc),
            checked = state.prefs.naturalScroll,
            onCheckedChange = actions::onSetNaturalScroll,
        )
        HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
        DisplayControlPrimitives.SwitchRow(
            title = stringResource(R.string.display_virtual_mouse_setting),
            subtitle = stringResource(R.string.display_virtual_mouse_desc),
            checked = state.prefs.showVirtualMouse,
            onCheckedChange = actions::onSetVirtualMouse,
        )
        HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
        DisplayControlPrimitives.SwitchRow(
            title = stringResource(R.string.display_auto_keyboard),
            subtitle = stringResource(R.string.display_auto_keyboard_desc),
            checked = state.prefs.autoShowKeyboard,
            onCheckedChange = actions::onSetAutoShowKeyboard,
        )
        HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
        DisplayControlPrimitives.SwitchRow(
            title = stringResource(R.string.display_edge_peek),
            subtitle = stringResource(R.string.display_edge_peek_desc),
            checked = state.prefs.edgePeekHandle,
            onCheckedChange = actions::onSetEdgePeekHandle,
        )
        HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
        DisplayControlPrimitives.SwitchRow(
            title = stringResource(R.string.display_mt_long_press),
            subtitle = stringResource(R.string.display_mt_long_press_desc),
            checked = state.prefs.multitouchLongPress,
            onCheckedChange = actions::onSetMultitouchLongPress,
        )
        HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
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
            selected = state.prefs.backKeyAction,
            onSelect = actions::onSelectBackKeyAction,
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

    private fun externalCallbacksFor(
        actions: DisplayUiState.Actions,
    ): DisplayExternalSettingsSection.Callbacks = DisplayExternalSettingsSection.Callbacks(
        onStartProjection = actions::onStartExternalProjection,
        onStopProjection = actions::onStopExternalProjection,
        onSelectExternalMode = actions::onSelectExternalDisplayMode,
        onSetAutoProject = actions::onSetExtDisplayAutoProject,
        onSelectResolutionPreset = actions::onSelectExternalResolutionPreset,
        onSetOledDim = actions::onSetExtOledDim,
        onTogglePointerCapture = actions::onTogglePointerCapture,
        onSetTouchpadSensitivity = actions::onSetTouchpadSensitivity,
        onSetTouchpadNaturalScroll = actions::onSetTouchpadNaturalScroll,
        onSetTouchpadThreeFingerMiddleDrag = actions::onSetTouchpadThreeFingerMiddleDrag,
        onSelectTabletMode = actions::onSelectTabletMode,
        onSetTabletForceProportions = actions::onSetTabletForceProportions,
        onSelectTabletAreaScale = actions::onSelectTabletAreaScale,
        onSetTabletLeftHanded = actions::onSetTabletLeftHanded,
        onSelectExpressKeysOnLeft = actions::onSelectExpressKeysOnLeft,
    )
}
