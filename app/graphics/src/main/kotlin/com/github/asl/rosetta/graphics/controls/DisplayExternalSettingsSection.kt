package com.github.asl.rosetta.graphics.controls

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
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

/**
 * Material 3 settings section covering external display projection policy, hot-switchable
 * resolution presets, OLED dim, pointer capture, and graphics tablet options.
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

    @Composable
    fun Content(
        snapshot: DisplayPreferences.Snapshot,
        prefs: DisplayPreferences,
        externalDisplay: DisplayClient.ExternalDisplaySnapshot,
        pointerCaptured: Boolean,
        onSetOledDim: (Boolean) -> Unit,
        modifier: Modifier = Modifier,
        onStartProjection: (() -> Unit)? = null,
        onStopProjection: (() -> Unit)? = null,
        onTogglePointerCapture: (() -> Unit)? = null,
    ) {
        Column(
            modifier = modifier.fillMaxWidth(),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            ExternalDisplayCard(
                snapshot = snapshot,
                prefs = prefs,
                externalDisplay = externalDisplay,
                pointerCaptured = pointerCaptured,
                onStartProjection = onStartProjection,
                onStopProjection = onStopProjection,
                onTogglePointerCapture = onTogglePointerCapture,
                onSetOledDim = onSetOledDim,
            )
            GraphicsTabletCard(snapshot = snapshot, prefs = prefs)
        }
    }

    @Composable
    private fun ExternalDisplayCard(
        snapshot: DisplayPreferences.Snapshot,
        prefs: DisplayPreferences,
        externalDisplay: DisplayClient.ExternalDisplaySnapshot,
        pointerCaptured: Boolean,
        onStartProjection: (() -> Unit)?,
        onStopProjection: (() -> Unit)?,
        onTogglePointerCapture: (() -> Unit)?,
        onSetOledDim: (Boolean) -> Unit,
    ) {
        DisplayControlPrimitives.SectionCard(
            title = stringResource(R.string.display_section_external),
        ) {
            MonitorStatusRow(
                externalDisplay = externalDisplay,
                onStartProjection = onStartProjection,
                onStopProjection = onStopProjection,
            )
            Spacer(Modifier.height(10.dp))

            DisplayControlPrimitives.FieldLabel(stringResource(R.string.display_ext_mode_label))
            DisplayControlPrimitives.SegmentedChoiceRow(
                options = DisplayClient.ExternalDisplayMode.entries.map { mode ->
                    mode to stringResource(DisplayUiState.externalModeLabelRes(mode))
                },
                selected = snapshot.extDisplayMode,
                onSelect = prefs::setExtDisplayMode,
            )

            Spacer(Modifier.height(10.dp))
            DisplayControlPrimitives.SectionDivider()
            DisplayControlPrimitives.SwitchRow(
                title = stringResource(R.string.display_ext_auto_project),
                subtitle = stringResource(R.string.display_ext_auto_project_desc),
                checked = snapshot.extDisplayAutoProject,
                onCheckedChange = prefs::setExtDisplayAutoProject,
            )
            DisplayControlPrimitives.SectionDivider()

            Spacer(Modifier.height(10.dp))
            DisplayControlPrimitives.FieldLabel(stringResource(R.string.display_ext_preset_label))
            DisplayControlPrimitives.ChoicePillGrid(
                items = RESOLUTION_PRESETS,
                selected = snapshot.extResolutionPreset,
                labelFor = { preset ->
                    stringResource(DisplayUiState.resolutionPresetLabelRes(preset))
                },
                monoFor = { preset -> preset != DisplayClient.ExternalResolutionPreset.AUTO },
                onSelect = prefs::setExtResolutionPreset,
            )

            Spacer(Modifier.height(10.dp))
            DisplayControlPrimitives.SectionDivider()
            DisplayControlPrimitives.SwitchRow(
                title = stringResource(R.string.display_ext_oled_dim),
                subtitle = stringResource(R.string.display_ext_oled_dim_desc),
                checked = snapshot.extOledDim,
                onCheckedChange = onSetOledDim,
            )
            if (onTogglePointerCapture != null) {
                DisplayControlPrimitives.SectionDivider()
                DisplayControlPrimitives.SwitchRow(
                    title = stringResource(R.string.display_ext_pointer_capture),
                    subtitle = stringResource(R.string.display_ext_pointer_capture_desc),
                    checked = pointerCaptured,
                    onCheckedChange = { onTogglePointerCapture() },
                )
            }
        }
    }

    @Composable
    private fun MonitorStatusRow(
        externalDisplay: DisplayClient.ExternalDisplaySnapshot,
        onStartProjection: (() -> Unit)?,
        onStopProjection: (() -> Unit)?,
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
                        text = DisplayUiState.monitorTitle(info),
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
                            DisplayUiState.monitorSpecsText(info)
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
                onStartProjection = onStartProjection,
                onStopProjection = onStopProjection,
            )
        }
    }

    @Composable
    private fun MonitorActionPill(
        externalDisplay: DisplayClient.ExternalDisplaySnapshot,
        hasInfo: Boolean,
        onStartProjection: (() -> Unit)?,
        onStopProjection: (() -> Unit)?,
    ) {
        val tokens = RosettaTheme.tokens
        val pillPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp)
        if (externalDisplay.isProjecting && onStopProjection != null) {
            Spacer(Modifier.width(8.dp))
            DisplayControlPrimitives.ActionPill(
                label = stringResource(R.string.display_ext_stop_action),
                onClick = onStopProjection,
                backgroundColor = tokens.dangerBg,
                contentColor = tokens.dangerInk,
                borderColor = tokens.dangerInk.copy(alpha = 0.25f),
                shape = RosettaTheme.Shapes.pill,
                contentPadding = pillPadding,
                fontSize = 11.5.sp,
            )
        } else if (hasInfo && !externalDisplay.isYieldedToDesktop && onStartProjection != null) {
            Spacer(Modifier.width(8.dp))
            DisplayControlPrimitives.ActionPill(
                label = stringResource(R.string.display_ext_project_action),
                onClick = onStartProjection,
                shape = RosettaTheme.Shapes.pill,
                contentPadding = pillPadding,
                fontSize = 11.5.sp,
            )
        }
    }

    @Composable
    private fun GraphicsTabletCard(
        snapshot: DisplayPreferences.Snapshot,
        prefs: DisplayPreferences,
    ) {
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
                selected = snapshot.tabletMode,
                onSelect = prefs::setTabletMode,
            )

            if (snapshot.tabletMode != TabletMode.OFF) {
                Spacer(Modifier.height(10.dp))
                DisplayControlPrimitives.SectionDivider()
                DisplayControlPrimitives.SwitchRow(
                    title = stringResource(R.string.display_tablet_force_proportions),
                    subtitle = stringResource(R.string.display_tablet_force_proportions_desc),
                    checked = snapshot.tabletForceProportions,
                    onCheckedChange = prefs::setTabletForceProportions,
                )
                DisplayControlPrimitives.SectionDivider()
                Spacer(Modifier.height(10.dp))
                DisplayControlPrimitives.FieldLabel(
                    stringResource(R.string.display_tablet_area_scale_label),
                )
                DisplayControlPrimitives.SegmentedChoiceRow(
                    options = TABLET_SCALES,
                    selected = snapTabletScale(snapshot.tabletAreaScale),
                    onSelect = prefs::setTabletAreaScale,
                )
                Spacer(Modifier.height(10.dp))
                DisplayControlPrimitives.SectionDivider()
                DisplayControlPrimitives.SwitchRow(
                    title = stringResource(R.string.display_tablet_left_handed),
                    subtitle = stringResource(R.string.display_tablet_left_handed_desc),
                    checked = snapshot.tabletLeftHanded,
                    onCheckedChange = prefs::setTabletLeftHanded,
                )
            }

            Spacer(Modifier.height(10.dp))
            DisplayControlPrimitives.SectionDivider()
            Spacer(Modifier.height(10.dp))
            DisplayControlPrimitives.FieldLabel(
                stringResource(R.string.display_express_keys_side_label),
            )
            DisplayControlPrimitives.SegmentedChoiceRow(
                options = listOf(
                    true to stringResource(R.string.display_express_keys_left),
                    false to stringResource(R.string.display_express_keys_right),
                ),
                selected = snapshot.expressKeysOnLeft,
                onSelect = prefs::setExpressKeysOnLeft,
            )
        }
    }

    private fun snapTabletScale(scale: Float): Float = when {
        scale <= 0.625f -> 0.5f
        scale <= 0.875f -> 0.75f
        else -> 1.0f
    }
}
