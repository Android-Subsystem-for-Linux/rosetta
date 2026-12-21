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
import com.github.asl.sys.bluetooth.bindings.NativeAdvertiseData
import com.github.asl.sys.bluetooth.bindings.NativeAdvertisingParams
import java.util.concurrent.ConcurrentHashMap

/**
 * Manages BLE peripheral advertising sets via Android's public [BluetoothLeAdvertiser] API,
 * consuming pre-parsed [NativeAdvertiseData] produced by `libasl.bluetooth.so`.
 */
internal class BleAdvertisingManager(
    private val context: Context,
    private val adapterProvider: () -> BluetoothAdapter?,
) {
    private data class AdvKey(val sessionId: String, val instance: Int)

    private val advCallbacks = ConcurrentHashMap<AdvKey, AdvertisingSetCallback>()

    @SuppressLint("MissingPermission") // Guarded via permittedAdvertiser().
    fun setAdvertising(sessionId: String, params: NativeAdvertisingParams): Boolean {
        val advertiser = permittedAdvertiser() ?: return false
        val instance = params.instance.toInt()
        val key = AdvKey(sessionId, instance)

        if (!params.enabled) {
            if (instance == 0) {
                releaseSession(sessionId)
            } else {
                advCallbacks.remove(key)?.let { stopSet(advertiser, it) }
            }
            return true
        }

        advCallbacks.remove(key)?.let { stopSet(advertiser, it) }
        val isScannable = params.scannable || params.connectable
        val advParams = AdvertisingSetParameters.Builder()
            .setLegacyMode(true)
            .setConnectable(params.connectable)
            .setScannable(isScannable)
            .setInterval(AdvertisingSetParameters.INTERVAL_MEDIUM)
            .setTxPowerLevel(AdvertisingSetParameters.TX_POWER_MEDIUM)
            .build()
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
            val durationTicks =
                (params.timeoutSeconds.toInt() * 100).coerceIn(0, MAX_DURATION_TICKS)
            advertiser.startAdvertisingSet(
                advParams,
                toAdvertiseData(params.advData),
                selectScanResponse(
                    connectable = params.connectable,
                    scannable = params.scannable,
                    scanRspData = params.scanRspData,
                    builder = ::toAdvertiseData,
                ),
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
        } catch (error: IllegalArgumentException) {
            Log.w(BluetoothTrade.TAG, "BLE advertising rejected by Android", error)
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

    internal companion object {
        private const val MAX_DURATION_TICKS = 65_535

        /**
         * Returns `null` when advertising is non-scannable because Android's
         * `BluetoothLeAdvertiser.startAdvertisingSet` throws `IllegalArgumentException` if a
         * non-null `scanResponse` is supplied for non-scannable parameters.
         */
        fun <T> selectScanResponse(
            connectable: Boolean,
            scannable: Boolean,
            scanRspData: NativeAdvertiseData,
            builder: (NativeAdvertiseData) -> T,
        ): T? = if (scannable || connectable) builder(scanRspData) else null

        private fun toAdvertiseData(src: NativeAdvertiseData): AdvertiseData {
            val builder = AdvertiseData.Builder()
                .setIncludeDeviceName(src.includeDeviceName)
                .setIncludeTxPowerLevel(src.includeTxPower)
            for (uuid in src.serviceUuids) {
                runCatching { ParcelUuid.fromString(uuid) }.getOrNull()?.let {
                    builder.addServiceUuid(it)
                }
            }
            for (entry in src.serviceData) {
                runCatching { ParcelUuid.fromString(entry.uuid) }.getOrNull()?.let {
                    builder.addServiceData(it, entry.data)
                }
            }
            for (entry in src.manufacturerData) {
                builder.addManufacturerData(entry.manufacturerId.toInt(), entry.data)
            }
            return builder.build()
        }
    }
}
