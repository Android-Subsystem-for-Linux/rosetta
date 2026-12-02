package com.github.rosetta.arch

import android.content.Context

/** An APK service provider opened once per initialized Sentry, including across host adoption. */
fun interface SentryExtension {
    fun open(context: Context, sentryId: String): AutoCloseable
}
