package com.github.asl.container

import android.os.DeadObjectException
import com.github.asl.binder.BinderRpc
import com.github.asl.binder.DeathHandle
import com.github.asl.binder.DeathHandle.Companion.linkDeathHandle
import com.github.asl.parcel.process.EmployeeInfo
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Links an [ExecSessionControl] exit listener and a [DeathHandle] together so [onExit] is
 * delivered at most once with either the process exit code or [EmployeeInfo.KILLED_EXIT_CODE].
 */
object ExecSessionWatcher {
    fun watch(session: ExecSessionControl, onExit: (Int) -> Unit): DeathHandle? {
        val reported = AtomicBoolean(false)
        var death: DeathHandle? = null
        try {
            val handle = BinderRpc.binderOf(session).linkDeathHandle {
                if (reported.compareAndSet(false, true)) {
                    onExit(EmployeeInfo.KILLED_EXIT_CODE)
                }
            }
            death = handle
            session.addListener(
                object : ExecSessionListener {
                    override fun onExit(code: Int) {
                        if (reported.compareAndSet(false, true)) {
                            handle.close()
                            onExit(code)
                        }
                    }
                },
            )
            return handle
        } catch (_: DeadObjectException) {
            death?.close()
            if (reported.compareAndSet(false, true)) {
                onExit(EmployeeInfo.KILLED_EXIT_CODE)
            }
            return null
        } catch (error: Throwable) {
            death?.close()
            throw error
        }
    }
}
