package com.github.asl.rosetta.display.controls

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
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
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Icon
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
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import com.github.asl.rosetta.R
import com.github.asl.rosetta.display.DisplayUiState
import com.github.asl.rosetta.display.EvdevKeys
import com.github.asl.rosetta.ui.theme.RosettaTheme
import com.github.asl.rosetta.ui.theme.RosettaTheme.elevatedSurface

/**
 * Standalone PC shortcut & navigation pad usable without popping up the Android soft keyboard:
 * common combos, sticky modifiers + D-pad/edit keys, and F1-F12.
 */
internal object DisplayShortcutsSheet {
    private const val KEY_A = 30
    private const val KEY_C = 46
    private const val KEY_S = 31
    private const val KEY_V = 47
    private const val KEY_W = 17
    private const val KEY_X = 45
    private const val KEY_Z = 44
    private const val KEY_F4 = 62

    private data class ComboSpec(val labelRes: Int, val keys: String, val codes: IntArray)

    private val COMBO_SPECS = listOf(
        ComboSpec(
            R.string.display_shortcut_copy,
            "Ctrl+C",
            intArrayOf(EvdevKeys.KEY_LEFTCTRL, KEY_C),
        ),
        ComboSpec(
            R.string.display_action_paste,
            "Ctrl+V",
            intArrayOf(EvdevKeys.KEY_LEFTCTRL, KEY_V),
        ),
        ComboSpec(
            R.string.display_shortcut_cut,
            "Ctrl+X",
            intArrayOf(EvdevKeys.KEY_LEFTCTRL, KEY_X),
        ),
        ComboSpec(
            R.string.display_shortcut_undo,
            "Ctrl+Z",
            intArrayOf(EvdevKeys.KEY_LEFTCTRL, KEY_Z),
        ),
        ComboSpec(
            R.string.display_shortcut_select_all,
            "Ctrl+A",
            intArrayOf(EvdevKeys.KEY_LEFTCTRL, KEY_A),
        ),
        ComboSpec(
            R.string.display_shortcut_save,
            "Ctrl+S",
            intArrayOf(EvdevKeys.KEY_LEFTCTRL, KEY_S),
        ),
        ComboSpec(
            R.string.display_shortcut_close_tab,
            "Ctrl+W",
            intArrayOf(EvdevKeys.KEY_LEFTCTRL, KEY_W),
        ),
        ComboSpec(
            R.string.display_shortcut_switch_win,
            "Alt+Tab",
            intArrayOf(EvdevKeys.KEY_LEFTALT, EvdevKeys.KEY_TAB),
        ),
        ComboSpec(
            R.string.display_shortcut_close_win,
            "Alt+F4",
            intArrayOf(EvdevKeys.KEY_LEFTALT, KEY_F4),
        ),
        ComboSpec(
            R.string.display_shortcut_overview,
            "Super",
            intArrayOf(EvdevKeys.KEY_LEFTMETA),
        ),
    )

    private val FUNCTION_KEYS = listOf(
        "F1" to 59, "F2" to 60, "F3" to 61, "F4" to 62,
        "F5" to 63, "F6" to 64, "F7" to 65, "F8" to 66,
        "F9" to 67, "F10" to 68, "F11" to 87, "F12" to 88,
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
        val tokens = RosettaTheme.tokens
        var selectedTab by remember { mutableIntStateOf(0) }

        Column(
            modifier = modifier
                .widthIn(max = 460.dp)
                .fillMaxWidth()
                .heightIn(max = 440.dp)
                .elevatedSurface(
                    shape = RosettaTheme.Shapes.xxxl,
                    backgroundColor = tokens.card,
                    borderColor = tokens.borderStrong,
                    topHighlightColor = tokens.topHighlight,
                    elevation = 16.dp,
                )
                .clickable(
                    interactionSource = remember { MutableInteractionSource() },
                    indication = null,
                    onClick = {},
                )
                .padding(start = 16.dp, top = 10.dp, end = 16.dp, bottom = 16.dp),
        ) {
            RosettaTheme.SheetDragHandle(
                onDismiss = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
            )
            HeaderRow(
                onBack = { actions.onOpenPanel(DisplayUiState.ActivePanel.HUB) },
                onClose = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
            )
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
    private fun HeaderRow(onBack: () -> Unit, onClose: () -> Unit) {
        val tokens = RosettaTheme.tokens

        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = RosettaTheme.pressableSurface(
                    shape = RosettaTheme.Shapes.md,
                    backgroundColor = tokens.surfaceSubtle,
                    modifier = Modifier.size(32.dp),
                    borderColor = tokens.border,
                    onClick = onBack,
                ),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = DisplayIcons.ArrowBack,
                    contentDescription = stringResource(R.string.display_back),
                    tint = tokens.ink,
                    modifier = Modifier.size(16.dp),
                )
            }
            Spacer(Modifier.width(10.dp))
            Text(
                text = stringResource(R.string.display_shortcuts_title),
                color = tokens.ink,
                fontSize = 15.5.sp,
                letterSpacing = (-0.01).em,
                fontWeight = FontWeight.SemiBold,
                modifier = Modifier.weight(1f),
            )
            Box(
                modifier = RosettaTheme.pressableSurface(
                    shape = RosettaTheme.Shapes.md,
                    backgroundColor = tokens.surfaceSubtle,
                    modifier = Modifier.size(32.dp),
                    borderColor = tokens.border,
                    onClick = onClose,
                ),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = DisplayIcons.Close,
                    contentDescription = stringResource(R.string.display_done),
                    tint = tokens.ink,
                    modifier = Modifier.size(15.dp),
                )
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
            for (row in FUNCTION_KEYS.chunked(4)) {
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
