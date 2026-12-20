package com.github.asl.gobind

import java.io.ByteArrayOutputStream

/** Big-endian binary encoder matching the Go `gobind` wire format. */
class GoBufferWriter {
    private val buffer = ByteArrayOutputStream()

    fun writeBool(v: Boolean) {
        buffer.write(if (v) 1 else 0)
    }

    fun writeInt32(v: Int) {
        buffer.write((v ushr 24) and 0xFF)
        buffer.write((v ushr 16) and 0xFF)
        buffer.write((v ushr 8) and 0xFF)
        buffer.write(v and 0xFF)
    }

    fun writeInt64(v: Long) {
        buffer.write(((v ushr 56) and 0xFFL).toInt())
        buffer.write(((v ushr 48) and 0xFFL).toInt())
        buffer.write(((v ushr 40) and 0xFFL).toInt())
        buffer.write(((v ushr 32) and 0xFFL).toInt())
        buffer.write(((v ushr 24) and 0xFFL).toInt())
        buffer.write(((v ushr 16) and 0xFFL).toInt())
        buffer.write(((v ushr 8) and 0xFFL).toInt())
        buffer.write((v and 0xFFL).toInt())
    }

    fun writeFloat32(v: Float) {
        writeInt32(v.toRawBits())
    }

    fun writeFloat64(v: Double) {
        writeInt64(v.toRawBits())
    }

    fun writeString(v: String) {
        val utf8 = v.toByteArray(Charsets.UTF_8)
        writeInt32(utf8.size)
        writeRaw(utf8)
    }

    fun writeBytes(v: ByteArray) {
        writeInt32(v.size)
        writeRaw(v)
    }

    fun toByteArray(): ByteArray = buffer.toByteArray()

    private fun writeRaw(bytes: ByteArray) {
        if (bytes.isNotEmpty()) {
            buffer.write(bytes, 0, bytes.size)
        }
    }
}
