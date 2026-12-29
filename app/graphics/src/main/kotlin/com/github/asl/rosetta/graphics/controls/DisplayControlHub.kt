package com.github.asl.rosetta.graphics.controls

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.FloatState
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import com.github.asl.rosetta.R as BaseR
import com.github.asl.rosetta.graphics.DisplayUiState
import com.github.asl.rosetta.graphics.R
import com.github.asl.rosetta.preferences.DisplayPreferences
import com.github.asl.rosetta.ui.theme.RosettaTheme
import com.github.asl.sys.graphics.client.DisplayClient
import com.github.asl.sys.graphics.client.TouchMode
import kotlin.math.roundToInt

/**
 * Thumb-reachable remote-desktop control hub anchored to the bottom safe area:
 * live container status, 3-mode input switcher, and a 4x2 iconic action grid.
 */
internal object DisplayControlHub {
    private val MODES = listOf(
        TouchMode.TOUCHPAD to R.drawable.ic_display_trackpad,
        TouchMode.TOUCH_POINTER to R.drawable.ic_display_touch_pointer,
        TouchMode.MULTITOUCH to R.drawable.ic_display_multitouch,
    )

    @Composable
    fun Content(
        state: DisplayUiState,
        zoomState: FloatState,
        actions: DisplayUiState.Actions,
        modifier: Modifier = Modifier,
    ) {
        BoxWithConstraints(
            modifier = modifier.fillMaxWidth(),
            contentAlignment = Alignment.BottomCenter,
        ) {
            val landscapeCompact = maxWidth >= 560.dp && maxHeight < 480.dp
            val maxCardHeight = if (landscapeCompact) {
                (maxHeight * 0.90f).coerceAtLeast(220.dp)
            } else {
                470.dp
            }
            DisplayBottomSheet.Container(
                maxWidth = if (landscapeCompact) 660.dp else 440.dp,
                maxHeight = maxCardHeight,
                onDismiss = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
                bottomPadding = if (landscapeCompact) 12.dp else 16.dp,
            ) {
                if (landscapeCompact) {
                    Column(modifier = Modifier.verticalScroll(rememberScrollState())) {
                        HubHeader(state, actions)
                        ExternalProjectStrip(state, actions)
                        Spacer(Modifier.height(10.dp))
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(12.dp),
                            verticalAlignment = Alignment.Top,
                        ) {
                            Column(modifier = Modifier.weight(0.95f)) {
                                ModeSwitcher(state.prefs.touchMode, actions::onSelectTouchMode)
                            }
                            Column(modifier = Modifier.weight(1.35f)) {
                                ActionGrid(state, zoomState, actions)
                            }
                        }
                    }
                } else {
                    Column(modifier = Modifier.verticalScroll(rememberScrollState())) {
                        HubHeader(state, actions)
                        ExternalProjectStrip(state, actions)
                        Spacer(Modifier.height(14.dp))
                        ModeSwitcher(state.prefs.touchMode, actions::onSelectTouchMode)
                        Spacer(Modifier.height(12.dp))
                        ActionGrid(state, zoomState, actions)
                    }
                }
            }
        }
    }

    @Composable
    private fun HubHeader(state: DisplayUiState, actions: DisplayUiState.Actions) {
        val tokens = RosettaTheme.tokens
        val statusLine = state.logicalStatusText()

        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = Modifier
                    .size(9.dp)
                    .background(
                        if (state.client.isConnectedAndReady) tokens.success else tokens.warning,
                        CircleShape,
                    ),
            )
            Spacer(Modifier.width(10.dp))
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = state.containerName.ifBlank { stringResource(BaseR.string.app_name) },
                    color = tokens.ink,
                    fontSize = 15.sp,
                    letterSpacing = (-0.01).em,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = statusLine,
                    color = tokens.inkMuted,
                    fontFamily = RosettaTheme.MonoFontFamily,
                    fontSize = 11.5.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Spacer(Modifier.width(8.dp))
            Row(
                modifier = RosettaTheme.pressableSurface(
                    shape = RosettaTheme.Shapes.pill,
                    backgroundColor = tokens.dangerBg,
                    borderColor = tokens.dangerInk.copy(alpha = 0.24f),
                    onClick = actions::onExit,
                ).padding(horizontal = 11.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(
                    painter = painterResource(R.drawable.ic_display_exit),
                    contentDescription = null,
                    tint = tokens.dangerInk,
                    modifier = Modifier.size(14.dp),
                )
                Spacer(Modifier.width(5.dp))
                Text(
                    text = stringResource(R.string.display_close),
                    color = tokens.dangerInk,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
            Spacer(Modifier.width(6.dp))
            DisplayBottomSheet.HeaderIconButton(
                iconRes = R.drawable.ic_display_close,
                contentDescription = stringResource(R.string.display_done),
                iconSize = 15.dp,
                onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
            )
        }
    }

    @Composable
    private fun ExternalProjectStrip(state: DisplayUiState, actions: DisplayUiState.Actions) {
        val snap = state.externalDisplay
        val info: DisplayClient.ExternalDisplayInfo = snap.availableDisplay ?: return
        if (snap.isYieldedToDesktop || state.client.isProjectingExternal) return
        val tokens = RosettaTheme.tokens
        Spacer(Modifier.height(10.dp))
        Row(
            modifier = RosettaTheme.pressableSurface(
                shape = RosettaTheme.Shapes.xl,
                backgroundColor = tokens.primarySoft,
                modifier = Modifier.fillMaxWidth(),
                borderColor = tokens.primary.copy(alpha = 0.30f),
                onClick = actions::onStartExternalProjection,
            ).padding(horizontal = 12.dp, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(
                painter = painterResource(R.drawable.ic_display_external_monitor),
                contentDescription = null,
                tint = tokens.primary,
                modifier = Modifier.size(18.dp),
            )
            Spacer(Modifier.width(9.dp))
            Column(modifier = Modifier.weight(1f)) {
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
                    text = stringResource(
                        R.string.display_ext_banner_specs,
                        info.width,
                        info.height,
                        info.refreshHz.roundToInt().coerceAtLeast(1),
                    ),
                    color = tokens.inkMuted,
                    fontFamily = RosettaTheme.MonoFontFamily,
                    fontSize = 11.sp,
                    maxLines = 1,
                )
            }
            Spacer(Modifier.width(8.dp))
            Text(
                text = stringResource(R.string.display_ext_project_action),
                color = tokens.primary,
                fontSize = 12.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
            )
        }
    }

    @Composable
    private fun ModeSwitcher(current: TouchMode, onSelect: (TouchMode) -> Unit) {
        DisplayControlPrimitives.SegmentedRow(
            options = MODES.map { (mode, iconRes) ->
                DisplayControlPrimitives.SegmentOption(
                    mode,
                    stringResource(DisplayUiState.touchModeLabelRes(mode)),
                    iconRes,
                )
            },
            selected = current,
            onSelect = onSelect,
            containerColor = RosettaTheme.tokens.surfaceSubtle,
            containerShape = RosettaTheme.Shapes.xl,
            itemShape = RosettaTheme.Shapes.lg,
            containerPadding = 4.dp,
            spacing = 4.dp,
            itemPadding = PaddingValues(horizontal = 6.dp, vertical = 9.dp),
            fontSize = 12.5.sp,
            hapticFeedback = true,
        )
    }

    @Composable
    private fun ActionGrid(
        state: DisplayUiState,
        zoomState: FloatState,
        actions: DisplayUiState.Actions,
    ) {
        val orientLabel = stringResource(
            DisplayUiState.orientationLabelRes(state.prefs.orientation),
        )
        val zoomed by remember(zoomState) { derivedStateOf { zoomState.floatValue > 1.02f } }

        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                DisplayControlPrimitives.IconActionTile(
                    iconRes = R.drawable.ic_display_keyboard,
                    label = stringResource(R.string.display_action_keyboard),
                    active = state.client.keyboardOpen,
                    onClick = {
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                        actions.onToggleKeyboard()
                    },
                    modifier = Modifier.weight(1f),
                )
                DisplayControlPrimitives.IconActionTile(
                    iconRes = R.drawable.ic_display_mouse,
                    label = stringResource(R.string.display_action_mouse),
                    active = state.prefs.showVirtualMouse,
                    onClick = {
                        actions.onToggleVirtualMouse()
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                    },
                    modifier = Modifier.weight(1f),
                )
                DisplayControlPrimitives.IconActionTile(
                    iconRes = R.drawable.ic_display_shortcuts,
                    label = stringResource(R.string.display_action_shortcuts),
                    active = false,
                    onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.SHORTCUTS) },
                    modifier = Modifier.weight(1f),
                )
                DisplayControlPrimitives.IconActionTile(
                    iconRes = R.drawable.ic_display_rotate,
                    label = orientLabel,
                    active = state.prefs.orientation != DisplayPreferences.OrientationMode.AUTO,
                    onClick = actions::onCycleOrientation,
                    modifier = Modifier.weight(1f),
                )
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                val zoomLabelRes = if (zoomed) {
                    R.string.display_action_zoom_reset
                } else {
                    R.string.display_action_zoom_in
                }
                val zoomIconRes = if (zoomed) {
                    R.drawable.ic_display_zoom_reset
                } else {
                    R.drawable.ic_display_zoom_in
                }
                DisplayControlPrimitives.IconActionTile(
                    iconRes = zoomIconRes,
                    label = stringResource(zoomLabelRes),
                    active = zoomed,
                    onClick = {
                        actions.onToggleQuickZoom()
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                    },
                    modifier = Modifier.weight(1f),
                )
                DisplayControlPrimitives.IconActionTile(
                    iconRes = R.drawable.ic_display_drag_lock,
                    label = stringResource(R.string.display_action_drag_lock),
                    active = state.client.dragLocked,
                    onClick = {
                        actions.onToggleDragLock()
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                    },
                    modifier = Modifier.weight(1f),
                )
                DisplayControlPrimitives.IconActionTile(
                    iconRes = R.drawable.ic_display_clipboard,
                    label = stringResource(R.string.display_action_paste),
                    active = false,
                    onClick = {
                        actions.onPasteClipboard()
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                    },
                    modifier = Modifier.weight(1f),
                )
                DisplayControlPrimitives.IconActionTile(
                    iconRes = R.drawable.ic_display_settings,
                    label = stringResource(R.string.display_action_settings),
                    active = false,
                    onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.SETTINGS) },
                    modifier = Modifier.weight(1f),
                )
            }
        }
    }
}
