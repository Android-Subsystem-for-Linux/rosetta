package com.github.asl.rosetta

import androidx.core.splashscreen.SplashScreen

/**
 * Stable host contract implemented by thin shell Activities (`MainShellActivity` and
 * `DisplayShellActivity`) and exposed via Hilt `ActivityModule`, supplying the cold-start
 * [SplashScreen] installed before `Activity.super.onCreate` and optional split-provided display
 * capabilities.
 */
interface MainShellHost {
    /** Cold-start [SplashScreen] installed before `Activity.super.onCreate`. */
    val splashScreen: SplashScreen

    /** Optional `split_graphics` display coordinator; `null` on base-only shells. */
    val displayExtension: DisplayShellExtension? get() = null
}
