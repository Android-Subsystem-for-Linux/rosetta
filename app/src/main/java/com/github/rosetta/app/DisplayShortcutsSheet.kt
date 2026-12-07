package com.github.rosetta.app

import androidx.compose.foundation.LocalIndication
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
import androidx.compose.ui.draw.clip
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import com.github.rosetta.app.RosettaTheme.elevatedSurface
import com.github.rosetta.app.RosettaTheme.scaleOf
import com.github.rosetta.sys.display.LinuxInputCodec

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
            intArrayOf(LinuxInputCodec.KEY_LEFTCTRL, KEY_C),
        ),
        ComboSpec(
            R.string.display_shortcut_paste,
            "Ctrl+V",
            intArrayOf(LinuxInputCodec.KEY_LEFTCTRL, KEY_V),
        ),
        ComboSpec(
            R.string.display_shortcut_cut,
            "Ctrl+X",
            intArrayOf(LinuxInputCodec.KEY_LEFTCTRL, KEY_X),
        ),
        ComboSpec(
            R.string.display_shortcut_undo,
            "Ctrl+Z",
            intArrayOf(LinuxInputCodec.KEY_LEFTCTRL, KEY_Z),
        ),
        ComboSpec(
            R.string.display_shortcut_select_all,
            "Ctrl+A",
            intArrayOf(LinuxInputCodec.KEY_LEFTCTRL, KEY_A),
        ),
        ComboSpec(
            R.string.display_shortcut_save,
            "Ctrl+S",
            intArrayOf(LinuxInputCodec.KEY_LEFTCTRL, KEY_S),
        ),
        ComboSpec(
            R.string.display_shortcut_close_tab,
            "Ctrl+W",
            intArrayOf(LinuxInputCodec.KEY_LEFTCTRL, KEY_W),
        ),
        ComboSpec(
            R.string.display_shortcut_switch_win,
            "Alt+Tab",
            intArrayOf(LinuxInputCodec.KEY_LEFTALT, LinuxInputCodec.KEY_TAB),
        ),
        ComboSpec(
            R.string.display_shortcut_close_win,
            "Alt+F4",
            intArrayOf(LinuxInputCodec.KEY_LEFTALT, KEY_F4),
        ),
        ComboSpec(
            R.string.display_shortcut_overview,
            "Super",
            intArrayOf(LinuxInputCodec.KEY_LEFTMETA),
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
        "Ctrl" to LinuxInputCodec.KEY_LEFTCTRL,
        "Alt" to LinuxInputCodec.KEY_LEFTALT,
        "Shift" to LinuxInputCodec.KEY_LEFTSHIFT,
        "Win" to LinuxInputCodec.KEY_LEFTMETA,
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
                .fillMaxWidth()
                .widthIn(max = 460.dp)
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
            Box(modifier = Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
                RosettaTheme.SheetDragHandle()
            }
            Spacer(Modifier.height(10.dp))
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
        val backInteraction = remember { MutableInteractionSource() }
        val closeInteraction = remember { MutableInteractionSource() }
        val backScale = RosettaTheme.rememberPressScale(backInteraction)
        val closeScale = RosettaTheme.rememberPressScale(closeInteraction)

        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = Modifier
                    .scaleOf(backScale)
                    .size(32.dp)
                    .clip(RosettaTheme.Shapes.md)
                    .background(tokens.surfaceSubtle)
                    .border(1.dp, tokens.border, RosettaTheme.Shapes.md)
                    .clickable(
                        interactionSource = backInteraction,
                        indication = LocalIndication.current,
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
                modifier = Modifier
                    .scaleOf(closeScale)
                    .size(32.dp)
                    .clip(RosettaTheme.Shapes.md)
                    .background(tokens.surfaceSubtle)
                    .border(1.dp, tokens.border, RosettaTheme.Shapes.md)
                    .clickable(
                        interactionSource = closeInteraction,
                        indication = LocalIndication.current,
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
                val interaction = remember(idx) { MutableInteractionSource() }
                val scale = RosettaTheme.rememberPressScale(interaction)
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .scaleOf(scale)
                        .clip(RosettaTheme.Shapes.md)
                        .background(if (active) tokens.primary else tokens.surfaceSubtle)
                        .clickable(
                            interactionSource = interaction,
                            indication = LocalIndication.current,
                        ) { onSelect(idx) }
                        .padding(vertical = 7.dp),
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
                        val interaction = remember(spec.keys) { MutableInteractionSource() }
                        val scale = RosettaTheme.rememberPressScale(
                            interaction,
                            pressedScale = 0.96f,
                        )
                        Column(
                            modifier = Modifier
                                .weight(1f)
                                .scaleOf(scale)
                                .clip(RosettaTheme.Shapes.lg)
                                .background(tokens.surfaceSubtle)
                                .border(1.dp, tokens.border, RosettaTheme.Shapes.lg)
                                .clickable(
                                    interactionSource = interaction,
                                    indication = LocalIndication.current,
                                ) {
                                    haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                    actions.onSendCombo(*spec.codes)
                                }
                                .padding(horizontal = 8.dp, vertical = 9.dp),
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
                    actions.onSendKeyTap(LinuxInputCodec.KEY_ESC)
                }, Modifier.weight(1f))
                PadKey("Tab", false, {
                    actions.onSendKeyTap(LinuxInputCodec.KEY_TAB)
                }, Modifier.weight(1f))
                PadKey("Bksp", false, {
                    actions.onSendKeyTap(LinuxInputCodec.KEY_BACKSPACE)
                }, Modifier.weight(1f))
                PadKey("Del", false, {
                    actions.onSendKeyTap(LinuxInputCodec.KEY_DELETE)
                }, Modifier.weight(1f))
                PadKey("↵", false, {
                    actions.onSendKeyTap(LinuxInputCodec.KEY_ENTER)
                }, Modifier.weight(1f))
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
                            actions.onSendKeyTap(LinuxInputCodec.KEY_HOME)
                        }, Modifier.weight(1f))
                        PadKey("PgUp", false, {
                            actions.onSendKeyTap(LinuxInputCodec.KEY_PAGEUP)
                        }, Modifier.weight(1f))
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        PadKey("End", false, {
                            actions.onSendKeyTap(LinuxInputCodec.KEY_END)
                        }, Modifier.weight(1f))
                        PadKey("PgDn", false, {
                            actions.onSendKeyTap(LinuxInputCodec.KEY_PAGEDOWN)
                        }, Modifier.weight(1f))
                    }
                }
                Column(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                ) {
                    PadKey("↑", false, {
                        actions.onSendKeyTap(LinuxInputCodec.KEY_UP)
                    }, Modifier.width(56.dp))
                    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        PadKey("←", false, {
                            actions.onSendKeyTap(LinuxInputCodec.KEY_LEFT)
                        }, Modifier.weight(1f))
                        PadKey("↓", false, {
                            actions.onSendKeyTap(LinuxInputCodec.KEY_DOWN)
                        }, Modifier.weight(1f))
                        PadKey("→", false, {
                            actions.onSendKeyTap(LinuxInputCodec.KEY_RIGHT)
                        }, Modifier.weight(1f))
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
    ) {
        val tokens = RosettaTheme.tokens
        val haptic = LocalHapticFeedback.current
        val interaction = remember(label) { MutableInteractionSource() }
        val scale = RosettaTheme.rememberPressScale(interaction, pressedScale = 0.95f)
        Box(
            modifier = modifier
                .scaleOf(scale)
                .defaultMinSize(minHeight = 40.dp)
                .clip(RosettaTheme.Shapes.md)
                .background(if (active) tokens.primary else tokens.surfaceSubtle)
                .border(
                    1.dp,
                    if (active) tokens.primary else tokens.border,
                    RosettaTheme.Shapes.md,
                )
                .clickable(
                    interactionSource = interaction,
                    indication = LocalIndication.current,
                ) {
                    haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                    onClick()
                }
                .padding(horizontal = 6.dp, vertical = 8.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = label,
                color = if (active) tokens.onPrimary else tokens.ink,
                fontFamily = RosettaTheme.MonoFontFamily,
                fontSize = 12.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
            )
        }
    }
}
