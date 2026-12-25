package com.github.asl.sys.usb

import android.hardware.usb.UsbConfiguration
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbEndpoint
import android.hardware.usb.UsbInterface
import android.hardware.usb.UsbManager
import com.github.asl.sys.usb.bindings.NativeUsbConfig
import com.github.asl.sys.usb.bindings.NativeUsbDeviceSnapshot
import com.github.asl.sys.usb.bindings.NativeUsbEndpoint
import com.github.asl.sys.usb.bindings.NativeUsbInterface

/**
 * Pure translation helpers turning Android [UsbDevice] metadata into structured Rust snapshots
 * without touching USB hardware or triggering Android 10+ `serialNumber` [SecurityException].
 */
internal object UsbDeviceMapper {
    private val DEVICE_PATH_REGEX = Regex("^/dev/bus/usb/(\\d+)/(\\d+)$")

    fun toSnapshot(device: UsbDevice, manager: UsbManager): NativeUsbDeviceSnapshot {
        val hasPermission = manager.hasPermission(device)
        val (busNum, devNum) = parseBusAndDev(device.deviceName)
        val serial = if (hasPermission) safeSerialNumber(device) else ""
        val configs = List(device.configurationCount) { idx ->
            mapConfig(device.getConfiguration(idx))
        }
        return NativeUsbDeviceSnapshot(
            deviceId = device.deviceId.toUInt(),
            busNum = busNum,
            devNum = devNum,
            vendorId = device.vendorId.toUShort(),
            productId = device.productId.toUShort(),
            bcdDevice = 0u,
            bcdUsb = parseBcdUsb(device.version),
            deviceClass = device.deviceClass.toUByte(),
            deviceSubclass = device.deviceSubclass.toUByte(),
            deviceProtocol = device.deviceProtocol.toUByte(),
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

    internal fun parseBusAndDev(deviceName: String?): Pair<UByte, UByte> {
        if (deviceName.isNullOrEmpty()) return 0u.toUByte() to 0u.toUByte()
        val match = DEVICE_PATH_REGEX.matchEntire(deviceName) ?: return 0u.toUByte() to 0u.toUByte()
        val bus = match.groupValues[1].toIntOrNull() ?: return 0u.toUByte() to 0u.toUByte()
        val dev = match.groupValues[2].toIntOrNull() ?: return 0u.toUByte() to 0u.toUByte()
        if (bus !in 1..64 || dev !in 2..127) {
            return 0u.toUByte() to 0u.toUByte()
        }
        return bus.toUByte() to dev.toUByte()
    }

    internal fun parseBcdUsb(version: String?): UShort {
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
        return ((bcdMajor shl 8) or bcdMinor).toUShort()
    }

    private fun mapConfig(cfg: UsbConfiguration): NativeUsbConfig {
        var attrs = 0x80
        if (cfg.isSelfPowered) attrs = attrs or 0x40
        if (cfg.isRemoteWakeup) attrs = attrs or 0x20
        val interfaces = List(cfg.interfaceCount) { idx ->
            mapInterface(cfg.getInterface(idx))
        }
        return NativeUsbConfig(
            configValue = cfg.id.coerceIn(0, 255).toUByte(),
            attributes = attrs.toUByte(),
            maxPowerMa = cfg.maxPower.coerceIn(0, 0xffff).toUShort(),
            interfaces = interfaces,
        )
    }

    private fun mapInterface(iface: UsbInterface): NativeUsbInterface {
        val endpoints = List(iface.endpointCount) { idx ->
            mapEndpoint(iface.getEndpoint(idx))
        }
        return NativeUsbInterface(
            ifaceNumber = iface.id.coerceIn(0, 255).toUByte(),
            altSetting = iface.alternateSetting.coerceIn(0, 255).toUByte(),
            ifaceClass = iface.interfaceClass.coerceIn(0, 255).toUByte(),
            ifaceSubclass = iface.interfaceSubclass.coerceIn(0, 255).toUByte(),
            ifaceProtocol = iface.interfaceProtocol.coerceIn(0, 255).toUByte(),
            ifaceName = iface.name.orEmpty(),
            endpoints = endpoints,
        )
    }

    private fun mapEndpoint(ep: UsbEndpoint): NativeUsbEndpoint = NativeUsbEndpoint(
        address = ep.address.coerceIn(0, 255).toUByte(),
        attributes = ep.attributes.coerceIn(0, 255).toUByte(),
        maxPacketSize = ep.maxPacketSize.coerceIn(0, 0xffff).toUShort(),
        interval = ep.interval.coerceIn(0, 255).toUByte(),
    )
}
