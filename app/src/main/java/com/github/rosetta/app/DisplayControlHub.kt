package com.github.rosetta.app

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.FloatState
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.graphics.Insets
import com.github.rosetta.sys.display.DisplayInputBridge
import java.util.Locale
import kotlin.math.roundToInt

/**
 * Thumb-reachable remote-desktop control hub anchored to the bottom safe area:
 * live container status, 3-mode input switcher, and a 4x2 iconic action grid.
 */
internal object DisplayControlHub {
    private val CardShape = RoundedCornerShape(24.dp)
    private val SegmentTrackShape = RoundedCornerShape(16.dp)
    private val SegmentPillShape = RoundedCornerShape(12.dp)
    private val TileShape = RoundedCornerShape(16.dp)
    private val ExitShape = RoundedCornerShape(999.dp)
    private val MODES = listOf(
        Triple(
            DisplayInputBridge.TouchMode.TOUCHPAD,
            DisplayIcons.Trackpad,
            R.string.display_mode_pad,
        ),
        Triple(
            DisplayInputBridge.TouchMode.TOUCH_POINTER,
            DisplayIcons.TouchPointer,
            R.string.display_mode_pointer,
        ),
        Triple(
            DisplayInputBridge.TouchMode.MULTITOUCH,
            DisplayIcons.Multitouch,
            R.string.display_mode_multitouch,
        ),
    )

