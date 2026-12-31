package com.github.asl.rosetta

/**
 * Pure state machine holding `webContainer` bottom padding steady across active IME slide
 * animations (`onImePrepare` to `onImeEnd`) and applying the settled IME height once when the
 * animation finishes (or immediately on non-animated dispatches), while clearing padding whenever
 * the native Display surface is visible.
 */
internal class ImePaddingState {
    private var imeBottomPx = 0
    private var showingDisplay = false
    private var imePrepared = false
    private var runningImeAnimations = 0
    private var appliedBottomPx = 0

    val isImePrepared: Boolean
        get() = imePrepared

    private val isImeAnimating: Boolean
        get() = imePrepared || runningImeAnimations > 0

    fun onImePrepare() {
        imePrepared = true
    }

    fun onImeStart(durationMillis: Long) {
        imePrepared = false
        if (durationMillis != 0L) {
            runningImeAnimations++
        }
    }

    /** Returns the new bottom padding to apply, or `null` if unchanged or still animating. */
    fun onImeEnd(): Int? {
        imePrepared = false
        if (runningImeAnimations > 0) {
            runningImeAnimations--
        }
        return if (runningImeAnimations == 0) nextPaddingIfChanged() else null
    }

    /** Records a dispatched IME bottom inset; returns new padding only when not animating. */
    fun onApplyImeBottom(bottomPx: Int): Int? {
        imeBottomPx = bottomPx.coerceAtLeast(0)
        return if (isImeAnimating) null else nextPaddingIfChanged()
    }

    /** Recovers from an API 30 orphaned `onPrepare` that never received `onStart`/`onEnd`. */
    fun onPrepareFallbackTimeout(): Int? {
        if (!imePrepared) return null
        imePrepared = false
        return if (runningImeAnimations == 0) nextPaddingIfChanged() else null
    }

    /** Updates Display visibility and returns new padding when visibility changes settled state. */
    fun setShowingDisplay(showing: Boolean): Int? {
        if (showingDisplay == showing) return null
        showingDisplay = showing
        return if (showing || !isImeAnimating) nextPaddingIfChanged() else null
    }

    fun reset() {
        imeBottomPx = 0
        showingDisplay = false
        imePrepared = false
        runningImeAnimations = 0
        appliedBottomPx = 0
    }

    private fun nextPaddingIfChanged(): Int? {
        val targetBottom = if (!showingDisplay && imeBottomPx > 0) imeBottomPx else 0
        if (appliedBottomPx == targetBottom) return null
        appliedBottomPx = targetBottom
        return targetBottom
    }
}
