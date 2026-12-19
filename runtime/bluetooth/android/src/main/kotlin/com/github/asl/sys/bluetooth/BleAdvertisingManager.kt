package com.github.asl.sys.bluetooth

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.le.AdvertiseData
import android.bluetooth.le.AdvertisingSet
import android.bluetooth.le.AdvertisingSetCallback
import android.bluetooth.le.AdvertisingSetParameters
import android.bluetooth.le.BluetoothLeAdvertiser
import android.content.Context
import android.os.ParcelUuid
import android.util.Log
import com.github.asl.proto.bluetooth.AdvertisingRequest
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.Locale
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

/**
 * Manages BLE peripheral advertising sets via Android's public [BluetoothLeAdvertiser] API,
 * tracking ownership per container session and parsing standard BLE AD TLV payloads.
 */
internal class BleAdvertisingManager(
    private val context: Context,
    private val adapterProvider: () -> BluetoothAdapter?,
) {
    private data class AdvKey(val sessionId: String, val instance: Int)

    private val advCallbacks = ConcurrentHashMap<AdvKey, AdvertisingSetCallback>()

    @SuppressLint("MissingPermission") // Guarded via permittedAdvertiser().
    fun setAdvertising(request: AdvertisingRequest): Boolean {
        val advertiser = permittedAdvertiser() ?: return false
        val key = AdvKey(request.sessionId, request.instance)

        if (!request.enabled) {
            if (request.instance == 0) {
                releaseSession(request.sessionId)
            } else {
                advCallbacks.remove(key)?.let { stopSet(advertiser, it) }
            }
            return true
        }

        advCallbacks.remove(key)?.let { stopSet(advertiser, it) }
        val params = AdvertisingSetParameters.Builder()
            .setLegacyMode(true)
            .setConnectable(request.connectable)
            .setScannable(request.scannable || request.connectable)
            .setInterval(AdvertisingSetParameters.INTERVAL_MEDIUM)
            .setTxPowerLevel(AdvertisingSetParameters.TX_POWER_MEDIUM)
            .build()
        val advData = parseAdvertiseData(request.advData.toByteArray())
        val scanRsp = parseAdvertiseData(request.scanRspData.toByteArray())
        val callback = object : AdvertisingSetCallback() {
            override fun onAdvertisingSetStarted(
                advertisingSet: AdvertisingSet?,
                txPower: Int,
                status: Int,
            ) {
                if (status != ADVERTISE_SUCCESS) {
                    Log.w(BluetoothTrade.TAG, "BLE advertising start failed status=$status")
                }
            }
        }
        return try {
            val durationTicks = (request.timeoutSeconds * 100).coerceIn(0, MAX_DURATION_TICKS)
            advertiser.startAdvertisingSet(
                params,
                advData,
                scanRsp,
                null,
                null,
                durationTicks,
                0,
                callback,
            )
            advCallbacks[key] = callback
            true
        } catch (error: SecurityException) {
            Log.w(BluetoothTrade.TAG, "BLE advertising denied by Android", error)
            false
        }
    }

    fun releaseSession(sessionId: String) {
        val advertiser = permittedAdvertiser()
        for (key in advCallbacks.keys.filter { it.sessionId == sessionId }) {
            val cb = advCallbacks.remove(key) ?: continue
            if (advertiser != null) stopSet(advertiser, cb)
        }
    }

    fun close() {
        val advertiser = permittedAdvertiser()
        val callbacks = advCallbacks.values.toList()
        advCallbacks.clear()
        if (advertiser != null) {
            callbacks.forEach { stopSet(advertiser, it) }
        }
    }

    private fun permittedAdvertiser(): BluetoothLeAdvertiser? =
        if (BluetoothPermissions.hasAdvertisePermission(context)) {
            adapterProvider()?.bluetoothLeAdvertiser
        } else {
            null
        }

    @SuppressLint("MissingPermission") // Caller verified BLUETOOTH_ADVERTISE.
    private fun stopSet(advertiser: BluetoothLeAdvertiser, callback: AdvertisingSetCallback) {
        runCatching { advertiser.stopAdvertisingSet(callback) }.onFailure {}
    }

    companion object {
        private const val BT_BASE_SUFFIX = "-0000-1000-8000-00805f9b34fb"
        private const val MAX_DURATION_TICKS = 65_535

        /** Parses standard BLE AD structures into an Android [AdvertiseData] payload. */
        fun parseAdvertiseData(raw: ByteArray): AdvertiseData {
            val builder = AdvertiseData.Builder()
            var offset = 0
            while (offset < raw.size) {
                val len = raw[offset].toInt() and 0xFF
                if (len == 0 || offset + 1 + len > raw.size) break
                val type = raw[offset + 1].toInt() and 0xFF
                val dataStart = offset + 2
                val dataLen = len - 1
                when (type) {
                    0x02, 0x03 -> addUuid16s(builder, raw, dataStart, dataLen)

                    0x06, 0x07 -> addUuid128s(builder, raw, dataStart, dataLen)

                    0x08, 0x09 -> builder.setIncludeDeviceName(true)

                    0x0A -> builder.setIncludeTxPowerLevel(true)

                    0x16 -> if (dataLen >= 2) {
                        val uuid = uuid16(readLeU16(raw, dataStart))
                        builder.addServiceData(
                            uuid,
                            raw.copyOfRange(dataStart + 2, dataStart + dataLen),
                        )
                    }

                    0xFF -> if (dataLen >= 2) {
                        val mfgId = readLeU16(raw, dataStart)
                        builder.addManufacturerData(
                            mfgId,
                            raw.copyOfRange(dataStart + 2, dataStart + dataLen),
                        )
                    }
                }
                offset += 1 + len
            }
            return builder.build()
        }

        private fun addUuid16s(
            builder: AdvertiseData.Builder,
            raw: ByteArray,
            start: Int,
            len: Int,
        ) {
            var pos = 0
            while (pos + 2 <= len) {
                builder.addServiceUuid(uuid16(readLeU16(raw, start + pos)))
                pos += 2
            }
        }

        private fun addUuid128s(
            builder: AdvertiseData.Builder,
            raw: ByteArray,
            start: Int,
            len: Int,
        ) {
            var pos = 0
            while (pos + 16 <= len) {
                val be = ByteArray(16) { idx -> raw[start + pos + 15 - idx] }
                val bb = ByteBuffer.wrap(be).order(ByteOrder.BIG_ENDIAN)
                builder.addServiceUuid(ParcelUuid(UUID(bb.long, bb.long)))
                pos += 16
            }
        }

        private fun readLeU16(raw: ByteArray, offset: Int): Int =
            ((raw[offset + 1].toInt() and 0xFF) shl 8) or (raw[offset].toInt() and 0xFF)

        private fun uuid16(value: Int): ParcelUuid =
            ParcelUuid.fromString("0000%04x$BT_BASE_SUFFIX".format(Locale.US, value))
    }
}
