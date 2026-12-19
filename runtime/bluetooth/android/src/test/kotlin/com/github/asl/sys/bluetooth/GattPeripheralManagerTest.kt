package com.github.asl.sys.bluetooth

import com.github.asl.proto.bluetooth.AddressType
import com.github.asl.proto.bluetooth.GattDatabase
import com.github.asl.proto.bluetooth.GattServerNotify
import com.github.asl.proto.bluetooth.GattServerReply
import com.github.asl.proto.bluetooth.GattServerRequest
import com.github.asl.proto.bluetooth.GattServerResponse
import com.github.asl.proto.bluetooth.GattServiceInfo
import com.github.asl.proto.bluetooth.HostEvent
import com.github.asl.proto.bluetooth.SessionRef
import com.google.protobuf.ByteString
import io.grpc.Status
import io.grpc.StatusException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.collect
import kotlinx.coroutines.flow.consumeAsFlow
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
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
        val syncedDatabases = mutableListOf<GattDatabase>()
        val responses = mutableListOf<RecordedResponse>()
        val notifications = mutableListOf<RecordedNotify>()
        var closed = false

        override fun syncServices(database: GattDatabase): Boolean {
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

    private fun sampleDatabase(uuid: String): GattDatabase = GattDatabase.newBuilder()
        .addServices(
            GattServiceInfo.newBuilder()
                .setStartHandle(1)
                .setEndHandle(4)
                .setUuid(uuid)
                .setPrimary(true),
        )
        .build()

    private fun registerMsg(sessionId: String): GattServerResponse = GattServerResponse.newBuilder()
        .setRegister(SessionRef.newBuilder().setSessionId(sessionId))
        .build()

    private fun assertStatusCode(expected: Status.Code, block: () -> Unit): StatusException {
        try {
            block()
        } catch (error: StatusException) {
            assertEquals(expected, error.status.code)
            return error
        }
        fail("Expected StatusException($expected)")
        throw AssertionError("unreachable")
    }

    @Test
    fun allowsOwnerResyncAndRejectsConflictingSessionSync() {
        val backend = FakeBackend()
        val manager = GattPeripheralManager(backend) { _, _ -> }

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

        val conflict = assertStatusCode(Status.Code.FAILED_PRECONDITION) {
            manager.syncGattServer(
                "container-b",
                sampleDatabase("00001810-0000-1000-8000-00805f9b34fb"),
            )
        }
        val desc = conflict.status.description.orEmpty()
        assertTrue("conflict description should name owner: $desc", desc.contains("container-a"))
        assertTrue(
            "conflict description should name requester: $desc",
            desc.contains("container-b"),
        )
        assertEquals(1, backend.opened.size)
        assertEquals(2, backend.opened[0].syncedDatabases.size)
    }

    @Test
    fun rejectsUnregisteredAndHijackedEventStreams() = runTest {
        val backend = FakeBackend()
        val manager = GattPeripheralManager(backend) { _, _ -> }

        // No owner yet: REGISTER must be rejected.
        try {
            manager.serverEvents(flowOf(registerMsg("container-a"))).collect()
            fail("Expected PERMISSION_DENIED when no owner exists")
        } catch (error: StatusException) {
            assertEquals(Status.Code.PERMISSION_DENIED, error.status.code)
        }

        // Non-REGISTER first message must be rejected with FAILED_PRECONDITION.
        manager.syncGattServer(
            "container-a",
            sampleDatabase("0000180d-0000-1000-8000-00805f9b34fb"),
        )
        val strayNotify = GattServerResponse.newBuilder()
            .setNotify(
                GattServerNotify.newBuilder()
                    .setValueHandle(3)
                    .setValue(ByteString.copyFromUtf8("bad")),
            )
            .build()
        try {
            manager.serverEvents(flowOf(strayNotify)).collect()
            fail("Expected FAILED_PRECONDITION for non-REGISTER first message")
        } catch (error: StatusException) {
            assertEquals(Status.Code.FAILED_PRECONDITION, error.status.code)
        }

        // Start legitimate owner event stream.
        val ownerInput = Channel<GattServerResponse>(Channel.UNLIMITED)
        val receivedByOwner = CompletableDeferred<GattServerRequest>()
        val ownerStream = launch {
            manager.serverEvents(ownerInput.consumeAsFlow()).collect { req ->
                if (!receivedByOwner.isCompleted) {
                    assertTrue(receivedByOwner.complete(req))
                }
            }
        }
        ownerInput.send(registerMsg("container-a"))
        testScheduler.runCurrent()

        // Second container attempting to open serverEvents must be rejected without stealing stream.
        try {
            manager.serverEvents(flowOf(registerMsg("container-b"))).collect()
            fail("Expected PERMISSION_DENIED for non-owner serverEvents")
        } catch (error: StatusException) {
            assertEquals(Status.Code.PERMISSION_DENIED, error.status.code)
            assertTrue(error.status.description.orEmpty().contains("container-a"))
            assertTrue(error.status.description.orEmpty().contains("container-b"))
        }

        // Central read request still delivers to container-a, and container-a's reply + notify work.
        val callbacks = backend.lastCallbacks
        assertNotNull(callbacks)
        callbacks?.onReadRequest(
            address = "AA:BB:CC:DD:EE:FF",
            addressType = AddressType.ADDRESS_TYPE_LE_RANDOM,
            requestId = 42,
            offset = 0,
            handle = 0x0003,
        )
        val req = receivedByOwner.await()
        assertEquals(42, req.requestId)
        assertEquals(0x0003, req.handle)

        ownerInput.send(
            GattServerResponse.newBuilder()
                .setReply(
                    GattServerReply.newBuilder()
                        .setRequestId(42)
                        .setAttStatus(0)
                        .setValue(ByteString.copyFromUtf8("ok")),
                )
                .build(),
        )
        ownerInput.send(
            GattServerResponse.newBuilder()
                .setNotify(
                    GattServerNotify.newBuilder()
                        .setRemoteAddress("aa:bb:cc:dd:ee:ff")
                        .setValueHandle(0x0003)
                        .setValue(ByteString.copyFromUtf8("ping"))
                        .setIndication(true),
                )
                .build(),
        )
        assertTrue(ownerInput.close())
        ownerStream.join()

        val handle = backend.opened[0]
        assertEquals(1, handle.responses.size)
        assertEquals("ok", handle.responses[0].value)
        assertEquals(1, handle.notifications.size)
        assertEquals("AA:BB:CC:DD:EE:FF", handle.notifications[0].remoteAddress)
        assertEquals("ping", handle.notifications[0].value)
    }

    @Test
    fun releaseSessionClosesOldEventStreamAndAllowsSecondContainerTakeover() = runTest {
        val backend = FakeBackend()
        val sessionEvents = mutableListOf<Pair<String, HostEvent>>()
        val manager = GattPeripheralManager(backend) { sid, ev -> sessionEvents.add(sid to ev) }

        manager.syncGattServer(
            "container-a",
            sampleDatabase("0000180d-0000-1000-8000-00805f9b34fb"),
        )

        // Keep container-a's response channel open to verify releaseSession still closes its flow.
        val ownerAInput = Channel<GattServerResponse>(Channel.UNLIMITED)
        val ownerAStream = launch {
            manager.serverEvents(ownerAInput.consumeAsFlow()).collect()
        }
        ownerAInput.send(registerMsg("container-a"))
        testScheduler.runCurrent()

        // Releasing an unrelated session must not affect container-a.
        manager.releaseSession("container-b")
        assertTrue(!backend.opened[0].closed)
        assertTrue(ownerAStream.isActive)

        // Releasing container-a closes backend and terminates container-a's open event stream.
        manager.releaseSession("container-a")
        ownerAStream.join()
        assertTrue(backend.opened[0].closed)

        // Container-b can now sync and receive central callbacks cleanly.
        manager.syncGattServer(
            "container-b",
            sampleDatabase("0000180f-0000-1000-8000-00805f9b34fb"),
        )
        assertEquals(2, backend.opened.size)

        val ownerBInput = Channel<GattServerResponse>(Channel.UNLIMITED)
        val receivedByB = CompletableDeferred<GattServerRequest>()
        val ownerBStream = launch {
            manager.serverEvents(ownerBInput.consumeAsFlow()).collect { req ->
                if (!receivedByB.isCompleted) {
                    assertTrue(receivedByB.complete(req))
                }
            }
        }
        ownerBInput.send(registerMsg("container-b"))
        testScheduler.runCurrent()

        backend.lastCallbacks?.onCentralConnectionChanged(
            address = "11:22:33:44:55:66",
            addressType = AddressType.ADDRESS_TYPE_LE_PUBLIC,
            connected = true,
        )
        backend.lastCallbacks?.onReadRequest(
            address = "11:22:33:44:55:66",
            addressType = AddressType.ADDRESS_TYPE_LE_PUBLIC,
            requestId = 7,
            offset = 0,
            handle = 0x0005,
        )
        val reqB = receivedByB.await()
        assertEquals(7, reqB.requestId)
        assertEquals(1, sessionEvents.size)
        assertEquals("container-b", sessionEvents[0].first)
        assertTrue(sessionEvents[0].second.hasPeripheralConnected())

        assertTrue(ownerBInput.close())
        ownerBStream.join()
    }
}
