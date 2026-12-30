package com.github.asl.foundation.io

import android.os.Parcel
import android.os.Parcelable
import androidx.test.ext.junit.runners.AndroidJUnit4
import java.io.ByteArrayOutputStream
import java.nio.Buffer
import java.nio.ByteBuffer
import kotlin.concurrent.thread
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class SharedByteChannelParcelTest {

    private fun <T : Parcelable> roundTrip(
        value: T,
        creator: Parcelable.Creator<T>,
        flags: Int,
    ): T {
        val parcel = Parcel.obtain()
        try {
            value.writeToParcel(parcel, flags)
            parcel.setDataPosition(0)
            return creator.createFromParcel(parcel)
        } finally {
            parcel.recycle()
        }
    }

    @Test
    fun surfaceStyleMidStreamParcelHandoffPreservesStateAndReleasesOnReturnFlag() {
        val (reader1, writer1) = SharedByteChannels.openPair(capacity = 4096, slotBytes = 1024)
        val part1 = ByteArray(1500) { (it and 0xFF).toByte() }
        val part2 = ByteArray(3700) { ((it * 7 + 3) and 0xFF).toByte() }

        // Write 1.5 slots then transfer writer with PARCELABLE_WRITE_RETURN_VALUE (releases writer1).
        assertEquals(part1.size, writer1.write(ByteBuffer.wrap(part1)))
        val writer2 = roundTrip(
            writer1,
            SharedWritableChannel.CREATOR,
            Parcelable.PARCELABLE_WRITE_RETURN_VALUE,
        )
        assertFalse("PARCELABLE_WRITE_RETURN_VALUE must release local writer", writer1.isOpen)

        // Read 300 bytes then transfer reader with PARCELABLE_WRITE_RETURN_VALUE (releases reader1).
        val head = ByteArray(300)
        assertEquals(300, reader1.read(ByteBuffer.wrap(head)))
        assertArrayEquals(part1.copyOfRange(0, 300), head)
        val reader2 = roundTrip(
            reader1,
            SharedReadableChannel.CREATOR,
            Parcelable.PARCELABLE_WRITE_RETURN_VALUE,
        )
        assertFalse("PARCELABLE_WRITE_RETURN_VALUE must release local reader", reader1.isOpen)

        // Resume streaming across multiple wraps on the restored handles.
        val producer = thread(isDaemon = true) {
            writer2.use { it.write(ByteBuffer.wrap(part2)) }
        }
        val tail = ByteArrayOutputStream()
        reader2.use { input ->
            val buf = ByteBuffer.allocateDirect(512)
            val view: Buffer = buf
            while (true) {
                view.clear()
                val n = input.read(buf)
                if (n < 0) break
                view.flip()
                val chunk = ByteArray(n)
                buf.get(chunk)
                tail.write(chunk)
            }
        }
        producer.join(5_000)
        assertArrayEquals(part1.copyOfRange(300, part1.size) + part2, tail.toByteArray())
    }

    @Test
    fun inputParamFlagZeroHandoffDoesNotCorruptReceiverWhenSenderCloses() {
        val (reader, writer1) = SharedByteChannels.openPair(capacity = 4096, slotBytes = 1024)
        val writer2 = roundTrip(writer1, SharedWritableChannel.CREATOR, 0)
        assertTrue(writer1.isOpen)
        // Closing sender copy after flags=0 parcel must NOT emit EOF to the receiver.
        writer1.close()

        val payload = "hello after handoff".toByteArray()
        writer2.use { it.write(ByteBuffer.wrap(payload)) }

        val out = ByteBuffer.allocateDirect(64)
        reader.use { input ->
            val n = input.read(out)
            assertEquals(payload.size, n)
            assertEquals(-1, input.read(out))
        }
        val view: Buffer = out
        view.flip()
        val actual = ByteArray(payload.size)
        out.get(actual)
        assertArrayEquals(payload, actual)
    }
}
