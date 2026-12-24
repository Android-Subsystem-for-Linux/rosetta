package com.github.asl.foundation.os

import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class AndroidCaCertStoreTest {
    @Test
    fun pemBundleFormatsBoundariesDedupsSortsAndRejectsEmpty() {
        val der47 = ByteArray(47) { (it + 1).toByte() }
        val der48 = ByteArray(48) { (it + 33).toByte() }
        val der49 = ByteArray(49) { (it + 65).toByte() }

        val first = AndroidCaCertStore.encodePemBundle(
            listOf(der49, der47, der48, der47.copyOf(), ByteArray(0)),
        )
        val second = AndroidCaCertStore.encodePemBundle(listOf(der48, der49, der47))
        assertArrayEquals(first, second)

        val pem = first.toString(Charsets.US_ASCII)
        assertFalse("PEM must use LF only", pem.contains('\r'))
        assertTrue(pem.endsWith("-----END CERTIFICATE-----\n"))

        // 48-byte DER = exact 64 base64 chars on 1 line with no trailing blank line.
        val lines48 = AndroidCaCertStore.encodePemBundle(listOf(der48))
            .toString(Charsets.US_ASCII)
            .split('\n')
        assertEquals(4, lines48.size)
        assertEquals("-----BEGIN CERTIFICATE-----", lines48[0])
        assertEquals(64, lines48[1].length)
        assertEquals("-----END CERTIFICATE-----", lines48[2])

        // 49-byte DER wraps onto a 2nd line of 4 chars.
        val lines49 = AndroidCaCertStore.encodePemBundle(listOf(der49))
            .toString(Charsets.US_ASCII)
            .split('\n')
        assertEquals(5, lines49.size)
        assertEquals(64, lines49[1].length)
        assertEquals(4, lines49[2].length)

        assertThrows(IllegalStateException::class.java) {
            AndroidCaCertStore.encodePemBundle(emptyList())
        }
    }

    @Test
    fun openRegistersBeforeLoadAndUnregistersOnFailureOrCancellation() {
        for (failure in listOf(
            IllegalStateException("keystore unavailable"),
            CancellationException("aborted"),
        )) {
            val events = CopyOnWriteArrayList<String>()
            val store = AndroidCaCertStore(
                certLoader = {
                    events.add("load")
                    throw failure
                },
                registrar = { _ ->
                    events.add("register")
                    AutoCloseable { events.add("unregister") }
                },
            )
            assertThrows(failure.javaClass) { runBlocking { store.open() } }
            assertEquals(listOf("register", "load", "unregister"), events)
        }
    }

    @Test
    fun sessionDeliversWindowUpdateCoalescesDedupesAndRetainsOldOnFailure() = runBlocking {
        val certA = ByteArray(48) { 0x11 }
        val certB = ByteArray(48) { 0x22 }
        val certC = ByteArray(48) { 0x33 }
        val reloadDone = Channel<Unit>(Channel.UNLIMITED)
        val currentCerts = AtomicReference<() -> List<ByteArray>> { listOf(certA) }
        val triggerRef = AtomicReference<(() -> Unit)?>(null)
        val unregistered = AtomicInteger(0)
        val loadCount = AtomicInteger(0)

        val store = AndroidCaCertStore(
            certLoader = {
                val n = loadCount.incrementAndGet()
                try {
                    if (n == 1) {
                        val snapshot = currentCerts.get().invoke()
                        currentCerts.set { listOf(certA, certB) }
                        triggerRef.get()?.invoke()
                        snapshot
                    } else {
                        currentCerts.get().invoke()
                    }
                } finally {
                    if (n > 1) reloadDone.trySend(Unit)
                }
            },
            registrar = { onChanged ->
                triggerRef.set(onChanged)
                AutoCloseable { unregistered.incrementAndGet() }
            },
        )

        val delivered = Channel<ByteArray>(Channel.UNLIMITED)
        val failedDelivery = Channel<Unit>(Channel.UNLIMITED)
        val failNextDelivery = AtomicInteger(0)

        val session = store.open()
        assertArrayEquals(AndroidCaCertStore.encodePemBundle(listOf(certA)), session.initialPem)

        session.use { s ->
            s.startObserving(this) { pem ->
                if (failNextDelivery.getAndSet(0) > 0) {
                    failedDelivery.trySend(Unit)
                    throw IllegalStateException("transient delivery failure")
                }
                delivered.trySend(pem)
            }

            // Broadcast buffered during open() delivers certA+certB immediately.
            withTimeout(5.seconds) { reloadDone.receive() }
            assertArrayEquals(
                AndroidCaCertStore.encodePemBundle(listOf(certA, certB)),
                withTimeout(5.seconds) { delivered.receive() },
            )

            // Same-content signal and reload error are ignored without emitting.
            triggerRef.get()!!.invoke()
            withTimeout(5.seconds) { reloadDone.receive() }
            currentCerts.set { throw IllegalStateException("transient read error") }
            triggerRef.get()!!.invoke()
            withTimeout(5.seconds) { reloadDone.receive() }
            delay(50.milliseconds)
            assertNull(delivered.tryReceive().getOrNull())

            // Delivery failure does not advance lastPublishedSha256; burst retry succeeds.
            failNextDelivery.set(1)
            currentCerts.set { listOf(certC) }
            triggerRef.get()!!.invoke()
            withTimeout(5.seconds) { reloadDone.receive() }
            withTimeout(5.seconds) { failedDelivery.receive() }

            repeat(10) { triggerRef.get()!!.invoke() }
            assertArrayEquals(
                AndroidCaCertStore.encodePemBundle(listOf(certC)),
                withTimeout(5.seconds) { delivered.receive() },
            )
        }

        session.close()
        assertEquals(1, unregistered.get())
    }
}
