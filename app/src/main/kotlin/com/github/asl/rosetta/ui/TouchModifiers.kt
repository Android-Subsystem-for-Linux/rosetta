package com.github.asl.rosetta.ui

import androidx.compose.ui.Modifier
import androidx.compose.ui.input.pointer.pointerInput

/** Shared touch-interception modifiers for full-screen Compose overlays. */
object TouchModifiers {
    /** Swallows all pointer events so touches on full-screen overlays cannot reach views underneath. */
    fun Modifier.consumeAllTouches(): Modifier = pointerInput(Unit) {
        awaitPointerEventScope {
            while (true) {
                awaitPointerEvent().changes.forEach { it.consume() }
            }
        }
    }
}
