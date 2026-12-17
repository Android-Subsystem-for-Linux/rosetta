package com.github.asl.rosetta.dashboard.launch

import android.graphics.Bitmap
import androidx.activity.ComponentActivity
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import com.github.asl.foundation.QueuedWork
import com.github.asl.rosetta.dashboard.DashboardHost
import dagger.hilt.android.scopes.ActivityScoped
import javax.inject.Inject

/** PixelCopy must start before Android tears down the window surface on stop. */
@ActivityScoped
class DashboardSnapshot @Inject constructor() : DefaultLifecycleObserver {
    private var capture: (() -> Unit)? = null
    private var snapshot: PendingSnapshot? = null

    private class PendingSnapshot {
        private var bitmap: Bitmap? = null
        private var closed = false

        @Synchronized
        fun complete(result: Bitmap?) {
            if (closed) {
                result?.recycle()
            } else {
                bitmap = result
            }
        }

        @Synchronized
        fun consume(): Bitmap? {
            closed = true
            val result = bitmap
            bitmap = null
            return result
        }
    }

    fun attach(activity: ComponentActivity, host: DashboardHost) {
        capture = { capturePage(activity, host) }
        activity.lifecycle.addObserver(this)
    }

    fun detach(activity: ComponentActivity) {
        activity.lifecycle.removeObserver(this)
        capture = null
        discard()
    }

    fun onTopResumedChanged(resumed: Boolean) {
        if (resumed) discard() else capture?.invoke()
    }

    override fun onResume(owner: LifecycleOwner) = discard()

    override fun onPause(owner: LifecycleOwner) {
        capture?.invoke()
    }

    private fun capturePage(activity: ComponentActivity, host: DashboardHost) {
        if (snapshot != null) return
        val pending = PendingSnapshot()
        snapshot = pending
        host.capturePixels(activity.window, QueuedWork.handler, pending::complete)
    }

    fun consume(): Bitmap? {
        val pending = snapshot ?: return null
        snapshot = null
        return pending.consume()
    }

    private fun discard() {
        consume()?.recycle()
    }
}
