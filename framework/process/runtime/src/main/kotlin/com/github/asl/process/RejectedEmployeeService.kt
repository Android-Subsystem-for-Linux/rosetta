package com.github.asl.process

import android.app.Service
import android.content.Intent
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.Process
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Fallback [Service] returned by [EmployeeServiceOverride] when a virtual slot cannot be born
 * (missing/corrupt handoff, uninstalled Split APK, or duplicate birth in a dying process).
 *
 * Returns `null` from [onBind] first so `ActivityThread` delivers `onNullBinding` to `:supervisor`
 * immediately, then terminates the process on the next main-looper frame so AMS clears the
 * process record without lingering in cached state.
 */
internal class RejectedEmployeeService : Service() {
    private val terminating = AtomicBoolean(false)

    override fun onBind(intent: Intent?): IBinder? {
        scheduleSelfTermination()
        return null
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        scheduleSelfTermination()
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        scheduleSelfTermination()
        super.onDestroy()
    }

    private fun scheduleSelfTermination() {
        if (!terminating.compareAndSet(false, true)) return
        stopSelf()
        Handler(Looper.getMainLooper()).post {
            Process.killProcess(Process.myPid())
        }
    }
}
