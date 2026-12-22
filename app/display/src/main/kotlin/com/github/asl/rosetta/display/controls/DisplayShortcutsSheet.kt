package com.github.asl.rosetta.display.controls

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.github.asl.rosetta.display.DisplayUiState
import com.github.asl.rosetta.display.EvdevKeys
import com.github.asl.rosetta.display.R
import com.github.asl.rosetta.ui.theme.RosettaTheme

/**
 * Standalone PC shortcut & navigation pad usable without popping up the Android soft keyboard:
 * common combos, sticky modifiers + D-pad/edit keys, and F1-F12.
 */
internal object DisplayShortcutsSheet {
    private data class ComboSpec(val labelRes: Int, val keys: String, val codes: IntArray)

    private val COMBO_SPECS = buildList {
        val labelsByKeys = mapOf(
            "Ctrl+C" to R.string.display_shortcut_copy,
            "Ctrl+V" to R.string.display_action_paste,
            "Ctrl+X" to R.string.display_shortcut_cut,
            "Ctrl+Z" to R.string.display_shortcut_undo,
            "Ctrl+A" to R.string.display_shortcut_select_all,
            "Ctrl+S" to R.string.display_shortcut_save,
            "Alt+Tab" to R.string.display_shortcut_switch_win,
            "Alt+F4" to R.string.display_shortcut_close_win,
        )
        for ((keys, codes) in EvdevKeys.QUICK_COMBOS) {
            add(ComboSpec(labelsByKeys.getValue(keys), keys, codes))
        }
        add(
            ComboSpec(
                R.string.display_shortcut_close_tab,
                "Ctrl+W",
                intArrayOf(EvdevKeys.KEY_LEFTCTRL, EvdevKeys.KEY_W),
            ),
        )
        add(
            ComboSpec(
                R.string.display_shortcut_overview,
                "Super",
                intArrayOf(EvdevKeys.KEY_LEFTMETA),
            ),
        )
    }

    private val TAB_LABELS = listOf(
        R.string.display_shortcuts_tab_combos,
        R.string.display_shortcuts_tab_nav,
        R.string.display_shortcuts_tab_fn,
    )

