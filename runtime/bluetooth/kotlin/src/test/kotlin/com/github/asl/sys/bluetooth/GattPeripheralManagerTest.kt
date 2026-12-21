package com.github.asl.sys.bluetooth

import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothGattCharacteristic
import android.bluetooth.BluetoothGattDescriptor
import com.github.asl.sys.bluetooth.bindings.NativeAdvertiseData
import com.github.asl.sys.bluetooth.bindings.NativeGattDatabase
import com.github.asl.sys.bluetooth.bindings.NativeGattServerRequest
import com.github.asl.sys.bluetooth.bindings.NativeGattService
import java.util.UUID
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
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

    @Test
    fun translatesBluezPermissionsBitByBitToAndroidPermissions() {
        // Discovered characteristics (bluezPermissions == 0) derive permissions from properties.
        assertEquals(
            BluetoothGattCharacteristic.PERMISSION_READ,
            AndroidGattServerBackend.deriveCharPermissions(
                properties = BluetoothGattCharacteristic.PROPERTY_READ,
                bluezPermissions = 0,
            ),
        )
        assertEquals(
            BluetoothGattCharacteristic.PERMISSION_WRITE,
            AndroidGattServerBackend.deriveCharPermissions(
                properties = BluetoothGattCharacteristic.PROPERTY_WRITE,
                bluezPermissions = 0,
            ),
        )
        assertEquals(
            0,
            AndroidGattServerBackend.deriveCharPermissions(
                properties = BluetoothGattCharacteristic.PROPERTY_NOTIFY,
                bluezPermissions = 0,
            ),
        )

        // Explicit BlueZ BT_ATT_PERM_* bitmask translation:
        // 0x02 is BT_ATT_PERM_WRITE in BlueZ, NOT PERMISSION_READ_ENCRYPTED (0x02) in Android!
        assertEquals(
            BluetoothGattCharacteristic.PERMISSION_READ,
            AndroidGattServerBackend.deriveCharPermissions(
                properties = BluetoothGattCharacteristic.PROPERTY_READ,
                bluezPermissions = AndroidGattServerBackend.BT_ATT_PERM_READ,
            ),
        )
        assertEquals(
            BluetoothGattCharacteristic.PERMISSION_WRITE,
            AndroidGattServerBackend.deriveCharPermissions(
                properties = BluetoothGattCharacteristic.PROPERTY_WRITE,
                bluezPermissions = AndroidGattServerBackend.BT_ATT_PERM_WRITE,
            ),
        )
        assertEquals(
            BluetoothGattCharacteristic.PERMISSION_WRITE_ENCRYPTED,
            AndroidGattServerBackend.deriveCharPermissions(
                properties = BluetoothGattCharacteristic.PROPERTY_WRITE,
                bluezPermissions = AndroidGattServerBackend.BT_ATT_PERM_WRITE or
                    AndroidGattServerBackend.BT_ATT_PERM_WRITE_ENCRYPT,
            ),
        )
        assertEquals(
            BluetoothGattCharacteristic.PERMISSION_WRITE_ENCRYPTED_MITM,
            AndroidGattServerBackend.deriveCharPermissions(
                properties = BluetoothGattCharacteristic.PROPERTY_WRITE,
                bluezPermissions = AndroidGattServerBackend.BT_ATT_PERM_WRITE or
                    AndroidGattServerBackend.BT_ATT_PERM_WRITE_AUTHEN,
            ),
        )
        assertEquals(
            BluetoothGattCharacteristic.PERMISSION_READ_ENCRYPTED or
                BluetoothGattCharacteristic.PERMISSION_WRITE_ENCRYPTED,
            AndroidGattServerBackend.deriveCharPermissions(
                properties = BluetoothGattCharacteristic.PROPERTY_READ or
                    BluetoothGattCharacteristic.PROPERTY_WRITE,
                bluezPermissions = AndroidGattServerBackend.BT_ATT_PERM_READ or
                    AndroidGattServerBackend.BT_ATT_PERM_READ_ENCRYPT or
                    AndroidGattServerBackend.BT_ATT_PERM_WRITE or
                    AndroidGattServerBackend.BT_ATT_PERM_WRITE_ENCRYPT,
            ),
        )
        assertEquals(
            0,
            AndroidGattServerBackend.deriveCharPermissions(
                properties = BluetoothGattCharacteristic.PROPERTY_NOTIFY,
                bluezPermissions = AndroidGattServerBackend.BT_ATT_PERM_NONE,
            ),
        )

        // Descriptors: 0 defaults to READ|WRITE; explicit BlueZ bits translate cleanly.
        assertEquals(
            BluetoothGattDescriptor.PERMISSION_READ or BluetoothGattDescriptor.PERMISSION_WRITE,
            AndroidGattServerBackend.deriveDescPermissions(0),
        )
        assertEquals(
            BluetoothGattDescriptor.PERMISSION_WRITE_ENCRYPTED,
            AndroidGattServerBackend.deriveDescPermissions(
                AndroidGattServerBackend.BT_ATT_PERM_WRITE or
                    AndroidGattServerBackend.BT_ATT_PERM_WRITE_ENCRYPT,
            ),
        )
    }

    @Test
    fun serializesServiceRegistrationUntilOnServiceAddedCompletes() {
        val sequencer = AndroidGattServerBackend.ServiceAddSequencer(timeoutMs = 2_000L)
        val u1 = UUID.fromString("0000180d-0000-1000-8000-00805f9b34fb")
        val u2 = UUID.fromString("0000180f-0000-1000-8000-00805f9b34fb")
        val u3 = UUID.fromString("00001810-0000-1000-8000-00805f9b34fb")
        val submitted = CopyOnWriteArrayList<UUID>()
        val firstSubmitted = CountDownLatch(1)
        val secondSubmitted = CountDownLatch(1)
        val thirdSubmitted = CountDownLatch(1)
        var syncResult = false

        val worker = thread {
            syncResult = sequencer.addAll(listOf(u1, u2, u3), { it }) { uuid ->
                submitted.add(uuid)
                when (uuid) {
                    u1 -> firstSubmitted.countDown()
                    u2 -> secondSubmitted.countDown()
                    u3 -> thirdSubmitted.countDown()
                }
                true
            }
        }

        assertTrue(firstSubmitted.await(2, TimeUnit.SECONDS))
        // Service 2 must NOT be submitted until onServiceAdded(u1) arrives.
        assertFalse(secondSubmitted.await(50, TimeUnit.MILLISECONDS))
        assertEquals(listOf(u1), submitted.toList())

        sequencer.onServiceAdded(BluetoothGatt.GATT_SUCCESS, u1)
        assertTrue(secondSubmitted.await(2, TimeUnit.SECONDS))
        assertFalse(thirdSubmitted.await(50, TimeUnit.MILLISECONDS))
        assertEquals(listOf(u1, u2), submitted.toList())

        sequencer.onServiceAdded(BluetoothGatt.GATT_SUCCESS, u2)
        assertTrue(thirdSubmitted.await(2, TimeUnit.SECONDS))
        sequencer.onServiceAdded(BluetoothGatt.GATT_SUCCESS, u3)

        worker.join(2_000L)
        assertTrue("all 3 serialized addService calls should succeed", syncResult)
        assertEquals(listOf(u1, u2, u3), submitted.toList())
    }

    @Test
    fun classifiesAndroid15ClassicAndLeDeviceTypesAndNonScannableScanResponse() {
        // Android 15+ Classic BR/EDR device reports ADDRESS_TYPE_PUBLIC -> must stay ADDR_TYPE_BREDR.
        assertEquals(
            AdapterMonitor.ADDR_TYPE_BREDR,
            AdapterMonitor.classifyAddressType(
                deviceType = BluetoothDevice.DEVICE_TYPE_CLASSIC,
                addressType = BluetoothDevice.ADDRESS_TYPE_PUBLIC,
            ),
        )
        assertEquals(
            AdapterMonitor.ADDR_TYPE_LE_PUBLIC,
            AdapterMonitor.classifyAddressType(
                deviceType = BluetoothDevice.DEVICE_TYPE_LE,
                addressType = BluetoothDevice.ADDRESS_TYPE_PUBLIC,
            ),
        )
        assertEquals(
            AdapterMonitor.ADDR_TYPE_LE_RANDOM,
            AdapterMonitor.classifyAddressType(
                deviceType = BluetoothDevice.DEVICE_TYPE_LE,
                addressType = BluetoothDevice.ADDRESS_TYPE_RANDOM,
            ),
        )
        assertEquals(
            AdapterMonitor.ADDR_TYPE_LE_RANDOM,
            AdapterMonitor.classifyAddressType(
                deviceType = BluetoothDevice.DEVICE_TYPE_DUAL,
                addressType = BluetoothDevice.ADDRESS_TYPE_RANDOM,
            ),
        )
        assertEquals(
            AdapterMonitor.ADDR_TYPE_BREDR,
            AdapterMonitor.classifyAddressType(
                deviceType = BluetoothDevice.DEVICE_TYPE_CLASSIC,
                addressType = null,
            ),
        )

        // Non-connectable, non-scannable advertising must pass null scanResponse to Android.
        val emptyAd = NativeAdvertiseData(
            serviceUuids = emptyList(),
            serviceData = emptyList(),
            manufacturerData = emptyList(),
            includeDeviceName = false,
            includeTxPower = false,
        )
        assertNull(
            BleAdvertisingManager.selectScanResponse(
                connectable = false,
                scannable = false,
                scanRspData = emptyAd,
            ) { "built" },
        )
        assertEquals(
            "built",
            BleAdvertisingManager.selectScanResponse(
                connectable = false,
                scannable = true,
                scanRspData = emptyAd,
            ) { "built" },
        )
        assertEquals(
            "built",
            BleAdvertisingManager.selectScanResponse(
                connectable = true,
                scannable = false,
                scanRspData = emptyAd,
            ) { "built" },
        )
    }
}
