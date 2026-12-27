package com.github.asl.binder.discovery

import android.os.Binder
import android.os.DeadObjectException
import android.os.IBinder
import android.os.Parcel
import com.github.asl.binder.BinderProxy
import com.github.asl.binder.BinderServiceDescriptor
import java.io.FileDescriptor
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicInteger
import kotlin.time.Duration
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class BinderDiscoveryTest {
    private interface EchoService {
        suspend fun echo(input: String): String
    }

    private class EchoBinder(val impl: EchoService, private val descriptor: String = DESCRIPTOR) :
        Binder() {
        private val recipients = CopyOnWriteArrayList<IBinder.DeathRecipient>()

        override fun getInterfaceDescriptor(): String = descriptor

        override fun isBinderAlive(): Boolean = true

        override fun pingBinder(): Boolean = true

        override fun queryLocalInterface(descriptor: String) = null

        override fun dump(fd: FileDescriptor, args: Array<out String>?) = Unit

        override fun dumpAsync(fd: FileDescriptor, args: Array<out String>?) = Unit

        override fun transact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean = false

        override fun linkToDeath(recipient: IBinder.DeathRecipient, flags: Int) {
            recipients += recipient
        }

        override fun unlinkToDeath(recipient: IBinder.DeathRecipient, flags: Int): Boolean =
            recipients.remove(recipient)

        companion object {
            const val DESCRIPTOR = "com.example.EchoService"
        }
    }

    private class EchoClientProxy(override val binder: IBinder) :
        EchoService,
        BinderProxy {
        override suspend fun echo(input: String): String {
            val stub = binder as EchoBinder
            return stub.impl.echo(input)
        }
    }

    private object EchoDescriptor : BinderServiceDescriptor<EchoService> {
        override val descriptor: String = EchoBinder.DESCRIPTOR

        override fun asClient(binder: IBinder): EchoService = EchoClientProxy(binder)

        override fun asBinder(impl: EchoService, scope: CoroutineScope): Binder = EchoBinder(impl)
    }

    private class SimulatedBus {
        data class PendingQuery(
            val requesterEpoch: Long,
            val receiver: DiscoveryTransport.SnapshotReceiver,
            val onComplete: () -> Unit,
            val snapshots: List<DiscoveryStore.LocalSnapshot>,
        )

        private val publishers = CopyOnWriteArrayList<() -> DiscoveryStore.LocalSnapshot>()
        private val subscribers = CopyOnWriteArrayList<DiscoveryTransport.SubscriberListener>()
        val publisherRegistrationCount = AtomicInteger(0)
        val subscriberRegistrationCount = AtomicInteger(0)
        val queryCount = AtomicInteger(0)

        @Volatile
        var holdQueries = false

        @Volatile
        var dropPushBroadcasts = false
        val heldQueries = CopyOnWriteArrayList<PendingQuery>()

        fun transportFor(epoch: Long): DiscoveryTransport = object : DiscoveryTransport {
            override fun registerPublisher(
                onQuery: () -> DiscoveryStore.LocalSnapshot,
            ): AutoCloseable {
                publisherRegistrationCount.incrementAndGet()
                publishers += onQuery
                return AutoCloseable { publishers -= onQuery }
            }

            override fun registerSubscriber(
                listener: DiscoveryTransport.SubscriberListener,
            ): AutoCloseable {
                subscriberRegistrationCount.incrementAndGet()
                subscribers += listener
                return AutoCloseable { subscribers -= listener }
            }

            override fun broadcastPublished(
                peer: DiscoveryStore.PeerId,
                instanceSeq: Long,
                name: String,
                descriptor: String,
                binder: IBinder,
            ) {
                if (dropPushBroadcasts) return
                for (sub in subscribers) {
                    sub.onPublished(peer, instanceSeq, name, descriptor, binder)
                }
            }

            override fun broadcastUnpublished(
                peer: DiscoveryStore.PeerId,
                unpublishSeq: Long,
                instanceSeq: Long,
                name: String,
            ) {
                if (dropPushBroadcasts) return
                for (sub in subscribers) {
                    sub.onUnpublished(peer, unpublishSeq, instanceSeq, name)
                }
            }

            override fun sendQuery(
                requesterEpoch: Long,
                receiver: DiscoveryTransport.SnapshotReceiver,
                onComplete: () -> Unit,
            ) {
                queryCount.incrementAndGet()
                val snapshots = publishers.map { it() }.filter {
                    it.ownerEpoch != epoch && it.snapshotSeq > 0L
                }
                if (holdQueries) {
                    heldQueries += PendingQuery(requesterEpoch, receiver, onComplete, snapshots)
                    return
                }
                for (snap in snapshots) {
                    receiver.onSnapshot(
                        DiscoveryStore.PeerId(snap.ownerPid, snap.ownerEpoch),
                        snap.snapshotSeq,
                        snap.entries,
                    )
                }
                onComplete()
            }
        }

        fun deliverHeldQueries() {
            val batch = heldQueries.toList()
            heldQueries.clear()
            for (query in batch) {
                for (snap in query.snapshots) {
                    query.receiver.onSnapshot(
                        DiscoveryStore.PeerId(snap.ownerPid, snap.ownerEpoch),
                        snap.snapshotSeq,
                        snap.entries,
                    )
                }
                query.onComplete()
            }
        }
    }

    @Test
    fun lazyRegistrationColdQueryPushSyncAndScopeCancellation() = runBlocking {
        val bus = SimulatedBus()
        val idlePeer = BinderDiscovery(bus.transportFor(1L), selfPid = 10, selfEpoch = 1L)
        val publisher = BinderDiscovery(bus.transportFor(2L), selfPid = 20, selfEpoch = 2L)
        val consumer = BinderDiscovery(bus.transportFor(3L), selfPid = 30, selfEpoch = 3L)

        // Idle peer registers zero receivers.
        assertEquals(0, bus.publisherRegistrationCount.get())
        assertEquals(0, bus.subscriberRegistrationCount.get())

        val pubScope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        try {
            val handle = publisher.publish(
                scope = pubScope,
                service = EchoDescriptor,
                impl = object : EchoService {
                    override suspend fun echo(input: String): String = "pub1:$input"
                },
            )
            assertEquals(1, bus.publisherRegistrationCount.get())
            assertEquals(0, bus.subscriberRegistrationCount.get())

            // Cold consumer discovers already-published endpoint via ACTION_QUERY snapshot.
            assertEquals("pub1:hi", consumer.invoke(EchoDescriptor) { it.echo("hi") })
            assertEquals(1, bus.subscriberRegistrationCount.get())
            assertEquals(1, bus.queryCount.get())

            // Cached lookup hits memory with zero extra broadcast queries.
            assertEquals("pub1:again", consumer.invoke(EchoDescriptor) { it.echo("again") })
            assertEquals(1, bus.queryCount.get())

            // Scope cancellation automatically unpublishes across peers.
            pubScope.cancel()
            assertNull(consumer.await(EchoDescriptor, timeout = Duration.ZERO))
            handle.close()
        } finally {
            pubScope.cancel()
            idlePeer.close()
            publisher.close()
            consumer.close()
        }
    }

    @Test
    fun singleFlightQueryCancelsIndependentlyAndHonorsShortTimeoutWithFrozenPeer() = runBlocking {
        val bus = SimulatedBus().apply { holdQueries = true }
        val publisher = BinderDiscovery(bus.transportFor(1L), selfPid = 10, selfEpoch = 1L)
        val consumer = BinderDiscovery(bus.transportFor(2L), selfPid = 20, selfEpoch = 2L)
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        try {
            // Two concurrent waiters coalesce into a single query; cancelling the first must not
            // break the second waiter when a snapshot later arrives.
            val first = async { consumer.await(EchoDescriptor, timeout = 30.milliseconds) }
            val second = async { consumer.await(EchoDescriptor, timeout = 2.seconds) }
            delay(10.milliseconds)
            assertEquals(1, bus.queryCount.get())

            // First waiter times out promptly despite held/frozen query barrier.
            assertNull(first.await())

            val handle = publisher.publish(
                scope = scope,
                service = EchoDescriptor,
                impl = object : EchoService {
                    override suspend fun echo(input: String): String = "live:$input"
                },
            )
            val resolved = second.await()
            assertEquals("live:ok", resolved?.echo("ok"))

            // Release held stale query after publish; must not corrupt live state.
            bus.deliverHeldQueries()
            assertEquals("live:after", consumer.invoke(EchoDescriptor) { it.echo("after") })
            handle.close()
        } finally {
            scope.cancel()
            publisher.close()
            consumer.close()
        }
    }

    @Test
    fun invokeRetriesOnceOnDeadObjectWithFreshPeerReplacement() = runBlocking {
        val bus = SimulatedBus()
        val publisherA = BinderDiscovery(bus.transportFor(1L), selfPid = 10, selfEpoch = 1L)
        val publisherB = BinderDiscovery(bus.transportFor(2L), selfPid = 20, selfEpoch = 2L)
        val consumer = BinderDiscovery(bus.transportFor(3L), selfPid = 30, selfEpoch = 3L)
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        try {
            var dieOnCall = true
            val dyingHandle = publisherA.publish(
                scope = scope,
                service = EchoDescriptor,
                impl = object : EchoService {
                    override suspend fun echo(input: String): String {
                        if (dieOnCall) throw DeadObjectException()
                        return "a:$input"
                    }
                },
            )
            // Warm cache with publisherA, then publish publisherB without notifying consumer yet
            // (simulating a dropped push broadcast so retry must force a fresh peer query).
            assertEquals(
                "a:warm",
                run {
                    dieOnCall = false
                    consumer.invoke(EchoDescriptor) { it.echo("warm") }
                },
            )

            dieOnCall = true
            bus.dropPushBroadcasts = true
            val replacementScope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
            val replacementHandle = publisherB.publish(
                scope = replacementScope,
                service = EchoDescriptor,
                impl = object : EchoService {
                    override suspend fun echo(input: String): String = "b:$input"
                },
            )
            // Unpublish publisherA silently while consumer still holds its cached proxy;
            // invoke() must catch DeadObjectException, evict A, force a fresh query, and hit B.
            dyingHandle.close()
            val queriesBeforeRetry = bus.queryCount.get()
            assertEquals("b:retry", consumer.invoke(EchoDescriptor) { it.echo("retry") })
            assertTrue(bus.queryCount.get() > queriesBeforeRetry)
            bus.dropPushBroadcasts = false

            replacementHandle.close()
            replacementScope.cancel()
            val error = runCatching {
                consumer.invoke(
                    EchoDescriptor,
                    waitTimeout = Duration.ZERO,
                ) { it.echo("missing") }
            }.exceptionOrNull()
            assertTrue(error is IllegalStateException)
            assertThrows(IllegalArgumentException::class.java) {
                runBlocking {
                    consumer.invoke(EchoDescriptor, callTimeout = Duration.ZERO) { it.echo("x") }
                }
            }
            Unit
        } finally {
            scope.cancel()
            publisherA.close()
            publisherB.close()
            consumer.close()
        }
    }

    @Test
    fun deadBinderRetryDoesNotTriggerNewBarrierAfterDeadlineExpires() = runBlocking {
        val bus = SimulatedBus().apply { dropPushBroadcasts = true }
        val consumer = BinderDiscovery(bus.transportFor(2L), selfPid = 20, selfEpoch = 2L)
        try {
            // Calling awaitBinder with explicit waitForBarrier = false and ZERO timeout must not
            // emit a fresh broadcast query.
            val before = bus.queryCount.get()
            assertNull(
                consumer.awaitBinder(
                    name = EchoBinder.DESCRIPTOR,
                    timeout = Duration.ZERO,
                    forceRefresh = true,
                    waitForBarrier = false,
                ),
            )
            assertEquals(before, bus.queryCount.get())

            // Closing BinderDiscovery prevents subsequent publish() under publishLock.
            consumer.close()
            assertThrows(IllegalStateException::class.java) {
                consumer.publish(
                    scope = CoroutineScope(SupervisorJob() + Dispatchers.Default),
                    service = EchoDescriptor,
                    impl = object : EchoService {
                        override suspend fun echo(input: String): String = input
                    },
                )
            }
            Unit
        } finally {
            consumer.close()
        }
    }
}
