package com.github.asl.rosetta.display.controls

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.defaultMinSize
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
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.github.asl.rosetta.R
import com.github.asl.rosetta.display.DisplayUiState
import com.github.asl.rosetta.display.EvdevKeys
import com.github.asl.rosetta.ui.theme.RosettaTheme

/**
 * Standalone PC shortcut & navigation pad usable without popping up the Android soft keyboard:
 * common combos, sticky modifiers + D-pad/edit keys, and F1-F12.
 */
internal object DisplayShortcutsSheet {
    private data class ComboSpec(val labelRes: Int, val keys: String, val codes: IntArray)

    private val COMBO_SPECS = listOf(
        ComboSpec(
            R.string.display_shortcut_copy,
            "Ctrl+C",
            intArrayOf(EvdevKeys.KEY_LEFTCTRL, EvdevKeys.KEY_C),
        ),
        ComboSpec(
            R.string.display_action_paste,
            "Ctrl+V",
            intArrayOf(EvdevKeys.KEY_LEFTCTRL, EvdevKeys.KEY_V),
        ),
        ComboSpec(
            R.string.display_shortcut_cut,
            "Ctrl+X",
            intArrayOf(EvdevKeys.KEY_LEFTCTRL, EvdevKeys.KEY_X),
        ),
        ComboSpec(
            R.string.display_shortcut_undo,
            "Ctrl+Z",
            intArrayOf(EvdevKeys.KEY_LEFTCTRL, EvdevKeys.KEY_Z),
        ),
        ComboSpec(
            R.string.display_shortcut_select_all,
            "Ctrl+A",
            intArrayOf(EvdevKeys.KEY_LEFTCTRL, EvdevKeys.KEY_A),
        ),
        ComboSpec(
            R.string.display_shortcut_save,
            "Ctrl+S",
            intArrayOf(EvdevKeys.KEY_LEFTCTRL, EvdevKeys.KEY_S),
        ),
        ComboSpec(
            R.string.display_shortcut_close_tab,
            "Ctrl+W",
            intArrayOf(EvdevKeys.KEY_LEFTCTRL, EvdevKeys.KEY_W),
        ),
        ComboSpec(
            R.string.display_shortcut_switch_win,
            "Alt+Tab",
            intArrayOf(EvdevKeys.KEY_LEFTALT, EvdevKeys.KEY_TAB),
        ),
        ComboSpec(
            R.string.display_shortcut_close_win,
            "Alt+F4",
            intArrayOf(EvdevKeys.KEY_LEFTALT, EvdevKeys.KEY_F4),
        ),
        ComboSpec(
            R.string.display_shortcut_overview,
            "Super",
            intArrayOf(EvdevKeys.KEY_LEFTMETA),
        ),
    )

    private val TAB_LABELS = listOf(
        R.string.display_shortcuts_tab_combos,
        R.string.display_shortcuts_tab_nav,
        R.string.display_shortcuts_tab_fn,
    )

    private val MODIFIER_KEYS = listOf(
        "Ctrl" to EvdevKeys.KEY_LEFTCTRL,
        "Alt" to EvdevKeys.KEY_LEFTALT,
        "Shift" to EvdevKeys.KEY_LEFTSHIFT,
        "Win" to EvdevKeys.KEY_LEFTMETA,
    )

