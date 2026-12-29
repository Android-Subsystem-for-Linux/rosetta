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
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.github.asl.rosetta.graphics.DisplayUiState
import com.github.asl.rosetta.graphics.R
import com.github.asl.rosetta.preferences.DisplayPreferences
import com.github.asl.rosetta.ui.theme.RosettaTheme
import com.github.asl.sys.graphics.client.DisplayClient
import com.github.asl.sys.graphics.client.TabletMode
import java.util.Locale
import kotlin.math.roundToInt

/**
 * Material 3 settings section covering external display projection policy, hot-switchable
 * resolution presets, OLED dim, pointer capture, companion touchpad, and graphics tablet options.
 */
internal object DisplayExternalSettingsSection {
    private val RESOLUTION_PRESETS = listOf(
        DisplayClient.ExternalResolutionPreset.AUTO,
        DisplayClient.ExternalResolutionPreset.FIT_1080P,
        DisplayClient.ExternalResolutionPreset.FIT_1440P,
        DisplayClient.ExternalResolutionPreset.FIT_720P,
        DisplayClient.ExternalResolutionPreset.NATIVE_1X,
        DisplayClient.ExternalResolutionPreset.NATIVE_2X,
    )

    private val TABLET_SCALES = listOf(
        1.0f to "100%",
        0.75f to "75%",
        0.5f to "50%",
    )

    data class Callbacks(
        val onStartProjection: (() -> Unit)? = null,
        val onStopProjection: (() -> Unit)? = null,
        val onSelectExternalMode: (DisplayClient.ExternalDisplayMode) -> Unit,
        val onSetAutoProject: (Boolean) -> Unit,
        val onSelectResolutionPreset: (DisplayClient.ExternalResolutionPreset) -> Unit,
        val onSetOledDim: (Boolean) -> Unit,
        val onTogglePointerCapture: (() -> Unit)? = null,
        val onSetTouchpadSensitivity: (Float) -> Unit,
        val onSetTouchpadNaturalScroll: (Boolean) -> Unit,
        val onSetTouchpadThreeFingerMiddleDrag: (Boolean) -> Unit,
        val onSelectTabletMode: (TabletMode) -> Unit,
        val onSetTabletForceProportions: (Boolean) -> Unit,
        val onSelectTabletAreaScale: (Float) -> Unit,
        val onSetTabletLeftHanded: (Boolean) -> Unit,
        val onSelectExpressKeysOnLeft: (Boolean) -> Unit,
    )

    @Composable
    fun Content(
        prefs: DisplayPreferences.Snapshot,
        externalDisplay: DisplayClient.ExternalDisplaySnapshot,
        pointerCaptured: Boolean,
        callbacks: Callbacks,
        modifier: Modifier = Modifier,
    ) {
        Column(
            modifier = modifier.fillMaxWidth(),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            ExternalDisplayCard(
                prefs = prefs,
                externalDisplay = externalDisplay,
                pointerCaptured = pointerCaptured,
                callbacks = callbacks,
            )
            CompanionTouchpadCard(prefs = prefs, callbacks = callbacks)
            GraphicsTabletCard(prefs = prefs, callbacks = callbacks)
        }
    }

    @Composable
    private fun ExternalDisplayCard(
        prefs: DisplayPreferences.Snapshot,
        externalDisplay: DisplayClient.ExternalDisplaySnapshot,
        pointerCaptured: Boolean,
        callbacks: Callbacks,
    ) {
        val tokens = RosettaTheme.tokens
        DisplayControlPrimitives.SectionCard(
            title = stringResource(R.string.display_section_external),
        ) {
            MonitorStatusRow(externalDisplay = externalDisplay, callbacks = callbacks)
            Spacer(Modifier.height(10.dp))

            DisplayControlPrimitives.FieldLabel(stringResource(R.string.display_ext_mode_label))
            DisplayControlPrimitives.SegmentedChoiceRow(
                options = DisplayClient.ExternalDisplayMode.entries.map { mode ->
                    mode to stringResource(DisplayUiState.externalModeLabelRes(mode))
                },
                selected = prefs.extDisplayMode,
                onSelect = callbacks.onSelectExternalMode,
            )

            Spacer(Modifier.height(10.dp))
            HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
            DisplayControlPrimitives.SwitchRow(
                title = stringResource(R.string.display_ext_auto_project),
                subtitle = stringResource(R.string.display_ext_auto_project_desc),
                checked = prefs.extDisplayAutoProject,
                onCheckedChange = callbacks.onSetAutoProject,
            )
            HorizontalDivider(color = tokens.border, thickness = 0.75.dp)

            Spacer(Modifier.height(10.dp))
            DisplayControlPrimitives.FieldLabel(stringResource(R.string.display_ext_preset_label))
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                for (rowPresets in RESOLUTION_PRESETS.chunked(3)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        for (preset in rowPresets) {
                            DisplayControlPrimitives.ChoicePill(
                                label = stringResource(
                                    DisplayUiState.resolutionPresetLabelRes(preset),
                                ),
                                selected = prefs.extResolutionPreset == preset,
                                mono = preset != DisplayClient.ExternalResolutionPreset.AUTO,
                                onClick = { callbacks.onSelectResolutionPreset(preset) },
                                modifier = Modifier.weight(1f),
                            )
                        }
                    }
                }
            }

