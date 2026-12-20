package com.github.asl.gobind

import java.nio.ByteBuffer

/**
 * Native-endian binary encoder writing directly into a caller-sized [ByteBuffer].
 *
 * Callers must set [java.nio.ByteOrder.nativeOrder] and exact `position`/`limit` on [buf].
 */
class GoBufferWriter(private val buf: ByteBuffer) {
    fun writeBool(v: Boolean) {
        val raw: Byte = if (v) 1 else 0
        buf.put(raw)
    }

    fun writeInt32(v: Int) {
        buf.putInt(v)
    }

    fun writeInt64(v: Long) {
        buf.putLong(v)
    }

    fun writeFloat32(v: Float) {
        buf.putFloat(v)
    }

    fun writeFloat64(v: Double) {
        buf.putDouble(v)
    }

    fun writeBytes(v: ByteArray) {
        buf.putInt(v.size)
        writeRawBytes(v)
    }

    fun writeRawBytes(v: ByteArray) {
        if (v.isNotEmpty()) {
            buf.put(v)
        }
    }

    fun writeString(v: String) {
        buf.putInt(utf8Length(v))
        writeRawUtf8(v)
    }

    fun writeRawUtf8(v: String) {
        val len = v.length
        var i = 0
        while (i < len) {
            val c = v[i].code
            if (c >= 0x80) break
            buf.put(c.toByte())
            i++
        }
        while (i < len) {
            val c = v[i].code
            when {
                c < 0x80 -> {
                    buf.put(c.toByte())
                    i++
                }

                c < 0x800 -> {
                    buf.put((0xC0 or (c ushr 6)).toByte())
                    buf.put((0x80 or (c and 0x3F)).toByte())
                    i++
                }

                c in HIGH_SURROGATE_MIN..HIGH_SURROGATE_MAX -> {
                    val low = if (i + 1 < len) v[i + 1].code else 0
                    if (low in LOW_SURROGATE_MIN..LOW_SURROGATE_MAX) {
                        val cp = 0x10000 +
                            ((c - HIGH_SURROGATE_MIN) shl 10) +
                            (low - LOW_SURROGATE_MIN)
                        buf.put((0xF0 or (cp ushr 18)).toByte())
                        buf.put((0x80 or ((cp ushr 12) and 0x3F)).toByte())
                        buf.put((0x80 or ((cp ushr 6) and 0x3F)).toByte())
                        buf.put((0x80 or (cp and 0x3F)).toByte())
                        i += 2
                    } else {
                        putReplacementChar()
                        i++
                    }
                }

                c in LOW_SURROGATE_MIN..LOW_SURROGATE_MAX -> {
                    putReplacementChar()
                    i++
                }

                else -> {
                    buf.put((0xE0 or (c ushr 12)).toByte())
                    buf.put((0x80 or ((c ushr 6) and 0x3F)).toByte())
                    buf.put((0x80 or (c and 0x3F)).toByte())
                    i++
                }
            }
        }
    }

    private fun putReplacementChar() {
        buf.put(0xEF.toByte())
        buf.put(0xBF.toByte())
        buf.put(0xBD.toByte())
    }

    companion object {
        private const val HIGH_SURROGATE_MIN: Int = 0xD800
        private const val HIGH_SURROGATE_MAX: Int = 0xDBFF
        private const val LOW_SURROGATE_MIN: Int = 0xDC00
        private const val LOW_SURROGATE_MAX: Int = 0xDFFF

        fun utf8Length(v: String): Int {
            val len = v.length
            var i = 0
            while (i < len && v[i].code < 0x80) {
                i++
            }
            var bytes = i
            while (i < len) {
                val c = v[i].code
                when {
                    c < 0x80 -> {
                        bytes += 1
                        i++
                    }

                    c < 0x800 -> {
                        bytes += 2
                        i++
                    }

                    isSurrogatePair(v, i, c, len) -> {
                        bytes += 4
                        i += 2
                    }

                    else -> {
                        bytes += 3
                        i++
                    }
                }
            }
            return bytes
        }

        private fun isSurrogatePair(v: String, index: Int, high: Int, len: Int): Boolean =
            high in HIGH_SURROGATE_MIN..HIGH_SURROGATE_MAX &&
                index + 1 < len &&
                v[index + 1].code in LOW_SURROGATE_MIN..LOW_SURROGATE_MAX
    }
}
