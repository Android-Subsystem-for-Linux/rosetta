package com.github.asl.gobind

import java.nio.ByteBuffer

/**
 * Native-endian binary decoder reading from a bounded [ByteBuffer] view.
 *
 * All bounds checks validate against [ByteBuffer.remaining] (never capacity) so truncated
 * payloads cannot read stale trailing bytes from a pooled call frame.
 */
class GoBufferReader(private val buf: ByteBuffer) {
    fun readBool(): Boolean {
        requireBytes(1)
        return buf.get().toInt() != 0
    }

    fun readInt32(): Int {
        requireBytes(4)
        return buf.getInt()
    }

    fun remaining(): Int = buf.remaining()

    fun readSliceLength(): Int {
        val len = readInt32()
        if (len < 0) {
            throw GoException("truncated gobind buffer")
        }
        return len
    }

    inline fun <T> readSlice(readElem: () -> T): List<T> {
        val len = readSliceLength()
        if (len == 0) return emptyList()
        val out = ArrayList<T>(minOf(len, remaining()))
        repeat(len) { out.add(readElem()) }
        return out
    }

    fun readInt64(): Long {
        requireBytes(8)
        return buf.getLong()
    }

    fun readFloat32(): Float {
        requireBytes(4)
        return buf.getFloat()
    }

    fun readFloat64(): Double {
        requireBytes(8)
        return buf.getDouble()
    }

    fun readBytes(): ByteArray {
        val len = readInt32()
        requireBytes(len)
        if (len == 0) return ByteArray(0)
        val out = ByteArray(len)
        buf.get(out)
        return out
    }

    fun readString(): String = readRawUtf8(readInt32())

    fun readRawUtf8(len: Int): String {
        requireBytes(len)
        if (len == 0) return ""
        val tmp = ByteArray(len)
        buf.get(tmp)
        return String(tmp, Charsets.UTF_8)
    }

    private fun requireBytes(count: Int) {
        if (count < 0 || count > buf.remaining()) {
            throw GoException("truncated gobind buffer")
        }
    }
}
