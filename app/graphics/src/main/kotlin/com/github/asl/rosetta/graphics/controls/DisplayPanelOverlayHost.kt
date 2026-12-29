package com.github.asl.rosetta.graphics.controls

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.absolutePadding
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.FloatState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.core.graphics.Insets
import com.github.asl.rosetta.graphics.DisplayUiState
import com.github.asl.rosetta.ui.theme.RosettaTheme

/** Modal quick-bar and animated bottom-sheet host layered over the active Display surface. */
internal object DisplayPanelOverlayHost {
    @Composable
    fun Content(
        state: DisplayUiState,
        zoomState: FloatState,
        safeInsets: Insets,
        actions: DisplayUiState.Actions,
    ) {
        val tokens = RosettaTheme.tokens
        val density = LocalDensity.current
        val isQuickBar = state.activePanel == DisplayUiState.ActivePanel.QUICK_BAR
        val isSheet = state.activePanel != DisplayUiState.ActivePanel.NONE && !isQuickBar
        var renderedSheet by remember { mutableStateOf(DisplayUiState.ActivePanel.HUB) }
        if (isSheet) {
            renderedSheet = state.activePanel
        }

        val padLeft = with(density) { safeInsets.left.toDp() } + 12.dp
        val padRight = with(density) { safeInsets.right.toDp() } + 12.dp
        val padTop = with(density) { safeInsets.top.toDp() } + 12.dp
        val padBottom = with(density) { safeInsets.bottom.toDp() } + 14.dp

        if (isQuickBar) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .clickable(
                        interactionSource = remember { MutableInteractionSource() },
                        indication = null,
                        onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
                    ),
            )
        }
        AnimatedVisibility(
            visible = isQuickBar,
            enter = fadeIn(tween(140)) + scaleIn(tween(160), initialScale = 0.92f),
            exit = fadeOut(tween(110)),
        ) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .absolutePadding(
                        left = padLeft,
                        top = padTop,
                        right = padRight,
                        bottom = padBottom,
                    ),
                contentAlignment = Alignment.BottomCenter,
            ) {
                DisplayQuickBar.Content(state = state, actions = actions)
            }
        }
        AnimatedVisibility(
            visible = isSheet,
            enter = fadeIn(tween(180)),
            exit = fadeOut(tween(150)),
        ) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(tokens.scrim)
                    .clickable(
                        interactionSource = remember { MutableInteractionSource() },
                        indication = null,
                        onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
                    ),
            )
        }
        SheetContainer(
            visible = isSheet,
            renderedSheet = renderedSheet,
            state = state,
            zoomState = zoomState,
            padLeft = padLeft,
            padTop = padTop,
            padRight = padRight,
            padBottom = padBottom,
            actions = actions,
        )
    }

    @Composable
    private fun SheetContainer(
        visible: Boolean,
        renderedSheet: DisplayUiState.ActivePanel,
        state: DisplayUiState,
        zoomState: FloatState,
        padLeft: Dp,
        padTop: Dp,
        padRight: Dp,
        padBottom: Dp,
        actions: DisplayUiState.Actions,
    ) {
        AnimatedVisibility(
            visible = visible,
            enter = slideInVertically(
                animationSpec = spring(dampingRatio = 0.86f, stiffness = 540f),
                initialOffsetY = { it / 3 },
            ) + fadeIn(tween(160)),
            exit = slideOutVertically(
                animationSpec = tween(150),
                targetOffsetY = { it / 4 },
            ) + fadeOut(tween(130)),
        ) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .absolutePadding(
                        left = padLeft,
                        top = padTop,
                        right = padRight,
                        bottom = padBottom,
                    ),
                contentAlignment = Alignment.BottomCenter,
            ) {
                AnimatedContent(
                    targetState = renderedSheet,
                    transitionSpec = {
                        (
                            fadeIn(
                                tween(160),
                            ) + scaleIn(tween(160), initialScale = 0.97f)
                            ) togetherWith
                            fadeOut(tween(110))
                    },
                    label = "display_panel_content",
                ) { panel ->
                    when (panel) {
                        DisplayUiState.ActivePanel.HUB -> DisplayControlHub.Content(
                            state = state,
                            zoomState = zoomState,
                            actions = actions,
                        )

                        DisplayUiState.ActivePanel.SHORTCUTS -> DisplayShortcutsSheet.Content(
                            state = state,
                            actions = actions,
                        )

                        DisplayUiState.ActivePanel.SETTINGS -> DisplaySettingsSheet.Content(
                            state = state,
                            zoomState = zoomState,
                            actions = actions,
                        )

                        DisplayUiState.ActivePanel.NONE,
                        DisplayUiState.ActivePanel.QUICK_BAR,
                        -> Unit
                    }
                }
            }
        }
    }
}
