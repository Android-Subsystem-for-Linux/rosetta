package com.github.asl.sys.sentry.power

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.BatteryState
import android.hardware.input.InputManager
import android.os.BatteryManager
import android.os.Build
import android.view.InputDevice
import androidx.annotation.RequiresApi
import androidx.core.content.ContextCompat
import com.github.asl.foundation.os.QueuedWork
import com.github.asl.sys.sentry.gobind.proxy.PowerSupplySnapshot
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference

/**
 * Thin Android platform monitor for system battery broadcasts (`ACTION_BATTERY_CHANGED` +
 * [BatteryManager]) and API 31+ input peripheral batteries ([InputManager] + [InputDevice]).
 *
 * Receiver and [InputManager.InputDeviceListener] callbacks run on [QueuedWork.handler] and never
 * invoke Binder IPC; callers must sample [captureSnapshot] on `Dispatchers.IO`.
 */
internal class PowerSupplyMonitor(
    private val context: Context,
    private val onChanged: () -> Unit,
) : AutoCloseable {
    private val batteryManager = context.getSystemService(BatteryManager::class.java)
    private val inputManager = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
        context.getSystemService(InputManager::class.java)
    } else {
        null
    }
    private val latestBatteryIntent = AtomicReference<Intent?>(null)
    private val batteryRegistered = AtomicBoolean(false)
    private val inputRegistered = AtomicBoolean(false)

    private val batteryReceiver = object : BroadcastReceiver() {
        override fun onReceive(ctx: Context?, intent: Intent?) {
            if (intent?.action != Intent.ACTION_BATTERY_CHANGED) return
            latestBatteryIntent.set(intent)
            onChanged()
        }
    }

    private val inputDeviceListener = object : InputManager.InputDeviceListener {
        override fun onInputDeviceAdded(deviceId: Int) = onChanged()

        override fun onInputDeviceRemoved(deviceId: Int) = onChanged()

        override fun onInputDeviceChanged(deviceId: Int) = onChanged()
    }

    /** Registers host listeners first, then captures the initial snapshot. */
    fun start(): PowerSupplySnapshot {
        if (batteryRegistered.compareAndSet(false, true)) {
            val sticky = ContextCompat.registerReceiver(
                context,
                batteryReceiver,
                IntentFilter(Intent.ACTION_BATTERY_CHANGED),
                null,
                QueuedWork.handler,
                ContextCompat.RECEIVER_NOT_EXPORTED,
            )
            if (sticky != null) {
                // Keep a fresher broadcast if QueuedWork.handler delivered one first.
                latestBatteryIntent.compareAndSet(null, sticky)
            }
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
            inputManager != null &&
            inputRegistered.compareAndSet(false, true)
        ) {
            inputManager.registerInputDeviceListener(inputDeviceListener, QueuedWork.handler)
        }
        return captureSnapshot()
    }

    fun captureSnapshot(): PowerSupplySnapshot = PowerSupplyMapper.toSnapshot(
        system = readSystemBattery(latestBatteryIntent.get()),
        peripherals = readPeripheralBatteries(),
    )

    override fun close() {
        if (inputRegistered.compareAndSet(true, false)) {
            runCatching { inputManager?.unregisterInputDeviceListener(inputDeviceListener) }
                .onFailure {}
        }
        if (batteryRegistered.compareAndSet(true, false)) {
            runCatching { context.unregisterReceiver(batteryReceiver) }.onFailure {}
        }
    }

    private fun readSystemBattery(intent: Intent?): RawSystemBattery? {
        if (intent == null) return null
        val present = intent.getBooleanExtra(BatteryManager.EXTRA_PRESENT, false)
        val pluggedMask = intent.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0)
        if (!present) {
            return RawSystemBattery(present = false, pluggedMask = pluggedMask)
        }
        val status = mapAndroidBatteryStatus(
            intent.getIntExtra(BatteryManager.EXTRA_STATUS, BatteryManager.BATTERY_STATUS_UNKNOWN),
        )
        val cycleCount = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            intent.getIntExtra(BatteryManager.EXTRA_CYCLE_COUNT, -1)
        } else {
            -1
        }
        val manager = batteryManager
        val propertyCapacity = manager?.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY)
            ?: Int.MIN_VALUE
        val currentNowUa = manager?.getIntProperty(BatteryManager.BATTERY_PROPERTY_CURRENT_NOW)
            ?: Int.MIN_VALUE
        val currentAvgUa = manager?.getIntProperty(BatteryManager.BATTERY_PROPERTY_CURRENT_AVERAGE)
            ?: Int.MIN_VALUE
        val chargeCounterUah =
            manager?.getIntProperty(BatteryManager.BATTERY_PROPERTY_CHARGE_COUNTER)
                ?: Int.MIN_VALUE
        val energyCounterNwh =
            manager?.getLongProperty(BatteryManager.BATTERY_PROPERTY_ENERGY_COUNTER)
                ?: Long.MIN_VALUE
        val chargeTimeRemainingMs = if (manager != null && status == RawBatteryStatus.CHARGING) {
            manager.computeChargeTimeRemaining()
        } else {
            -1L
        }
        val technology: String? = intent.getStringExtra(BatteryManager.EXTRA_TECHNOLOGY)
        return RawSystemBattery(
            present = true,
            pluggedMask = pluggedMask,
            status = status,
            level = intent.getIntExtra(BatteryManager.EXTRA_LEVEL, -1),
            scale = intent.getIntExtra(BatteryManager.EXTRA_SCALE, -1),
            propertyCapacity = propertyCapacity,
            health = mapAndroidBatteryHealth(
                intent.getIntExtra(
                    BatteryManager.EXTRA_HEALTH,
                    BatteryManager.BATTERY_HEALTH_UNKNOWN,
                ),
            ),
            technology = technology,
            voltageMv = intent.getIntExtra(BatteryManager.EXTRA_VOLTAGE, -1),
            currentNowUa = currentNowUa,
            currentAvgUa = currentAvgUa,
            chargeCounterUah = chargeCounterUah,
            energyCounterNwh = energyCounterNwh,
            temperatureDeciC = intent.getIntExtra(BatteryManager.EXTRA_TEMPERATURE, Int.MIN_VALUE),
            cycleCount = cycleCount,
            chargeTimeRemainingMs = chargeTimeRemainingMs,
        )
    }

    private fun readPeripheralBatteries(): List<RawPeripheralBattery> {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return emptyList()
        val manager = inputManager ?: return emptyList()
        return readPeripheralBatteriesApi31(manager)
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private fun readPeripheralBatteriesApi31(manager: InputManager): List<RawPeripheralBattery> {
        val deviceIds = manager.inputDeviceIds
        if (deviceIds.isEmpty()) return emptyList()
        val result = ArrayList<RawPeripheralBattery>()
        for (id in deviceIds) {
            if (id <= 0) continue
            val device = manager.getInputDevice(id) ?: continue
            if (device.isVirtual) continue
            val batteryState = device.batteryState
            if (!batteryState.isPresent) continue
            val name: String? = device.name
            result.add(
                RawPeripheralBattery(
                    deviceId = device.id,
                    name = name,
                    vendorId = device.vendorId,
                    productId = device.productId,
                    capabilities = readPeripheralCapabilities(device),
                    status = mapPeripheralBatteryStatus(batteryState.status),
                    capacityFraction = batteryState.capacity,
                ),
            )
        }
        return result
    }

    private fun readPeripheralCapabilities(device: InputDevice): RawPeripheralCapabilities =
        RawPeripheralCapabilities(
            gamepad = device.supportsSource(InputDevice.SOURCE_GAMEPAD) ||
                device.supportsSource(InputDevice.SOURCE_JOYSTICK),
            stylus = device.supportsSource(InputDevice.SOURCE_STYLUS) ||
                device.supportsSource(InputDevice.SOURCE_BLUETOOTH_STYLUS),
            mouse = device.supportsSource(InputDevice.SOURCE_MOUSE) ||
                device.supportsSource(InputDevice.SOURCE_MOUSE_RELATIVE),
            touchpad = device.supportsSource(InputDevice.SOURCE_TOUCHPAD),
            alphabeticKeyboard = device.supportsSource(InputDevice.SOURCE_KEYBOARD) &&
                device.keyboardType == InputDevice.KEYBOARD_TYPE_ALPHABETIC,
        )

    private fun mapAndroidBatteryStatus(status: Int): RawBatteryStatus = when (status) {
        BatteryManager.BATTERY_STATUS_CHARGING -> RawBatteryStatus.CHARGING
        BatteryManager.BATTERY_STATUS_DISCHARGING -> RawBatteryStatus.DISCHARGING
        BatteryManager.BATTERY_STATUS_NOT_CHARGING -> RawBatteryStatus.NOT_CHARGING
        BatteryManager.BATTERY_STATUS_FULL -> RawBatteryStatus.FULL
        else -> RawBatteryStatus.UNKNOWN
    }

    private fun mapAndroidBatteryHealth(health: Int): RawBatteryHealth = when (health) {
        BatteryManager.BATTERY_HEALTH_GOOD -> RawBatteryHealth.GOOD
        BatteryManager.BATTERY_HEALTH_OVERHEAT -> RawBatteryHealth.OVERHEAT
        BatteryManager.BATTERY_HEALTH_DEAD -> RawBatteryHealth.DEAD
        BatteryManager.BATTERY_HEALTH_OVER_VOLTAGE -> RawBatteryHealth.OVER_VOLTAGE
        BatteryManager.BATTERY_HEALTH_UNSPECIFIED_FAILURE -> RawBatteryHealth.UNSPECIFIED_FAILURE
        BatteryManager.BATTERY_HEALTH_COLD -> RawBatteryHealth.COLD
        else -> RawBatteryHealth.UNKNOWN
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private fun mapPeripheralBatteryStatus(status: Int): RawBatteryStatus = when (status) {
        BatteryState.STATUS_CHARGING -> RawBatteryStatus.CHARGING
        BatteryState.STATUS_DISCHARGING -> RawBatteryStatus.DISCHARGING
        BatteryState.STATUS_NOT_CHARGING -> RawBatteryStatus.NOT_CHARGING
        BatteryState.STATUS_FULL -> RawBatteryStatus.FULL
        else -> RawBatteryStatus.UNKNOWN
    }
}
