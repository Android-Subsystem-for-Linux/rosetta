package com.github.rosetta.sys.display

import android.view.KeyEvent
import java.nio.ByteBuffer
import java.nio.ByteOrder
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Test

class LinuxInputCodecTest {
    @Test
    fun batchEncodesLittleEndian24ByteInputEvent() {
        val raw = LinuxInputCodec.Batch(LinuxInputCodec.DEV_KEYBOARD, 2)
            .add(LinuxInputCodec.EV_KEY, LinuxInputCodec.KEY_ENTER, 1, timeMs = 12_345L)
            .syn(timeMs = 12_345L)
            .toByteArray()

        assertEquals(
            LinuxInputCodec.PACKET_HEADER_BYTES + LinuxInputCodec.EVENT_SIZE_BYTES * 2,
            raw.size,
        )
        val buf = ByteBuffer.wrap(raw).order(ByteOrder.LITTLE_ENDIAN)
        assertEquals(LinuxInputCodec.DEV_KEYBOARD.toByte(), buf.get())
        assertEquals(2.toByte(), buf.get())
        assertEquals(0.toShort(), buf.short)
        assertEquals(12L, buf.long)
        assertEquals(345_000L, buf.long)
        assertEquals(LinuxInputCodec.EV_KEY.toShort(), buf.short)
        assertEquals(LinuxInputCodec.KEY_ENTER.toShort(), buf.short)
        assertEquals(1, buf.int)
        assertEquals(12L, buf.long)
        assertEquals(345_000L, buf.long)
        assertEquals(LinuxInputCodec.EV_SYN.toShort(), buf.short)
        assertEquals(LinuxInputCodec.SYN_REPORT.toShort(), buf.short)
        assertEquals(0, buf.int)
    }

    @Test
    fun keyMappingCoversHardwareAndAsciiFallback() {
        assertEquals(
            LinuxInputCodec.KEY_ESC,
            LinuxInputCodec.androidKeyCodeToEvdev(KeyEvent.KEYCODE_ESCAPE),
        )
        assertEquals(
            LinuxInputCodec.KEY_LEFTMETA,
            LinuxInputCodec.androidKeyCodeToEvdev(KeyEvent.KEYCODE_META_LEFT),
        )
        val upperA = LinuxInputCodec.asciiToEvdev('A')
        assertNotNull(upperA)
        assertEquals(30 to true, upperA)
        assertEquals(LinuxInputCodec.KEY_ENTER to false, LinuxInputCodec.asciiToEvdev('\n'))
    }
}