    @Composable
    fun Content(
        state: DisplayUiState,
        zoomState: FloatState,
        safeInsets: Insets,
        actions: DisplayUiState.Actions,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        val density = LocalDensity.current
        val padStart = with(density) { safeInsets.left.toDp() } + 12.dp
        val padEnd = with(density) { safeInsets.right.toDp() } + 12.dp
        val padTop = with(density) { safeInsets.top.toDp() } + 12.dp
        val padBottom = with(density) { safeInsets.bottom.toDp() } + 14.dp

        Box(
            modifier = modifier
                .fillMaxSize()
                .background(tokens.scrim.copy(alpha = 0.35f))
                .clickable(
                    interactionSource = remember { MutableInteractionSource() },
                    indication = null,
                    onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
                )
                .padding(start = padStart, top = padTop, end = padEnd, bottom = padBottom),
            contentAlignment = Alignment.BottomCenter,
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .widthIn(max = 440.dp)
                    .heightIn(max = 460.dp)
                    .background(tokens.card, CardShape)
                    .border(1.dp, tokens.borderStrong, CardShape)
                    .clickable(
                        interactionSource = remember { MutableInteractionSource() },
                        indication = null,
                        onClick = {},
                    )
                    .verticalScroll(rememberScrollState())
                    .padding(16.dp),
            ) {
                HubHeader(state, actions)
                Spacer(Modifier.height(14.dp))
                ModeSwitcher(state.touchMode, actions::onSelectTouchMode)
                Spacer(Modifier.height(14.dp))
                ActionGrid(state, zoomState, actions)
            }
        }
    }

    @Composable
    private fun HubHeader(state: DisplayUiState, actions: DisplayUiState.Actions) {
        val tokens = RosettaTheme.tokens
        val ds = state.displayState
        val hz = if (ds.refreshMhz > 0) ds.refreshMhz / 1000 else 60
        val logicalW = (ds.width / state.resolvedScale.coerceAtLeast(1f)).roundToInt()
        val logicalH = (ds.height / state.resolvedScale.coerceAtLeast(1f)).roundToInt()
        val statusLine = if (logicalW > 0 && logicalH > 0) {
            val scaleStr = String.format(Locale.US, "%.1f×", state.resolvedScale)
            stringResource(R.string.display_status_logical, logicalW, logicalH, scaleStr, hz)
        } else {
            stringResource(R.string.display_status_hz, hz)
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = Modifier
                    .size(9.dp)
                    .background(
                        if (state.isConnectedAndReady) tokens.success else tokens.warning,
                        CircleShape,
                    ),
            )
            Spacer(Modifier.width(10.dp))
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = state.containerName.ifBlank { stringResource(R.string.app_name) },
                    color = tokens.ink,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = statusLine,
                    color = tokens.inkMuted,
                    fontFamily = FontFamily.Monospace,
                    fontSize = 11.5.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Spacer(Modifier.width(8.dp))
            Row(
                modifier = Modifier
                    .clip(ExitShape)
                    .background(tokens.dangerBg)
                    .clickable(onClick = actions::onExit)
                    .padding(horizontal = 12.dp, vertical = 7.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(
                    imageVector = DisplayIcons.Exit,
                    contentDescription = null,
                    tint = tokens.dangerInk,
                    modifier = Modifier.size(15.dp),
                )
                Spacer(Modifier.width(5.dp))
                Text(
                    text = stringResource(R.string.display_close),
                    color = tokens.dangerInk,
                    fontSize = 12.5.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
        }
    }

    @Composable
    private fun ModeSwitcher(
        current: DisplayInputBridge.TouchMode,
        onSelect: (DisplayInputBridge.TouchMode) -> Unit,
    ) {
        val tokens = RosettaTheme.tokens
        val haptic = LocalHapticFeedback.current
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(tokens.surfaceSubtle, SegmentTrackShape)
                .padding(4.dp),
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            for ((mode, icon, labelRes) in MODES) {
                val active = mode == current
                Row(
                    modifier = Modifier
                        .weight(1f)
                        .clip(SegmentPillShape)
                        .background(if (active) tokens.primary else tokens.surfaceSubtle)
                        .clickable {
                            haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                            onSelect(mode)
                        }
                        .padding(vertical = 9.dp, horizontal = 6.dp),
                    horizontalArrangement = Arrangement.Center,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Icon(
                        imageVector = icon,
                        contentDescription = null,
                        tint = if (active) tokens.onPrimary else tokens.inkMuted,
                        modifier = Modifier.size(16.dp),
                    )
                    Spacer(Modifier.width(5.dp))
                    Text(
                        text = stringResource(labelRes),
                        color = if (active) tokens.onPrimary else tokens.ink,
                        fontSize = 12.5.sp,
                        fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }

    @Composable
    private fun ActionGrid(
        state: DisplayUiState,
        zoomState: FloatState,
        actions: DisplayUiState.Actions,
    ) {
        val orientLabel = when (state.orientation) {
            DisplayPreferences.OrientationMode.AUTO -> stringResource(R.string.display_orient_auto)

            DisplayPreferences.OrientationMode.LANDSCAPE ->
                stringResource(R.string.display_orient_land)

            DisplayPreferences.OrientationMode.PORTRAIT ->
                stringResource(R.string.display_orient_port)
        }
        val zoomed = zoomState.floatValue > 1.02f

        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                ActionTile(
                    icon = DisplayIcons.Keyboard,
                    label = stringResource(R.string.display_action_keyboard),
                    active = state.keyboardOpen,
                    onClick = {
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                        actions.onToggleKeyboard()
                    },
                    modifier = Modifier.weight(1f),
                )
                ActionTile(
                    icon = DisplayIcons.Mouse,
                    label = stringResource(R.string.display_action_mouse),
                    active = state.showVirtualMouse,
                    onClick = {
                        actions.onToggleVirtualMouse()
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                    },
                    modifier = Modifier.weight(1f),
                )
                ActionTile(
                    icon = DisplayIcons.Shortcuts,
                    label = stringResource(R.string.display_action_shortcuts),
                    active = false,
                    onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.SHORTCUTS) },
                    modifier = Modifier.weight(1f),
                )
                ActionTile(
                    icon = DisplayIcons.Rotate,
                    label = orientLabel,
                    active = state.orientation != DisplayPreferences.OrientationMode.AUTO,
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
                ActionTile(
                    icon = if (zoomed) DisplayIcons.ZoomReset else DisplayIcons.ZoomIn,
                    label = stringResource(zoomLabelRes),
                    active = zoomed,
                    onClick = {
                        actions.onToggleQuickZoom()
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                    },
                    modifier = Modifier.weight(1f),
                )
                ActionTile(
                    icon = DisplayIcons.DragLock,
                    label = stringResource(R.string.display_action_drag_lock),
                    active = state.dragLocked,
                    onClick = {
                        actions.onToggleDragLock()
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                    },
                    modifier = Modifier.weight(1f),
                )
                ActionTile(
                    icon = DisplayIcons.Clipboard,
                    label = stringResource(R.string.display_action_paste),
                    active = false,
                    onClick = {
                        actions.onPasteClipboard()
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                    },
                    modifier = Modifier.weight(1f),
                )
                ActionTile(
                    icon = DisplayIcons.Settings,
                    label = stringResource(R.string.display_action_settings),
                    active = false,
                    onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.SETTINGS) },
                    modifier = Modifier.weight(1f),
                )
            }
        }
    }

    @Composable
    private fun ActionTile(
        icon: ImageVector,
        label: String,
        active: Boolean,
        onClick: () -> Unit,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        val haptic = LocalHapticFeedback.current
        Column(
            modifier = modifier
                .clip(TileShape)
                .background(if (active) tokens.primary else tokens.surfaceSubtle)
                .clickable {
                    haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                    onClick()
                }
                .padding(vertical = 11.dp, horizontal = 4.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Icon(
                imageVector = icon,
                contentDescription = null,
                tint = if (active) tokens.onPrimary else tokens.ink,
                modifier = Modifier.size(22.dp),
            )
            Spacer(Modifier.height(6.dp))
            Text(
                text = label,
                color = if (active) tokens.onPrimary else tokens.ink,
                fontSize = 11.5.sp,
                fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                textAlign = TextAlign.Center,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}
