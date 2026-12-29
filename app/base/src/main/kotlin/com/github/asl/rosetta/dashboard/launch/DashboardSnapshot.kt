package com.github.asl.rosetta.dashboard.launch

import android.graphics.Bitmap
import androidx.activity.ComponentActivity
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import com.github.asl.rosetta.ActivityWindowEvents
import com.github.asl.rosetta.dashboard.DashboardHost
import dagger.hilt.android.scopes.FragmentScoped
import javax.inject.Inject

/** PixelCopy must start before Android tears down the window surface on stop. */
@FragmentScoped
class DashboardSnapshot @Inject constructor(
    private val activity: ComponentActivity,
    private val windowEvents: ActivityWindowEvents,
) : DefaultLifecycleObserver {
    private var capture: (() -> Unit)? = null
    private var snapshot: PendingSnapshot? = null
    private var topResumedHandle: AutoCloseable? = null

    private class PendingSnapshot {
        private var bitmap: Bitmap? = null
        private var closed = false

        fun complete(result: Bitmap?) {
            if (closed) {
                result?.recycle()
            } else {
                bitmap = result
            }
        }

        fun consume(): Bitmap? {
            closed = true
            val result = bitmap
            bitmap = null
            return result
        }
    }

    fun attach(owner: LifecycleOwner, host: DashboardHost) {
        capture = { capturePage(host) }
        owner.lifecycle.addObserver(this)
        topResumedHandle?.close()
        topResumedHandle = windowEvents.addOnTopResumedChangedListener(::onTopResumedChanged)
    }

    fun detach(owner: LifecycleOwner) {
        topResumedHandle?.close()
        topResumedHandle = null
        owner.lifecycle.removeObserver(this)
        capture = null
        discard()
    }

    override fun onResume(owner: LifecycleOwner) = discard()

    override fun onPause(owner: LifecycleOwner) {
        capture?.invoke()
    }

    private fun onTopResumedChanged(resumed: Boolean) {
        if (resumed) discard() else capture?.invoke()
    }

    private fun capturePage(host: DashboardHost) {
        if (snapshot != null) return
        val pending = PendingSnapshot()
        snapshot = pending
        host.capturePixels(activity.window, pending::complete)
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
