package com.github.asl.sys.sentry.usb

import android.hardware.usb.UsbConfiguration
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbEndpoint
import android.hardware.usb.UsbInterface
import android.hardware.usb.UsbManager
import com.github.asl.sys.sentry.gobind.proxy.USBConfig
import com.github.asl.sys.sentry.gobind.proxy.USBDeviceSnapshot
import com.github.asl.sys.sentry.gobind.proxy.USBEndpoint
import com.github.asl.sys.sentry.gobind.proxy.USBInterface

/**
 * Pure translation helpers turning Android [UsbDevice] metadata into structured gobind
 * [USBDeviceSnapshot] records without touching USB hardware or triggering Android 10+
 * `serialNumber` [SecurityException].
 */
internal object UsbDeviceMapper {
    private val DEVICE_PATH_REGEX = Regex("^/dev/bus/usb/(\\d+)/(\\d+)$")

    fun toSnapshot(device: UsbDevice, manager: UsbManager): USBDeviceSnapshot {
        val hasPermission = manager.hasPermission(device)
        val (busNum, devNum) = parseBusAndDev(device.deviceName)
        val serial = if (hasPermission) safeSerialNumber(device) else ""
        val configs = List(device.configurationCount) { idx ->
            mapConfig(device.getConfiguration(idx))
        }
        return USBDeviceSnapshot(
            deviceID = device.deviceId.toUInt(),
            busNum = busNum,
            devNum = devNum,
            vendorID = device.vendorId.coerceIn(0, 0xffff).toUInt(),
            productID = device.productId.coerceIn(0, 0xffff).toUInt(),
            bcdUSB = parseBcdUsb(device.version),
            deviceClass = device.deviceClass.coerceIn(0, 0xff).toUInt(),
            deviceSubclass = device.deviceSubclass.coerceIn(0, 0xff).toUInt(),
            deviceProtocol = device.deviceProtocol.coerceIn(0, 0xff).toUInt(),
            hasPermission = hasPermission,
            manufacturer = device.manufacturerName.orEmpty(),
            product = device.productName.orEmpty(),
            serial = serial,
            configs = configs,
        )
    }

    fun safeSerialNumber(device: UsbDevice): String = try {
        device.serialNumber.orEmpty()
    } catch (_: SecurityException) {
        ""
    }

    internal fun parseBusAndDev(deviceName: String?): Pair<UInt, UInt> {
        if (deviceName.isNullOrEmpty()) return 0u to 0u
        val match = DEVICE_PATH_REGEX.matchEntire(deviceName) ?: return 0u to 0u
        val bus = match.groupValues[1].toIntOrNull() ?: return 0u to 0u
        val dev = match.groupValues[2].toIntOrNull() ?: return 0u to 0u
        if (bus !in 1..64 || dev !in 2..127) {
            return 0u to 0u
        }
        return bus.toUInt() to dev.toUInt()
    }

    internal fun parseBcdUsb(version: String?): UInt {
        if (version.isNullOrBlank()) return 0x0200u
        val trimmed = version.trim()
        val dot = trimmed.indexOf('.')
        if (dot <= 0 || dot >= trimmed.lastIndex) return 0x0200u
        val major = trimmed.substring(0, dot).toIntOrNull() ?: return 0x0200u
        val minorText = trimmed.substring(dot + 1)
        val minorPadded = when (minorText.length) {
            1 -> minorText + "0"
            else -> minorText.substring(0, 2)
        }
        val minor = minorPadded.toIntOrNull() ?: return 0x0200u
        if (major !in 0..99 || minor !in 0..99) return 0x0200u
        val bcdMajor = ((major / 10) shl 4) or (major % 10)
        val bcdMinor = ((minor / 10) shl 4) or (minor % 10)
        return ((bcdMajor shl 8) or bcdMinor).toUInt()
    }

    private fun mapConfig(cfg: UsbConfiguration): USBConfig {
        var attrs = 0x80
        if (cfg.isSelfPowered) attrs = attrs or 0x40
        if (cfg.isRemoteWakeup) attrs = attrs or 0x20
        val interfaces = List(cfg.interfaceCount) { idx ->
            mapInterface(cfg.getInterface(idx))
        }
        return USBConfig(
            configValue = cfg.id.coerceIn(0, 0xff).toUInt(),
            attributes = attrs.toUInt(),
            maxPowerMa = cfg.maxPower.coerceIn(0, 0xffff).toUInt(),
            interfaces = interfaces,
        )
    }

    private fun mapInterface(iface: UsbInterface): USBInterface {
        val endpoints = List(iface.endpointCount) { idx ->
            mapEndpoint(iface.getEndpoint(idx))
        }
        return USBInterface(
            ifaceNumber = iface.id.coerceIn(0, 0xff).toUInt(),
            altSetting = iface.alternateSetting.coerceIn(0, 0xff).toUInt(),
            ifaceClass = iface.interfaceClass.coerceIn(0, 0xff).toUInt(),
            ifaceSubclass = iface.interfaceSubclass.coerceIn(0, 0xff).toUInt(),
            ifaceProtocol = iface.interfaceProtocol.coerceIn(0, 0xff).toUInt(),
            ifaceName = iface.name.orEmpty(),
            endpoints = endpoints,
        )
    }

    private fun mapEndpoint(ep: UsbEndpoint): USBEndpoint = USBEndpoint(
        address = ep.address.coerceIn(0, 0xff).toUInt(),
        attributes = ep.attributes.coerceIn(0, 0xff).toUInt(),
        maxPacketSize = ep.maxPacketSize.coerceIn(0, 0xffff).toUInt(),
        interval = ep.interval.coerceIn(0, 0xff).toUInt(),
    )
}
