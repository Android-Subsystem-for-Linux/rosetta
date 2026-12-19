package com.github.asl.sys.bluetooth

import com.github.asl.sys.bluetooth.bindings.NativeGattDatabase
import com.github.asl.sys.bluetooth.bindings.NativeGattServerRequest
import com.github.asl.sys.bluetooth.bindings.NativeGattService
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class GattPeripheralManagerTest {
    private data class RecordedResponse(
        val remoteAddress: String,
        val requestId: Int,
        val status: Int,
        val offset: Int,
        val value: String?,
    )

    private data class RecordedNotify(
        val remoteAddress: String?,
        val valueHandle: Int,
        val indication: Boolean,
        val value: String,
    )

    private class FakeServerHandle : GattPeripheralManager.ServerHandle {
        val syncedDatabases = mutableListOf<NativeGattDatabase>()
        val responses = mutableListOf<RecordedResponse>()
        val notifications = mutableListOf<RecordedNotify>()
        var closed = false

        override fun syncServices(database: NativeGattDatabase): Boolean {
            syncedDatabases.add(database)
            return true
        }

        override fun sendResponse(
            remoteAddress: String,
            requestId: Int,
            status: Int,
            offset: Int,
            value: ByteArray?,
        ) {
            responses.add(
                RecordedResponse(
                    remoteAddress = remoteAddress,
                    requestId = requestId,
                    status = status,
                    offset = offset,
                    value = value?.decodeToString(),
                ),
            )
        }

        override fun notifyCharacteristic(
            remoteAddress: String?,
            valueHandle: Int,
            indication: Boolean,
            value: ByteArray,
        ) {
            notifications.add(
                RecordedNotify(
                    remoteAddress = remoteAddress,
                    valueHandle = valueHandle,
                    indication = indication,
                    value = value.decodeToString(),
                ),
            )
        }

        override fun close() {
            closed = true
        }
    }

    private class FakeBackend : GattPeripheralManager.Backend {
        val opened = mutableListOf<FakeServerHandle>()
        var lastCallbacks: GattPeripheralManager.ServerCallbacks? = null

        override fun openServer(
            callbacks: GattPeripheralManager.ServerCallbacks,
        ): GattPeripheralManager.ServerHandle {
            lastCallbacks = callbacks
            return FakeServerHandle().also { opened.add(it) }
        }
    }

    private fun sampleDatabase(uuid: String): NativeGattDatabase = NativeGattDatabase(
        listOf(
            NativeGattService(
                startHandle = 1u,
                endHandle = 4u,
                uuid = uuid,
                primary = true,
                instanceId = 0u,
                characteristics = emptyList(),
            ),
        ),
    )

    @Test
    fun allowsOwnerResyncAndRejectsConflictingSessionSync() {
        val backend = FakeBackend()
        val manager = GattPeripheralManager(
            backend = backend,
            onCentralConnection = { _, _, _, _ -> },
            onServerRequest = { _, _ -> },
        )

        manager.syncGattServer(
            "container-a",
            sampleDatabase("0000180d-0000-1000-8000-00805f9b34fb"),
        )
        manager.syncGattServer(
            "container-a",
            sampleDatabase("0000180f-0000-1000-8000-00805f9b34fb"),
        )
        assertEquals(1, backend.opened.size)
        assertEquals(2, backend.opened[0].syncedDatabases.size)

        try {
            manager.syncGattServer(
                "container-b",
                sampleDatabase("00001810-0000-1000-8000-00805f9b34fb"),
            )
            fail("Expected conflict error for second session")
        } catch (error: IllegalStateException) {
            val msg = error.message.orEmpty()
            assertTrue("conflict message should name owner: $msg", msg.contains("container-a"))
            assertTrue("conflict message should name requester: $msg", msg.contains("container-b"))
        }
        assertEquals(1, backend.opened.size)
        assertEquals(2, backend.opened[0].syncedDatabases.size)
    }

    @Test
    fun isolatesRepliesAndNotificationsToOwnerOnly() {
        val backend = FakeBackend()
        val requests = mutableListOf<Pair<String, NativeGattServerRequest>>()
        val manager = GattPeripheralManager(
            backend = backend,
            onCentralConnection = { _, _, _, _ -> },
            onServerRequest = { sid, req -> requests.add(sid to req) },
        )

        manager.syncGattServer(
            "container-a",
            sampleDatabase("0000180d-0000-1000-8000-00805f9b34fb"),
        )
        val callbacks = backend.lastCallbacks
        assertNotNull(callbacks)
        callbacks?.onReadRequest(
            address = "AA:BB:CC:DD:EE:FF",
            addressType = AdapterMonitor.ADDR_TYPE_LE_RANDOM,
            requestId = 42,
            offset = 0,
            handle = 0x0003,
        )
        assertEquals(1, requests.size)
        assertEquals("container-a", requests[0].first)
        assertEquals(42u, requests[0].second.requestId)

        // Non-owner reply & notify must be silently ignored.
        manager.handleReply("container-b", 42, 0, "hijack".encodeToByteArray())
        manager.handleNotify(
            "container-b",
            "aa:bb:cc:dd:ee:ff",
            3,
            "hijack".encodeToByteArray(),
            false,
        )
        assertTrue(backend.opened[0].responses.isEmpty())
        assertTrue(backend.opened[0].notifications.isEmpty())

        // Legitimate owner reply & notify succeed.
        manager.handleReply("container-a", 42, 0, "ok".encodeToByteArray())
        manager.handleNotify(
            "container-a",
            "aa:bb:cc:dd:ee:ff",
            3,
            "ping".encodeToByteArray(),
            true,
        )
        assertEquals(1, backend.opened[0].responses.size)
        assertEquals("ok", backend.opened[0].responses[0].value)
        assertEquals(1, backend.opened[0].notifications.size)
        assertEquals("AA:BB:CC:DD:EE:FF", backend.opened[0].notifications[0].remoteAddress)
        assertEquals("ping", backend.opened[0].notifications[0].value)
    }

    @Test
    fun releaseSessionClosesHandleAndAllowsSecondContainerTakeover() {
        val backend = FakeBackend()
        val connections = mutableListOf<Pair<String, Boolean>>()
        val requests = mutableListOf<Pair<String, NativeGattServerRequest>>()
        val manager = GattPeripheralManager(
            backend = backend,
            onCentralConnection = { sid, _, _, connected -> connections.add(sid to connected) },
            onServerRequest = { sid, req -> requests.add(sid to req) },
        )

        manager.syncGattServer(
            "container-a",
            sampleDatabase("0000180d-0000-1000-8000-00805f9b34fb"),
        )
        // Releasing an unrelated session must not close container-a's server.
        manager.releaseSession("container-b")
        assertFalse(backend.opened[0].closed)

        // Releasing container-a closes the handle and allows container-b takeover.
        manager.releaseSession("container-a")
        assertTrue(backend.opened[0].closed)

        manager.syncGattServer(
            "container-b",
            sampleDatabase("0000180f-0000-1000-8000-00805f9b34fb"),
        )
        assertEquals(2, backend.opened.size)

        backend.lastCallbacks?.onCentralConnectionChanged(
            address = "11:22:33:44:55:66",
            addressType = AdapterMonitor.ADDR_TYPE_LE_PUBLIC,
            connected = true,
        )
        backend.lastCallbacks?.onReadRequest(
            address = "11:22:33:44:55:66",
            addressType = AdapterMonitor.ADDR_TYPE_LE_PUBLIC,
            requestId = 7,
            offset = 0,
            handle = 0x0005,
        )
        assertEquals(listOf("container-b" to true), connections)
        assertEquals(1, requests.size)
        assertEquals("container-b", requests[0].first)
        assertEquals(7u, requests[0].second.requestId)
    }
}
