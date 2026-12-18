package com.github.asl.rosetta.display.controls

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
import com.github.asl.rosetta.R
import com.github.asl.rosetta.display.EvdevKeys
import com.github.asl.rosetta.ui.theme.RosettaTheme

/**
 * Extra-keys toolbar docked flush above the Android soft keyboard:
 * primary modifiers/navigation row, expandable Fn + combos row, and pinned keyboard-hide button.
 */
internal object DisplayExtraKeysBar {
    private val KeyShape = RosettaTheme.Shapes.md

    private data class KeySpec(
        val label: String,
        val code: Int,
        val sticky: Boolean = false,
        val cdRes: Int? = null,
    )

    private val PRIMARY_KEYS = buildList {
        add(KeySpec("Esc", EvdevKeys.KEY_ESC))
        add(KeySpec("Tab", EvdevKeys.KEY_TAB))
        for ((label, code) in EvdevKeys.MODIFIER_KEYS) {
            add(KeySpec(label, code, sticky = true))
        }
        add(KeySpec("←", EvdevKeys.KEY_LEFT, cdRes = R.string.display_key_left_cd))
        add(KeySpec("↑", EvdevKeys.KEY_UP, cdRes = R.string.display_key_up_cd))
        add(KeySpec("↓", EvdevKeys.KEY_DOWN, cdRes = R.string.display_key_down_cd))
        add(KeySpec("→", EvdevKeys.KEY_RIGHT, cdRes = R.string.display_key_right_cd))
        add(KeySpec("Home", EvdevKeys.KEY_HOME))
        add(KeySpec("End", EvdevKeys.KEY_END))
        add(KeySpec("PgUp", EvdevKeys.KEY_PAGEUP))
        add(KeySpec("PgDn", EvdevKeys.KEY_PAGEDOWN))
        add(KeySpec("Del", EvdevKeys.KEY_DELETE))
        add(KeySpec("Ins", EvdevKeys.KEY_INSERT))
    }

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
                    for ((label, codes) in EvdevKeys.QUICK_COMBOS) {
                        KeyCap(label = label, active = false) { onSendCombo(codes) }
                    }
                    for ((label, code) in EvdevKeys.FUNCTION_KEYS) {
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
        DisplayControlPrimitives.KeyCap(
            label = label,
            active = active,
            onClick = onClick,
            shape = KeyShape,
            minWidth = 36.dp,
            minHeight = 36.dp,
            contentPadding = androidx.compose.foundation.layout.PaddingValues(
                horizontal = 10.dp,
                vertical = 6.dp,
            ),
            pressedScale = 0.94f,
            contentDescription = contentDescription,
        )
    }
}
