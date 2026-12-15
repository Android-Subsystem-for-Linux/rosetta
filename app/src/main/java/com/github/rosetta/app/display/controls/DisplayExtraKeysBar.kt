package com.github.rosetta.app.display.controls

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.absolutePadding
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.graphics.Insets
import com.github.rosetta.app.R
import com.github.rosetta.app.display.EvdevKeys
import com.github.rosetta.app.ui.theme.RosettaTheme

/**
 * Extra-keys toolbar docked flush above the Android soft keyboard:
 * primary modifiers/navigation row, expandable Fn + combos row, and pinned keyboard-hide button.
 */
internal object DisplayExtraKeysBar {
    private val KeyShape = RosettaTheme.Shapes.md
    private const val KEY_A = 30
    private const val KEY_C = 46
    private const val KEY_S = 31
    private const val KEY_V = 47
    private const val KEY_X = 45
    private const val KEY_Z = 44
    private const val KEY_INS = 110
    private const val KEY_F4 = 62

    private data class KeySpec(
        val label: String,
        val code: Int,
        val sticky: Boolean = false,
        val cdRes: Int? = null,
    )

    private val PRIMARY_KEYS = listOf(
        KeySpec("Esc", EvdevKeys.KEY_ESC),
        KeySpec("Tab", EvdevKeys.KEY_TAB),
        KeySpec("Ctrl", EvdevKeys.KEY_LEFTCTRL, sticky = true),
        KeySpec("Alt", EvdevKeys.KEY_LEFTALT, sticky = true),
        KeySpec("Shift", EvdevKeys.KEY_LEFTSHIFT, sticky = true),
        KeySpec("Win", EvdevKeys.KEY_LEFTMETA, sticky = true),
        KeySpec("←", EvdevKeys.KEY_LEFT, cdRes = R.string.display_key_left_cd),
        KeySpec("↑", EvdevKeys.KEY_UP, cdRes = R.string.display_key_up_cd),
        KeySpec("↓", EvdevKeys.KEY_DOWN, cdRes = R.string.display_key_down_cd),
        KeySpec("→", EvdevKeys.KEY_RIGHT, cdRes = R.string.display_key_right_cd),
        KeySpec("Home", EvdevKeys.KEY_HOME),
        KeySpec("End", EvdevKeys.KEY_END),
        KeySpec("PgUp", EvdevKeys.KEY_PAGEUP),
        KeySpec("PgDn", EvdevKeys.KEY_PAGEDOWN),
        KeySpec("Del", EvdevKeys.KEY_DELETE),
        KeySpec("Ins", KEY_INS),
    )

    private val QUICK_COMBOS = listOf(
        "Ctrl+C" to intArrayOf(EvdevKeys.KEY_LEFTCTRL, KEY_C),
        "Ctrl+V" to intArrayOf(EvdevKeys.KEY_LEFTCTRL, KEY_V),
        "Ctrl+X" to intArrayOf(EvdevKeys.KEY_LEFTCTRL, KEY_X),
        "Ctrl+Z" to intArrayOf(EvdevKeys.KEY_LEFTCTRL, KEY_Z),
        "Ctrl+A" to intArrayOf(EvdevKeys.KEY_LEFTCTRL, KEY_A),
        "Ctrl+S" to intArrayOf(EvdevKeys.KEY_LEFTCTRL, KEY_S),
        "Alt+Tab" to intArrayOf(EvdevKeys.KEY_LEFTALT, EvdevKeys.KEY_TAB),
        "Alt+F4" to intArrayOf(EvdevKeys.KEY_LEFTALT, KEY_F4),
    )

    private val FUNCTION_KEYS = listOf(
        "F1" to 59, "F2" to 60, "F3" to 61, "F4" to 62,
        "F5" to 63, "F6" to 64, "F7" to 65, "F8" to 66,
        "F9" to 67, "F10" to 68, "F11" to 87, "F12" to 88,
    )

