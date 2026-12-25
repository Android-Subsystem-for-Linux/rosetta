package com.github.asl.sys.usb

import org.junit.Assert.assertEquals
import org.junit.Test

class UsbDeviceMapperTest {
    @Test
    fun parseBusAndDevValidatesStandardPathsAndRejectsRootHub() {
        assertEquals(
            1.toUByte() to 2.toUByte(),
            UsbDeviceMapper.parseBusAndDev("/dev/bus/usb/001/002"),
        )
        assertEquals(
            64.toUByte() to 127.toUByte(),
            UsbDeviceMapper.parseBusAndDev("/dev/bus/usb/064/127"),
        )
        // devNum 1 is reserved for the synthetic root hub; out-of-range paths fall back to (0, 0).
        val zero = 0.toUByte() to 0.toUByte()
        assertEquals(zero, UsbDeviceMapper.parseBusAndDev("/dev/bus/usb/001/001"))
        assertEquals(zero, UsbDeviceMapper.parseBusAndDev("/dev/bus/usb/000/002"))
        assertEquals(zero, UsbDeviceMapper.parseBusAndDev("/dev/bus/usb/065/002"))
        assertEquals(zero, UsbDeviceMapper.parseBusAndDev("/dev/bus/usb/001/128"))
        assertEquals(zero, UsbDeviceMapper.parseBusAndDev("/dev/usb-oem/42"))
        assertEquals(zero, UsbDeviceMapper.parseBusAndDev(null))
    }

    @Test
    fun parseBcdUsbDecodesStandardVersions() {
        assertEquals(0x0110.toUShort(), UsbDeviceMapper.parseBcdUsb("1.10"))
        assertEquals(0x0200.toUShort(), UsbDeviceMapper.parseBcdUsb("2.00"))
        assertEquals(0x0210.toUShort(), UsbDeviceMapper.parseBcdUsb("2.1"))
        assertEquals(0x0320.toUShort(), UsbDeviceMapper.parseBcdUsb("3.20"))
        assertEquals(0x0200.toUShort(), UsbDeviceMapper.parseBcdUsb(""))
        assertEquals(0x0200.toUShort(), UsbDeviceMapper.parseBcdUsb("invalid"))
    }
}
