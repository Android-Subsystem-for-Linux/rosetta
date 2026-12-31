package com.github.asl.binder.discovery

import android.os.DeadObjectException
import android.os.IBinder
import android.os.Process
import android.os.RemoteException
import com.github.asl.binder.BinderRpc
import com.github.asl.binder.BinderServiceDescriptor
import java.util.UUID
import java.util.concurrent.atomic.AtomicReference
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlin.time.TimeSource
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.DisposableHandle
import kotlinx.coroutines.Job
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.selects.select
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Brokerless same-UID cross-process `@BinderService` discovery and publication registry.
 *
 * Registers dynamic `RECEIVER_NOT_EXPORTED` receivers lazily on demand (zero startup overhead in
 * non-participating processes), synchronizes endpoints over foreground intra-app broadcasts and
 * synchronous snapshot callbacks, and validates interface descriptors on invocation.
 */
class BinderDiscovery internal constructor(
    private val transport: DiscoveryTransport,
    selfPid: Int,
    private val selfEpoch: Long,
) {
    private val selfPeer = DiscoveryStore.PeerId(selfPid, selfEpoch)
    private val store = DiscoveryStore(selfPid, selfEpoch)
    private val publishLock = Any()
    private val registrationLock = Any()
    private val queryLock = Any()
    private var publisherRegistration: AutoCloseable? = null
    private var subscriberRegistration: AutoCloseable? = null
    private var inFlightQuery: CompletableDeferred<Unit>? = null

    @Volatile
    private var closed = false

    /**
     * Publishes [impl] under [name] for the lifetime of the returned handle (or [scope]).
     *
     * Registration and outbound `PUBLISHED` broadcast execute synchronously under a dedicated
     * serialization lock so concurrent unpublication can never overtake publication on AMS queues.
     */
    fun <T : Any> publish(
        scope: CoroutineScope,
        service: BinderServiceDescriptor<T>,
        impl: T,
        name: String = service.descriptor,
    ): AutoCloseable {
        require(name.isNotBlank()) { "端点名称不能为空" }
        val job = scope.coroutineContext[Job]
        if (job != null && !job.isActive) return AutoCloseable {}
        val binder = service.asBinder(impl, scope)
        val descriptor = binder.interfaceDescriptor
        require(!descriptor.isNullOrBlank()) { "端点 $name 缺少 Binder 接口描述符" }

        ensurePublisherRegistered()
        val instanceSeq = synchronized(publishLock) {
            check(!closed) { "BinderDiscovery 已关闭" }
            if (job != null && !job.isActive) return AutoCloseable {}
            val seq = store.publishLocal(name, descriptor, binder)
            transport.broadcastPublished(selfPeer, seq, name, descriptor, binder)
            seq
        }

        val state = AtomicReference<Any?>(HANDLE_OPEN)

        fun unpublishOnce() {
            val previous = state.getAndSet(HANDLE_CLOSED)
            if (previous === HANDLE_CLOSED) return
            (previous as? DisposableHandle)?.dispose()
            synchronized(publishLock) {
                val unpublishSeq = store.unpublishLocal(name, instanceSeq) ?: return
                transport.broadcastUnpublished(selfPeer, unpublishSeq, instanceSeq, name)
            }
        }

        if (job != null) {
            val completionHandle = job.invokeOnCompletion { unpublishOnce() }
            if (!state.compareAndSet(HANDLE_OPEN, completionHandle)) {
                completionHandle.dispose()
            }
        }
        return AutoCloseable { unpublishOnce() }
    }

    /**
     * Awaits a live `@BinderService` endpoint published under [name], verifies its remote
     * `interfaceDescriptor`, and returns a typed client proxy (or null if absent/timed out).
     */
    suspend fun <T : Any> await(
        service: BinderServiceDescriptor<T>,
        name: String = service.descriptor,
        timeout: Duration = DEFAULT_WAIT_TIMEOUT,
    ): T? = awaitClient(service, name, timeout, forceRefresh = false)

    /**
     * Awaits a live `@BinderService` endpoint published under [name] and executes [block] with
     * [callTimeout], retrying once if the contributor dies mid-call while a replacement exists.
     */
    suspend fun <T : Any, R> invoke(
        service: BinderServiceDescriptor<T>,
        name: String = service.descriptor,
        waitTimeout: Duration = DEFAULT_WAIT_TIMEOUT,
        callTimeout: Duration = DEFAULT_CALL_TIMEOUT,
        block: suspend (T) -> R,
    ): R {
        require(callTimeout > Duration.ZERO) { "端点调用超时必须大于 0: $callTimeout" }
        var client = await(service, name, waitTimeout)
            ?: error("进程端点 $name 未注册（宿主进程未就绪或页面未打开）")
        val callStarted = TimeSource.Monotonic.markNow()
        repeat(MAX_CALL_ATTEMPTS) { attempt ->
            val remainingCall = callTimeout - callStarted.elapsedNow()
            if (remainingCall <= Duration.ZERO) {
                error("进程端点 $name 调用超时（$callTimeout）")
            }
            try {
                return withTimeout(remainingCall) { block(client) }
            } catch (_: TimeoutCancellationException) {
                currentCoroutineContext().ensureActive()
                error("进程端点 $name 调用超时（$callTimeout）")
            } catch (error: DeadObjectException) {
                if (attempt + 1 < MAX_CALL_ATTEMPTS) {
                    store.evictRemote(name, BinderRpc.binderOf(client))
                    val remainingRetry = callTimeout - callStarted.elapsedNow()
                    if (remainingRetry > Duration.ZERO) {
                        val replacement = awaitClient(
                            service = service,
                            name = name,
                            timeout = remainingRetry,
                            forceRefresh = true,
                        )
                        if (replacement != null) {
                            client = replacement
                            return@repeat
                        }
                    }
                }
                throw IllegalStateException("进程端点 $name 所在进程已退出", error)
            }
        }
        error("进程端点 $name 调用失败")
    }

    internal suspend fun awaitBinder(
        name: String,
        timeout: Duration = Duration.ZERO,
        forceRefresh: Boolean = false,
        waitForBarrier: Boolean = timeout == Duration.ZERO,
    ): IBinder? {
        require(name.isNotBlank()) { "端点名称不能为空" }
        require(!timeout.isNegative()) { "端点等待超时不能为负数: $timeout" }
        if (!forceRefresh) {
            store.latestAlive(name)?.let { return it }
        }
        ensureSubscriberRegistered()
        if (!forceRefresh) {
            store.latestAlive(name)?.let { return it }
        }
        if (timeout == Duration.ZERO && !waitForBarrier) {
            return store.latestAlive(name)
        }
        val barrier = triggerQuery(forceNew = forceRefresh)
        if (timeout == Duration.ZERO) {
            store.latestAlive(name)?.let { return it }
            return awaitImmediateOrBarrier(name, barrier)
        }
        store.latestAlive(name)?.let { return it }
        return withTimeoutOrNull(timeout) { awaitFromRevision(name) }
    }

    internal fun close() {
        synchronized(publishLock) {
            closed = true
        }
        val publisher: AutoCloseable?
        val subscriber: AutoCloseable?
        synchronized(registrationLock) {
            publisher = publisherRegistration
            subscriber = subscriberRegistration
            publisherRegistration = null
            subscriberRegistration = null
        }
        publisher?.close()
        subscriber?.close()
        val pending: CompletableDeferred<Unit>?
        synchronized(queryLock) {
            pending = inFlightQuery
            inFlightQuery = null
        }
        pending?.complete(Unit)
        store.close()
    }

    private suspend fun <T : Any> awaitClient(
        service: BinderServiceDescriptor<T>,
        name: String,
        timeout: Duration,
        forceRefresh: Boolean,
    ): T? {
        require(name.isNotBlank()) { "端点名称不能为空" }
        require(!timeout.isNegative()) { "端点等待超时不能为负数: $timeout" }
        val hasDeadline = timeout > Duration.ZERO
        val started = if (hasDeadline) TimeSource.Monotonic.markNow() else null
        repeat(MAX_CALL_ATTEMPTS) { attempt ->
            val remaining = if (started != null) {
                val left = timeout - started.elapsedNow()
                if (left <= Duration.ZERO) return null
                left
            } else {
                Duration.ZERO
            }
            val binder = awaitBinder(
                name = name,
                timeout = remaining,
                forceRefresh = forceRefresh || attempt > 0,
                waitForBarrier = !hasDeadline,
            ) ?: return null
            val descriptor = try {
                binder.interfaceDescriptor
            } catch (_: DeadObjectException) {
                store.evictRemote(name, binder)
                return@repeat
            } catch (error: RemoteException) {
                throw IllegalStateException("进程端点 $name 所在进程已退出", error)
            }
            check(descriptor == service.descriptor) {
                "端点 $name 接口不匹配: 期望 ${service.descriptor}，实际 $descriptor"
            }
            return service.asClient(binder)
        }
        return null
    }

    private suspend fun awaitImmediateOrBarrier(
        name: String,
        barrier: CompletableDeferred<Unit>,
    ): IBinder? = coroutineScope {
        val found = async(start = CoroutineStart.UNDISPATCHED) { awaitFromRevision(name) }
        try {
            select {
                found.onAwait { it }
                barrier.onAwait { store.latestAlive(name) }
            }
        } finally {
            found.cancel()
        }
    }

    private suspend fun awaitFromRevision(name: String): IBinder? {
        var resolved: IBinder? = null
        store.revision.first {
            if (closed) return@first true
            resolved = store.latestAlive(name)
            resolved != null
        }
        return resolved
    }

    private fun ensurePublisherRegistered() {
        synchronized(registrationLock) {
            check(!closed) { "BinderDiscovery 已关闭" }
            if (publisherRegistration != null) return
            publisherRegistration = transport.registerPublisher(store::snapshotLocal)
        }
    }

    private fun ensureSubscriberRegistered() {
        synchronized(registrationLock) {
            check(!closed) { "BinderDiscovery 已关闭" }
            if (subscriberRegistration != null) return
            subscriberRegistration = transport.registerSubscriber(
                object : DiscoveryTransport.SubscriberListener {
                    override fun onPublished(
                        peer: DiscoveryStore.PeerId,
                        instanceSeq: Long,
                        name: String,
                        descriptor: String,
                        binder: IBinder,
                    ) {
                        store.onRemotePublished(peer, instanceSeq, name, descriptor, binder)
                    }

                    override fun onUnpublished(
                        peer: DiscoveryStore.PeerId,
                        unpublishSeq: Long,
                        instanceSeq: Long,
                        name: String,
                    ) {
                        store.onRemoteUnpublished(peer, unpublishSeq, instanceSeq, name)
                    }
                },
            )
        }
    }

    private fun triggerQuery(forceNew: Boolean): CompletableDeferred<Unit> {
        val barrier: CompletableDeferred<Unit>
        val queryId: Long
        synchronized(queryLock) {
            if (closed) return CompletableDeferred(Unit)
            val existing = inFlightQuery
            if (!forceNew && existing != null && !existing.isCompleted) {
                return existing
            }
            // Parentless barrier so cancelling one waiter never aborts sibling waiters.
            barrier = CompletableDeferred()
            inFlightQuery = barrier
            queryId = store.beginQuery()
        }

        val receiver = object : DiscoveryTransport.SnapshotReceiver {
            override fun onSnapshot(
                peer: DiscoveryStore.PeerId,
                snapshotSeq: Long,
                entries: List<DiscoveryStore.PublishedEntry>,
            ) {
                store.applySnapshot(queryId, peer, snapshotSeq, entries)
            }
        }
        val completeBarrier = {
            synchronized(queryLock) {
                if (inFlightQuery === barrier) inFlightQuery = null
            }
            store.endQuery(queryId)
            barrier.complete(Unit)
            Unit
        }
        var sent = false
        try {
            transport.sendQuery(selfEpoch, receiver, completeBarrier)
            sent = true
        } finally {
            if (!sent) completeBarrier()
        }
        return barrier
    }

    companion object {
        private val DEFAULT_WAIT_TIMEOUT = 3.seconds
        private val DEFAULT_CALL_TIMEOUT = 10.seconds
        private const val MAX_CALL_ATTEMPTS = 2
        private val HANDLE_OPEN = Any()
        private val HANDLE_CLOSED = Any()

        val instance: BinderDiscovery by lazy { create() }

        internal fun createIsolated(): BinderDiscovery = create()

        private fun create(): BinderDiscovery {
            val epoch = nextEpoch()
            return BinderDiscovery(
                transport = AndroidDiscoveryTransport(epoch),
                selfPid = Process.myPid(),
                selfEpoch = epoch,
            )
        }

        private fun nextEpoch(): Long {
            var value: Long
            do {
                value = UUID.randomUUID().mostSignificantBits
            } while (value == 0L)
            return value
        }
    }
}
