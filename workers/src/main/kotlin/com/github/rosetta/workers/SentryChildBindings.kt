package com.github.rosetta.workers

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import com.github.rosetta.workers.parcel.WorkerLease
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout

/** sentry 到子 worker 的真实 AMS 绑定。Supervisor 的会话更新不会
 * 解除这些绑定;对象代理本身不能替代 Android ServiceConnection。 */
class SentryChildBindings(private val context: Context) {
    private class Child(val connection: ServiceConnection, val shell: IBinder, val dead: AtomicBoolean)
    private val children = ConcurrentHashMap<String, Child>()
    private val closed = AtomicBoolean(false)

    fun retain(lease: WorkerLease, onDeath: () -> Unit) = runBlocking {
        check(!closed.get()) { "sentry 子 worker 绑定已经关闭" }
        children[lease.params.workerId]?.let { existing ->
            check(existing.shell == lease.shell && existing.shell.isBinderAlive) { "子 worker 身份改变" }
            return@runBlocking
        }
        val ready = CompletableDeferred<IBinder>()
        val aborted = AtomicBoolean(false)
        val connection = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, binder: IBinder) {
                if (aborted.get()) return
                ready.complete(binder)
            }
            override fun onServiceDisconnected(name: ComponentName) {}
            override fun onNullBinding(name: ComponentName) { ready.completeExceptionally(IllegalStateException("子 worker 拒绝绑定")) }
            override fun onBindingDied(name: ComponentName) { ready.completeExceptionally(IllegalStateException("子 worker 绑定失效")) }
        }
        val intent = Intent().setComponent(ComponentName(context.packageName, lease.component))
            .putExtra(WorkerBindings.EXTRA_SPAWN_PARAMS, lease.params)
        var bound = false
        try {
            bound = context.bindService(intent, connection, Context.BIND_AUTO_CREATE or Context.BIND_IMPORTANT)
            check(bound) { "子 worker 重要绑定被拒" }
            val binder = withTimeout(15_000) { ready.await() }
            check(binder == lease.shell) { "不能用新进程替换在役子 worker" }
            val identity = if (lease.params.role == com.github.rosetta.workers.parcel.SpawnParams.ROLE_EXECUTOR)
                ISandbox.Stub.asInterface(binder).identity() else ISystem.Stub.asInterface(binder).identity()
            check(identity.pid == lease.pid && identity.workerId == lease.params.workerId &&
                identity.requestId == lease.params.requestId && identity.containerId == lease.params.containerId &&
                identity.role == lease.params.role && identity.uid == lease.uid && identity.instanceId == lease.instanceId) { "子 worker 身份不符" }
            val child = Child(connection, binder, AtomicBoolean(false))
            check(children.putIfAbsent(lease.params.workerId, child) == null) { "子 worker 重复绑定" }
            if (closed.get()) { children.remove(lease.params.workerId,child); error("sentry 子 worker 绑定已经关闭") }
            try {
                binder.linkToDeath({
                    if (child.dead.compareAndSet(false,true)) {
                        children.remove(lease.params.workerId,child)
                        runCatching { context.unbindService(connection) }
                        onDeath()
                    }
                },0)
            } catch (error: Throwable) {
                children.remove(lease.params.workerId,child)
                throw error
            }
        } catch (error: Throwable) {
            aborted.set(true)
            if (bound) runCatching { context.unbindService(connection) }
            throw error
        }
    }

    fun release(workerId: String) {
        children.remove(workerId)?.let { runCatching { context.unbindService(it.connection) } }
    }

    fun close() {
        if (!closed.compareAndSet(false,true)) return
        children.values.forEach { child -> runCatching { context.unbindService(child.connection) } }
        children.clear()
    }
}