    @Composable
    fun Content(
        state: DisplayUiState,
        actions: DisplayUiState.Actions,
        modifier: Modifier = Modifier,
    ) {
        var selectedTab by remember { mutableIntStateOf(0) }

        DisplayBottomSheet.Container(
            maxWidth = 460.dp,
            maxHeight = 440.dp,
            onDismiss = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
            modifier = modifier,
        ) {
            DisplayBottomSheet.SubHeader(
                title = stringResource(R.string.display_shortcuts_title),
                onBack = { actions.onOpenPanel(DisplayUiState.ActivePanel.HUB) },
            ) {
                DisplayBottomSheet.HeaderIconButton(
                    icon = DisplayIcons.Close,
                    contentDescription = stringResource(R.string.display_done),
                    iconSize = 15.dp,
                    onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
                )
            }
            Spacer(Modifier.height(10.dp))
            TabBar(selectedTab) { selectedTab = it }
            Spacer(Modifier.height(12.dp))
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 216.dp)
                    .verticalScroll(rememberScrollState()),
            ) {
                when (selectedTab) {
                    0 -> CombosGrid(actions)
                    1 -> NavPad(state.stickyModifiers, actions)
                    else -> FunctionGrid(actions)
                }
            }
        }
    }

    @Composable
    private fun TabBar(selected: Int, onSelect: (Int) -> Unit) {
        val tokens = RosettaTheme.tokens
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(tokens.surfaceSubtle, RosettaTheme.Shapes.lg)
                .border(1.dp, tokens.border, RosettaTheme.Shapes.lg)
                .padding(3.dp),
            horizontalArrangement = Arrangement.spacedBy(3.dp),
        ) {
            TAB_LABELS.forEachIndexed { idx, res ->
                val active = idx == selected
                Box(
                    modifier = RosettaTheme.pressableSurface(
                        shape = RosettaTheme.Shapes.md,
                        backgroundColor = if (active) tokens.primary else tokens.surfaceSubtle,
                        modifier = Modifier.weight(1f),
                        key = idx,
                        selected = active,
                        onClick = { onSelect(idx) },
                    ).padding(vertical = 7.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = stringResource(res),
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
                for ((label, code) in MODIFIER_KEYS) {
                    PadKey(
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
                PadKey("Esc", false, {
                    actions.onSendKeyTap(EvdevKeys.KEY_ESC)
                }, Modifier.weight(1f))
                PadKey("Tab", false, {
                    actions.onSendKeyTap(EvdevKeys.KEY_TAB)
                }, Modifier.weight(1f))
                PadKey("Bksp", false, {
                    actions.onSendKeyTap(EvdevKeys.KEY_BACKSPACE)
                }, Modifier.weight(1f))
                PadKey("Del", false, {
                    actions.onSendKeyTap(EvdevKeys.KEY_DELETE)
                }, Modifier.weight(1f))
                PadKey(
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
                        PadKey("Home", false, {
                            actions.onSendKeyTap(EvdevKeys.KEY_HOME)
                        }, Modifier.weight(1f))
                        PadKey("PgUp", false, {
                            actions.onSendKeyTap(EvdevKeys.KEY_PAGEUP)
                        }, Modifier.weight(1f))
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        PadKey("End", false, {
                            actions.onSendKeyTap(EvdevKeys.KEY_END)
                        }, Modifier.weight(1f))
                        PadKey("PgDn", false, {
                            actions.onSendKeyTap(EvdevKeys.KEY_PAGEDOWN)
                        }, Modifier.weight(1f))
                    }
                }
                Column(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                ) {
                    PadKey(
                        label = "↑",
                        active = false,
                        onClick = { actions.onSendKeyTap(EvdevKeys.KEY_UP) },
                        modifier = Modifier.width(56.dp),
                        contentDescription = stringResource(R.string.display_key_up_cd),
                    )
                    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        PadKey(
                            label = "←",
                            active = false,
                            onClick = { actions.onSendKeyTap(EvdevKeys.KEY_LEFT) },
                            modifier = Modifier.weight(1f),
                            contentDescription = stringResource(R.string.display_key_left_cd),
                        )
                        PadKey(
                            label = "↓",
                            active = false,
                            onClick = { actions.onSendKeyTap(EvdevKeys.KEY_DOWN) },
                            modifier = Modifier.weight(1f),
                            contentDescription = stringResource(R.string.display_key_down_cd),
                        )
                        PadKey(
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
                        PadKey(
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

    @Composable
    private fun PadKey(
        label: String,
        active: Boolean,
        onClick: () -> Unit,
        modifier: Modifier = Modifier,
        fontSize: TextUnit = 12.sp,
        contentDescription: String? = null,
    ) {
        val tokens = RosettaTheme.tokens
        val haptic = LocalHapticFeedback.current
        Box(
            modifier = RosettaTheme.pressableSurface(
                shape = RosettaTheme.Shapes.md,
                backgroundColor = if (active) tokens.primary else tokens.surfaceSubtle,
                modifier = modifier.defaultMinSize(minHeight = 40.dp),
                borderColor = if (active) tokens.primary else tokens.border,
                pressedScale = 0.95f,
                key = label,
                selected = active,
                contentDescription = contentDescription,
            ) {
                haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                onClick()
            }.padding(horizontal = 6.dp, vertical = 8.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = label,
                color = if (active) tokens.onPrimary else tokens.ink,
                fontFamily = RosettaTheme.MonoFontFamily,
                fontSize = fontSize,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
            )
        }
    }
}