    @Composable
    fun Content(
        stickyModifiers: Set<Int>,
        cutoutInsets: Insets,
        imeBottomPx: Int,
        onSendKeyTap: (Int) -> Unit,
        onToggleStickyModifier: (Int) -> Unit,
        onSendCombo: (IntArray) -> Unit,
        onHideKeyboard: () -> Unit,
        onBarHeightChanged: (Int) -> Unit,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        val density = LocalDensity.current
        var fnExpanded by remember { mutableStateOf(false) }

        val bottomPad = with(density) {
            (if (imeBottomPx > 0) imeBottomPx else cutoutInsets.bottom).toDp()
        }
        val leftPad = with(density) { cutoutInsets.left.toDp() } + 8.dp
        val rightPad = with(density) { cutoutInsets.right.toDp() } + 8.dp

        Column(
            modifier = modifier
                .fillMaxWidth()
                .padding(bottom = bottomPad)
                .onSizeChanged { onBarHeightChanged(it.height) }
                .background(tokens.card)
                .border(0.5.dp, tokens.borderStrong),
        ) {
            AnimatedVisibility(visible = fnExpanded) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState())
                        .absolutePadding(
                            left = leftPad,
                            top = 6.dp,
                            right = rightPad,
                            bottom = 2.dp,
                        ),
                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    for ((label, codes) in QUICK_COMBOS) {
                        KeyCap(label = label, active = false) { onSendCombo(codes) }
                    }
                    for ((label, code) in FUNCTION_KEYS) {
                        KeyCap(label = label, active = false) { onSendKeyTap(code) }
                    }
                }
            }

            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .absolutePadding(left = leftPad, top = 5.dp, right = rightPad, bottom = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                val primaryScroll = rememberScrollState()
                Box(modifier = Modifier.weight(1f)) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .horizontalScroll(primaryScroll),
                        horizontalArrangement = Arrangement.spacedBy(5.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        for (spec in PRIMARY_KEYS) {
                            val active = spec.sticky && spec.code in stickyModifiers
                            val cd = spec.cdRes?.let { stringResource(it) }
                            KeyCap(label = spec.label, active = active, contentDescription = cd) {
                                if (spec.sticky) {
                                    onToggleStickyModifier(spec.code)
                                } else {
                                    onSendKeyTap(spec.code)
                                }
                            }
                        }
                    }
                    if (primaryScroll.canScrollForward) {
                        Box(
                            modifier = Modifier
                                .align(Alignment.CenterEnd)
                                .width(18.dp)
                                .height(36.dp)
                                .background(
                                    Brush.horizontalGradient(
                                        listOf(Color.Transparent, tokens.card),
                                    ),
                                ),
                        )
                    }
                }
                Spacer(Modifier.width(6.dp))
                Box(
                    modifier = Modifier
                        .width(1.dp)
                        .height(22.dp)
                        .background(tokens.borderStrong),
                )
                Spacer(Modifier.width(6.dp))
                KeyCap(label = "Fn", active = fnExpanded) { fnExpanded = !fnExpanded }
                Spacer(Modifier.width(5.dp))
                Box(
                    modifier = RosettaTheme.pressableSurface(
                        shape = KeyShape,
                        backgroundColor = tokens.surfaceSubtle,
                        modifier = Modifier.defaultMinSize(minWidth = 36.dp, minHeight = 36.dp),
                        borderColor = tokens.border,
                        pressedScale = 0.94f,
                        onClick = onHideKeyboard,
                    ).padding(horizontal = 8.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        imageVector = DisplayIcons.KeyboardHide,
                        contentDescription = stringResource(R.string.display_hide_keyboard_cd),
                        tint = tokens.ink,
                        modifier = Modifier.size(18.dp),
                    )
                }
            }
        }
    }

    @Composable
    private fun KeyCap(
        label: String,
        active: Boolean,
        contentDescription: String? = null,
        onClick: () -> Unit,
    ) {
        val tokens = RosettaTheme.tokens
        val haptic = LocalHapticFeedback.current
        Box(
            modifier = RosettaTheme.pressableSurface(
                shape = KeyShape,
                backgroundColor = if (active) tokens.primary else tokens.surfaceSubtle,
                modifier = Modifier.defaultMinSize(minWidth = 36.dp, minHeight = 36.dp),
                borderColor = if (active) tokens.primary else tokens.border,
                pressedScale = 0.94f,
                key = label,
                selected = active,
                contentDescription = contentDescription,
            ) {
                haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                onClick()
            }.padding(horizontal = 10.dp, vertical = 6.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = label,
                color = if (active) tokens.onPrimary else tokens.ink,
                fontFamily = RosettaTheme.MonoFontFamily,
                fontSize = 12.sp,
                fontWeight = FontWeight.SemiBold,
            )
        }
    }
}