    @Composable
    fun Content(
        state: DisplayUiState,
        actions: DisplayUiState.Actions,
        modifier: Modifier = Modifier,
    ) {
        var selectedTab by remember { mutableIntStateOf(0) }

        BoxWithConstraints(
            modifier = modifier.fillMaxWidth(),
            contentAlignment = Alignment.BottomCenter,
        ) {
            val landscapeCompact = maxWidth >= 560.dp && maxHeight < 480.dp
            val maxCardHeight = if (landscapeCompact) {
                (maxHeight * 0.90f).coerceAtLeast(220.dp)
            } else {
                440.dp
            }
            DisplayBottomSheet.Container(
                maxWidth = if (landscapeCompact) 600.dp else 460.dp,
                maxHeight = maxCardHeight,
                onDismiss = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
                bottomPadding = if (landscapeCompact) 12.dp else 16.dp,
            ) {
                DisplayBottomSheet.SubHeader(
                    title = stringResource(R.string.display_shortcuts_title),
                    onBack = { actions.onOpenPanel(DisplayUiState.ActivePanel.HUB) },
                ) {
                    DisplayBottomSheet.HeaderIconButton(
                        iconRes = R.drawable.ic_display_close,
                        contentDescription = stringResource(R.string.display_done),
                        iconSize = 15.dp,
                        onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
                    )
                }
                Spacer(Modifier.height(if (landscapeCompact) 8.dp else 10.dp))
                TabBar(selectedTab) { selectedTab = it }
                Spacer(Modifier.height(if (landscapeCompact) 8.dp else 12.dp))
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = if (landscapeCompact) 120.dp else 216.dp)
                        .verticalScroll(rememberScrollState()),
                ) {
                    when (selectedTab) {
                        0 -> CombosGrid(actions)
                        1 -> NavPad(state.client.stickyModifiers, actions)
                        else -> FunctionGrid(actions)
                    }
                }
            }
        }
    }

    @Composable
    private fun TabBar(selected: Int, onSelect: (Int) -> Unit) {
        DisplayControlPrimitives.SegmentedRow(
            options = TAB_LABELS.mapIndexed { idx, res ->
                DisplayControlPrimitives.SegmentOption(idx, stringResource(res))
            },
            selected = selected,
            onSelect = onSelect,
            containerColor = RosettaTheme.tokens.surfaceSubtle,
            itemPadding = PaddingValues(vertical = 7.dp),
        )
    }

    @Composable
    private fun CombosGrid(actions: DisplayUiState.Actions) {
        val tokens = RosettaTheme.tokens
        val haptic = LocalHapticFeedback.current
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            for (rowItems in COMBO_SPECS.chunked(3)) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    for (spec in rowItems) {
                        Column(
                            modifier = RosettaTheme.pressableSurface(
                                shape = RosettaTheme.Shapes.lg,
                                backgroundColor = tokens.surfaceSubtle,
                                modifier = Modifier.weight(1f),
                                borderColor = tokens.border,
                                pressedScale = 0.96f,
                                key = spec.keys,
                            ) {
                                haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                actions.onSendCombo(*spec.codes)
                            }.padding(horizontal = 8.dp, vertical = 9.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                        ) {
                            Text(
                                text = stringResource(spec.labelRes),
                                color = tokens.ink,
                                fontSize = 12.5.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = spec.keys,
                                color = tokens.inkMuted,
                                fontFamily = RosettaTheme.MonoFontFamily,
                                fontSize = 10.5.sp,
                                maxLines = 1,
                            )
                        }
                    }
                }
            }
        }
    }

    @Composable
    private fun NavPad(stickyModifiers: Set<Int>, actions: DisplayUiState.Actions) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                for ((label, code) in EvdevKeys.MODIFIER_KEYS) {
                    DisplayControlPrimitives.KeyCap(
                        label = label,
                        active = code in stickyModifiers,
                        onClick = { actions.onToggleStickyModifier(code) },
                        modifier = Modifier.weight(1f),
                    )
                }
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                DisplayControlPrimitives.KeyCap("Esc", false, {
                    actions.onSendKeyTap(EvdevKeys.KEY_ESC)
                }, Modifier.weight(1f))
                DisplayControlPrimitives.KeyCap("Tab", false, {
                    actions.onSendKeyTap(EvdevKeys.KEY_TAB)
                }, Modifier.weight(1f))
                DisplayControlPrimitives.KeyCap("Bksp", false, {
                    actions.onSendKeyTap(EvdevKeys.KEY_BACKSPACE)
                }, Modifier.weight(1f))
                DisplayControlPrimitives.KeyCap("Del", false, {
                    actions.onSendKeyTap(EvdevKeys.KEY_DELETE)
                }, Modifier.weight(1f))
                DisplayControlPrimitives.KeyCap(
                    label = "↵",
                    active = false,
                    onClick = { actions.onSendKeyTap(EvdevKeys.KEY_ENTER) },
                    modifier = Modifier.weight(1f),
                    fontSize = 16.sp,
                    contentDescription = stringResource(R.string.display_key_enter_cd),
                )
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        DisplayControlPrimitives.KeyCap("Home", false, {
                            actions.onSendKeyTap(EvdevKeys.KEY_HOME)
                        }, Modifier.weight(1f))
                        DisplayControlPrimitives.KeyCap("PgUp", false, {
                            actions.onSendKeyTap(EvdevKeys.KEY_PAGEUP)
                        }, Modifier.weight(1f))
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        DisplayControlPrimitives.KeyCap("End", false, {
                            actions.onSendKeyTap(EvdevKeys.KEY_END)
                        }, Modifier.weight(1f))
                        DisplayControlPrimitives.KeyCap("PgDn", false, {
                            actions.onSendKeyTap(EvdevKeys.KEY_PAGEDOWN)
                        }, Modifier.weight(1f))
                    }
                }
                Column(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                ) {
                    DisplayControlPrimitives.KeyCap(
                        label = "↑",
                        active = false,
                        onClick = { actions.onSendKeyTap(EvdevKeys.KEY_UP) },
                        modifier = Modifier.width(56.dp),
                        contentDescription = stringResource(R.string.display_key_up_cd),
                    )
                    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        DisplayControlPrimitives.KeyCap(
                            label = "←",
                            active = false,
                            onClick = { actions.onSendKeyTap(EvdevKeys.KEY_LEFT) },
                            modifier = Modifier.weight(1f),
                            contentDescription = stringResource(R.string.display_key_left_cd),
                        )
                        DisplayControlPrimitives.KeyCap(
                            label = "↓",
                            active = false,
                            onClick = { actions.onSendKeyTap(EvdevKeys.KEY_DOWN) },
                            modifier = Modifier.weight(1f),
                            contentDescription = stringResource(R.string.display_key_down_cd),
                        )
                        DisplayControlPrimitives.KeyCap(
                            label = "→",
                            active = false,
                            onClick = { actions.onSendKeyTap(EvdevKeys.KEY_RIGHT) },
                            modifier = Modifier.weight(1f),
                            contentDescription = stringResource(R.string.display_key_right_cd),
                        )
                    }
                }
            }
        }
    }

    @Composable
    private fun FunctionGrid(actions: DisplayUiState.Actions) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            for (row in EvdevKeys.FUNCTION_KEYS.chunked(4)) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    for ((label, code) in row) {
                        DisplayControlPrimitives.KeyCap(
                            label = label,
                            active = false,
                            onClick = { actions.onSendKeyTap(code) },
                            modifier = Modifier.weight(1f),
                        )
                    }
                }
            }
        }
    }
}
