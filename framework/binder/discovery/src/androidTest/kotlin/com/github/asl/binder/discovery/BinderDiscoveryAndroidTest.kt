package com.github.asl.binder.discovery

import android.os.Binder
import android.os.IBinder
import com.github.asl.binder.BinderServiceDescriptor
import java.util.UUID
import java.util.concurrent.atomic.AtomicInteger
import kotlin.time.Duration
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test

/**
 * Exercises the real Android AMS broadcast transport (`sendBroadcast` / `sendOrderedBroadcast` /
 * `goAsync` / [DiscoverySnapshotSinkBinder]) and KSP-generated `PingServiceBinder` end to end
 * using isolated peer instances.
 */
class BinderDiscoveryAndroidTest {
    @Test
    fun realAndroidBroadcastTransportCoversColdQueryPushAndRecreationOrder() =
        runBlocking(Dispatchers.IO) {
            val publisher = BinderDiscovery.createIsolated()
            val subscriber = BinderDiscovery.createIsolated()
            val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
            val endpointName = "test.discovery.${UUID.randomUUID()}"
            val secondCalls = AtomicInteger(0)
            try {
                assertNull(
                    subscriber.await(
                        PingServiceBinder,
                        name = endpointName,
                        timeout = Duration.ZERO,
                    ),
                )

                // Publish before subscriber warms up, then discover via real ACTION_QUERY snapshot.
                val firstHandle = publisher.publish(
                    scope = scope,
                    service = PingServiceBinder,
                    impl = object : PingService {
                        override fun ping(value: String): String = "first:$value"
                    },
                    name = endpointName,
                )
                assertEquals(
                    "first:cold",
                    subscriber.invoke(
                        PingServiceBinder,
                        name = endpointName,
                        waitTimeout = 5.seconds,
                    ) { it.ping("cold") },
                )

                // Incompatible descriptor under same endpoint name is rejected locally.
                val wrongDescriptor = object : BinderServiceDescriptor<PingService> {
                    override val descriptor: String = "com.example.Other"

                    override fun asClient(binder: IBinder): PingService = error("unused")

                    override fun asBinder(impl: PingService, scope: CoroutineScope): Binder =
                        Binder(descriptor)
                }
                assertThrows(IllegalArgumentException::class.java) {
                    publisher.publish(
                        scope = scope,
                        service = wrongDescriptor,
                        impl = object : PingService {
                            override fun ping(value: String): String = value
                        },
                        name = endpointName,
                    )
                }

                // Activity recreation overlap: replacement publishes before original closes.
                val secondHandle = publisher.publish(
                    scope = scope,
                    service = PingServiceBinder,
                    impl = object : PingService {
                        override fun ping(value: String): String {
                            secondCalls.incrementAndGet()
                            return "second:$value"
                        }
                    },
                    name = endpointName,
                )
                withTimeout(10.seconds) {
                    while (secondCalls.get() == 0) {
                        subscriber.invoke(
                            PingServiceBinder,
                            name = endpointName,
                            waitTimeout = 5.seconds,
                        ) { it.ping("overlap") }
                        if (secondCalls.get() == 0) delay(20.milliseconds)
                    }
                }
                firstHandle.close()
                firstHandle.close()

                val reply = subscriber.invoke(
                    PingServiceBinder,
                    name = endpointName,
                    waitTimeout = 5.seconds,
                ) { it.ping("recreated") }
                assertEquals("second:recreated", reply)
                assertEquals(2, secondCalls.get())

                secondHandle.close()
                withTimeout(10.seconds) {
                    while (subscriber.await(
                            PingServiceBinder,
                            name = endpointName,
                            timeout = Duration.ZERO,
                        ) != null
                    ) {
                        delay(20.milliseconds)
                    }
                }
                // After unpublish, a fresh cold peer sees null via real ACTION_QUERY barrier.
                val freshPeer = BinderDiscovery.createIsolated()
                try {
                    assertNull(
                        freshPeer.await(
                            PingServiceBinder,
                            name = endpointName,
                            timeout = Duration.ZERO,
                        ),
                    )
                } finally {
                    freshPeer.close()
                }
            } finally {
                scope.cancel()
                publisher.close()
                subscriber.close()
            }
        }
}