            Spacer(Modifier.height(10.dp))
            HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
            DisplayControlPrimitives.SwitchRow(
                title = stringResource(R.string.display_ext_oled_dim),
                subtitle = stringResource(R.string.display_ext_oled_dim_desc),
                checked = prefs.extOledDim,
                onCheckedChange = callbacks.onSetOledDim,
            )
            val toggleCapture = callbacks.onTogglePointerCapture
            if (toggleCapture != null) {
                HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
                DisplayControlPrimitives.SwitchRow(
                    title = stringResource(R.string.display_ext_pointer_capture),
                    subtitle = stringResource(R.string.display_ext_pointer_capture_desc),
                    checked = pointerCaptured,
                    onCheckedChange = { toggleCapture() },
                )
            }
        }
    }

    @Composable
    private fun MonitorStatusRow(
        externalDisplay: DisplayClient.ExternalDisplaySnapshot,
        callbacks: Callbacks,
    ) {
        val tokens = RosettaTheme.tokens
        val info = externalDisplay.activeDisplay ?: externalDisplay.availableDisplay
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(tokens.card, RosettaTheme.Shapes.lg)
                .border(1.dp, tokens.border, RosettaTheme.Shapes.lg)
                .padding(horizontal = 10.dp, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(
                painter = painterResource(R.drawable.ic_display_external_monitor),
                contentDescription = null,
                tint = if (info != null) tokens.primary else tokens.inkMuted,
                modifier = Modifier.size(18.dp),
            )
            Spacer(Modifier.width(9.dp))
            Column(modifier = Modifier.weight(1f)) {
                if (info != null) {
                    Text(
                        text = info.name.ifBlank {
                            stringResource(R.string.display_ext_monitor_default)
                        },
                        color = tokens.ink,
                        fontSize = 12.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = if (externalDisplay.isYieldedToDesktop) {
                            stringResource(R.string.display_ext_yielded_notice)
                        } else {
                            stringResource(
                                R.string.display_ext_banner_specs,
                                info.width,
                                info.height,
                                info.refreshHz.roundToInt().coerceAtLeast(1),
                            )
                        },
                        color = tokens.inkMuted,
                        fontFamily = if (externalDisplay.isYieldedToDesktop) {
                            RosettaTheme.SansFontFamily
                        } else {
                            RosettaTheme.MonoFontFamily
                        },
                        fontSize = 11.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                } else {
                    Text(
                        text = stringResource(R.string.display_ext_no_monitor_notice),
                        color = tokens.inkMuted,
                        fontSize = 12.sp,
                    )
                }
            }
            MonitorActionPill(
                externalDisplay = externalDisplay,
                hasInfo = info != null,
                callbacks = callbacks,
            )
        }
    }

    @Composable
    private fun MonitorActionPill(
        externalDisplay: DisplayClient.ExternalDisplaySnapshot,
        hasInfo: Boolean,
        callbacks: Callbacks,
    ) {
        val tokens = RosettaTheme.tokens
        if (externalDisplay.isProjecting && callbacks.onStopProjection != null) {
            Spacer(Modifier.width(8.dp))
            Box(
                modifier = RosettaTheme.pressableSurface(
                    shape = RosettaTheme.Shapes.pill,
                    backgroundColor = tokens.dangerBg,
                    borderColor = tokens.dangerInk.copy(alpha = 0.25f),
                    onClick = callbacks.onStopProjection,
                ).padding(horizontal = 10.dp, vertical = 6.dp),
            ) {
                Text(
                    text = stringResource(R.string.display_ext_stop_action),
                    color = tokens.dangerInk,
                    fontSize = 11.5.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
        } else if (hasInfo &&
            !externalDisplay.isYieldedToDesktop &&
            callbacks.onStartProjection != null
        ) {
            Spacer(Modifier.width(8.dp))
            Box(
                modifier = RosettaTheme.pressableSurface(
                    shape = RosettaTheme.Shapes.pill,
                    backgroundColor = tokens.primary,
                    onClick = callbacks.onStartProjection,
                ).padding(horizontal = 10.dp, vertical = 6.dp),
            ) {
                Text(
                    text = stringResource(R.string.display_ext_project_action),
                    color = tokens.onPrimary,
                    fontSize = 11.5.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
        }
    }

    @Composable
    private fun CompanionTouchpadCard(prefs: DisplayPreferences.Snapshot, callbacks: Callbacks) {
        val tokens = RosettaTheme.tokens
        DisplayControlPrimitives.SectionCard(
            title = stringResource(R.string.display_section_companion_touchpad),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                DisplayControlPrimitives.FieldLabel(
                    text = stringResource(R.string.display_touchpad_sensitivity_label),
                    modifier = Modifier.weight(1f),
                )
                Text(
                    text = String.format(Locale.US, "%.1f×", prefs.touchpadSensitivity),
                    color = tokens.primary,
                    fontFamily = RosettaTheme.MonoFontFamily,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
            DisplayControlPrimitives.ValueSlider(
                value = prefs.touchpadSensitivity,
                valueRange = DisplayPreferences.MIN_SENSITIVITY..DisplayPreferences.MAX_SENSITIVITY,
                onValueChange = { raw ->
                    callbacks.onSetTouchpadSensitivity((raw * 10f).roundToInt() / 10f)
                },
            )
            HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
            DisplayControlPrimitives.SwitchRow(
                title = stringResource(R.string.display_touchpad_natural_scroll),
                subtitle = stringResource(R.string.display_touchpad_natural_scroll_desc),
                checked = prefs.touchpadNaturalScroll,
                onCheckedChange = callbacks.onSetTouchpadNaturalScroll,
            )
            HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
            DisplayControlPrimitives.SwitchRow(
                title = stringResource(R.string.display_touchpad_three_finger_drag),
                subtitle = stringResource(R.string.display_touchpad_three_finger_drag_desc),
                checked = prefs.touchpadThreeFingerMiddleDrag,
                onCheckedChange = callbacks.onSetTouchpadThreeFingerMiddleDrag,
            )
        }
    }

    @Composable
    private fun GraphicsTabletCard(prefs: DisplayPreferences.Snapshot, callbacks: Callbacks) {
        val tokens = RosettaTheme.tokens
        DisplayControlPrimitives.SectionCard(
            title = stringResource(R.string.display_section_tablet),
        ) {
            DisplayControlPrimitives.FieldLabel(stringResource(R.string.display_tablet_mode_label))
            DisplayControlPrimitives.SegmentedChoiceRow(
                options = listOf(
                    TabletMode.HYBRID,
                    TabletMode.PEN_ONLY,
                    TabletMode.OFF,
                ).map { mode ->
                    mode to stringResource(DisplayUiState.tabletModeLabelRes(mode))
                },
                selected = prefs.tabletMode,
                onSelect = callbacks.onSelectTabletMode,
            )

            if (prefs.tabletMode != TabletMode.OFF) {
                Spacer(Modifier.height(10.dp))
                HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
                DisplayControlPrimitives.SwitchRow(
                    title = stringResource(R.string.display_tablet_force_proportions),
                    subtitle = stringResource(R.string.display_tablet_force_proportions_desc),
                    checked = prefs.tabletForceProportions,
                    onCheckedChange = callbacks.onSetTabletForceProportions,
                )
                HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
                Spacer(Modifier.height(10.dp))
                DisplayControlPrimitives.FieldLabel(
                    stringResource(R.string.display_tablet_area_scale_label),
                )
                DisplayControlPrimitives.SegmentedChoiceRow(
                    options = TABLET_SCALES,
                    selected = snapTabletScale(prefs.tabletAreaScale),
                    onSelect = callbacks.onSelectTabletAreaScale,
                )
                Spacer(Modifier.height(10.dp))
                HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
                DisplayControlPrimitives.SwitchRow(
                    title = stringResource(R.string.display_tablet_left_handed),
                    subtitle = stringResource(R.string.display_tablet_left_handed_desc),
                    checked = prefs.tabletLeftHanded,
                    onCheckedChange = callbacks.onSetTabletLeftHanded,
                )
            }

            Spacer(Modifier.height(10.dp))
            HorizontalDivider(color = tokens.border, thickness = 0.75.dp)
            Spacer(Modifier.height(10.dp))
            DisplayControlPrimitives.FieldLabel(
                stringResource(R.string.display_express_keys_side_label),
            )
            DisplayControlPrimitives.SegmentedChoiceRow(
                options = listOf(
                    true to stringResource(R.string.display_express_keys_left),
                    false to stringResource(R.string.display_express_keys_right),
                ),
                selected = prefs.expressKeysOnLeft,
                onSelect = callbacks.onSelectExpressKeysOnLeft,
            )
        }
    }

    private fun snapTabletScale(scale: Float): Float = when {
        scale <= 0.625f -> 0.5f
        scale <= 0.875f -> 0.75f
        else -> 1.0f
    }
}
