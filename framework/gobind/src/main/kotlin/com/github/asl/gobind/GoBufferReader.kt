package com.github.asl.gobind

/** Big-endian binary decoder matching the Go `gobind` wire format. */
class GoBufferReader(private val data: ByteArray) {
    private var offset: Int = 0

    fun readBool(): Boolean {
        requireBytes(1)
        return data[offset++].toInt() != 0
    }

    fun readInt32(): Int {
        requireBytes(4)
        val v = ((data[offset].toInt() and 0xFF) shl 24) or
            ((data[offset + 1].toInt() and 0xFF) shl 16) or
            ((data[offset + 2].toInt() and 0xFF) shl 8) or
            (data[offset + 3].toInt() and 0xFF)
        offset += 4
        return v
    }

    fun readInt64(): Long {
        requireBytes(8)
        val v = ((data[offset].toLong() and 0xFFL) shl 56) or
            ((data[offset + 1].toLong() and 0xFFL) shl 48) or
            ((data[offset + 2].toLong() and 0xFFL) shl 40) or
            ((data[offset + 3].toLong() and 0xFFL) shl 32) or
            ((data[offset + 4].toLong() and 0xFFL) shl 24) or
            ((data[offset + 5].toLong() and 0xFFL) shl 16) or
            ((data[offset + 6].toLong() and 0xFFL) shl 8) or
            (data[offset + 7].toLong() and 0xFFL)
        offset += 8
        return v
    }

    fun readFloat32(): Float = Float.fromBits(readInt32())

    fun readFloat64(): Double = Double.fromBits(readInt64())

    fun readString(): String {
        val len = readInt32()
        requireBytes(len)
        if (len == 0) return ""
        val s = String(data, offset, len, Charsets.UTF_8)
        offset += len
        return s
    }

    fun readBytes(): ByteArray {
        val len = readInt32()
        requireBytes(len)
        if (len == 0) return ByteArray(0)
        val out = data.copyOfRange(offset, offset + len)
        offset += len
        return out
    }

    private fun requireBytes(count: Int) {
        if (count < 0 || count > data.size - offset) {
            throw GoException("truncated gobind buffer")
        }
    }
}
