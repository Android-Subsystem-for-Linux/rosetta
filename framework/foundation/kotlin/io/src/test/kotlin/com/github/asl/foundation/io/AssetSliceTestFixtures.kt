package com.github.asl.foundation.io

import java.io.ByteArrayOutputStream
import java.io.File
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.zip.CRC32
import java.util.zip.Deflater

internal object AssetSliceTestFixtures {
    const val ZIP_STORED = 0
    const val ZIP_DEFLATED = 8

    class ZipSpec(
        val name: String,
        val payload: ByteArray,
        val method: Int = ZIP_STORED,
        val lfhExtraPad: Int = 0,
        val gpFlags: Int = 0,
        val forceZip64Extra: Boolean = false,
    )

    private class WrittenEntry(
        val spec: ZipSpec,
        val nameBytes: ByteArray,
        val lfhOffset: Long,
        val compBytes: ByteArray,
        val crc: Long,
    )

    fun makeErofsPayload(size: Int): ByteArray {
        val bytes = ByteArray(size) { i -> ((i * 73) and 0xFF).toByte() }
        ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN).putInt(1024, 0xe0f5e1e2.toInt())
        bytes[1024 + 12] = 14
        return bytes
    }

    fun wrapElf64Note(
        payload: ByteArray,
        pAlign: Long,
        prependDummyNote: Boolean = false,
    ): ByteArray {
        val noteBytes = buildElfNoteSection(payload.size.toLong(), pAlign, prependDummyNote)
        val headerSize = 16_384
        val out = ByteArray(headerSize + payload.size)
        val buf = ByteBuffer.wrap(out).order(ByteOrder.LITTLE_ENDIAN)
        out[0] = 0x7f
        out[1] = 'E'.code.toByte()
        out[2] = 'L'.code.toByte()
        out[3] = 'F'.code.toByte()
        out[4] = 2 // ELFCLASS64
        out[5] = 1 // ELFDATA2LSB
        out[6] = 1 // EV_CURRENT
        buf.putShort(16, 3) // ET_DYN
        buf.putShort(18, 183) // EM_AARCH64
        buf.putInt(20, 1) // EV_CURRENT
        buf.putLong(32, 64L) // e_phoff
        buf.putShort(52, 64) // e_ehsize
        buf.putShort(54, 56) // e_phentsize
        buf.putShort(56, 1) // e_phnum

        val noteOffset = 128L
        buf.putInt(64, 4) // PT_NOTE
        buf.putInt(68, 4) // PF_R
        buf.putLong(72, noteOffset)
        buf.putLong(80, noteOffset)
        buf.putLong(88, noteOffset)
        buf.putLong(96, noteBytes.size.toLong())
        buf.putLong(104, noteBytes.size.toLong())
        buf.putLong(112, pAlign)

        System.arraycopy(noteBytes, 0, out, noteOffset.toInt(), noteBytes.size)
        System.arraycopy(payload, 0, out, headerSize, payload.size)
        return out
    }

    fun writeZip(
        target: File,
        entries: List<ZipSpec>,
        insertSigningBlock: Boolean,
        comment: ByteArray,
        zip64: Boolean,
        alignStoredTo: Int = 1,
    ) {
        val out = ByteArrayOutputStream()
        val written = entries.map { writeLocalEntry(out, it, zip64, alignStoredTo) }
        if (insertSigningBlock) {
            // 32-byte dummy APK Signing Block between last file entry and Central Directory.
            out.write(ByteArray(16))
            out.write("APK Sig Block 42".toByteArray(Charsets.US_ASCII))
        }
        val cdOffset = out.size().toLong()
        written.forEach { writeCentralDirectoryEntry(out, it, zip64) }
        val cdSize = out.size().toLong() - cdOffset
        writeEocd(out, written.size, cdOffset, cdSize, comment, zip64)
        target.writeBytes(out.toByteArray())
    }

    private fun buildElfNoteSection(
        payloadSize: Long,
        pAlign: Long,
        prependDummyNote: Boolean,
    ): ByteArray {
        val notes = ByteArrayOutputStream()

        fun writeNote(name: ByteArray, type: Int, desc: ByteArray) {
            val hdr = ByteBuffer.allocate(12).order(ByteOrder.LITTLE_ENDIAN)
            hdr.putInt(name.size)
            hdr.putInt(desc.size)
            hdr.putInt(type)
            notes.write(hdr.array())
            notes.write(name)
            notes.write(ByteArray(alignPad(notes.size(), pAlign.toInt())))
            notes.write(desc)
            notes.write(ByteArray(alignPad(notes.size(), pAlign.toInt())))
        }
        if (prependDummyNote) {
            // Length 5 forces distinct offsets between 4-byte and 8-byte alignment.
            writeNote("GNU\u0000\u0000".toByteArray(Charsets.US_ASCII), 3, ByteArray(1))
        }
        val desc = ByteBuffer.allocate(24).order(ByteOrder.LITTLE_ENDIAN).apply {
            putInt(1)
            putInt(16_384)
            putLong(16_384L)
            putLong(payloadSize)
        }.array()
        writeNote("ASL_EROFS\u0000".toByteArray(Charsets.US_ASCII), 0x41534c01, desc)
        return notes.toByteArray()
    }

    private fun writeLocalEntry(
        out: ByteArrayOutputStream,
        spec: ZipSpec,
        zip64: Boolean,
        alignStoredTo: Int,
    ): WrittenEntry {
        val nameBytes = spec.name.toByteArray(Charsets.UTF_8)
        val crc = CRC32().apply { update(spec.payload) }.value
        val compBytes = if (spec.method == ZIP_DEFLATED) deflateRaw(spec.payload) else spec.payload
        val lfhOffset = out.size().toLong()
        var extraLen = spec.lfhExtraPad
        if (spec.method == ZIP_STORED && alignStoredTo > 1) {
            val baseData = lfhOffset + 30L + nameBytes.size + extraLen
            val rem = (baseData % alignStoredTo).toInt()
            if (rem != 0) extraLen += alignStoredTo - rem
        }
        val useDd = (spec.gpFlags and 0x0008) != 0
        val lfh = ByteBuffer.allocate(30).order(ByteOrder.LITTLE_ENDIAN).apply {
            putInt(0x04034b50)
            putShort(if (zip64) 45 else 20)
            putShort(spec.gpFlags.toShort())
            putShort(spec.method.toShort())
            putShort(0)
            putShort(0)
            putInt(if (useDd) 0 else crc.toInt())
            putInt(if (useDd) 0 else compBytes.size)
            putInt(if (useDd) 0 else spec.payload.size)
            putShort(nameBytes.size.toShort())
            putShort(extraLen.toShort())
        }
        out.write(lfh.array())
        out.write(nameBytes)
        out.write(ByteArray(extraLen))
        out.write(compBytes)
        if (useDd) {
            val dd = ByteBuffer.allocate(16).order(ByteOrder.LITTLE_ENDIAN).apply {
                putInt(0x08074b50)
                putInt(crc.toInt())
                putInt(compBytes.size)
                putInt(spec.payload.size)
            }
            out.write(dd.array())
        }
        return WrittenEntry(spec, nameBytes, lfhOffset, compBytes, crc)
    }

    private fun writeCentralDirectoryEntry(
        out: ByteArrayOutputStream,
        item: WrittenEntry,
        zip64: Boolean,
    ) {
        val extra = if (item.spec.forceZip64Extra) {
            ByteBuffer.allocate(28).order(ByteOrder.LITTLE_ENDIAN).apply {
                putShort(0x0001)
                putShort(24)
                putLong(item.spec.payload.size.toLong())
                putLong(item.compBytes.size.toLong())
                putLong(item.lfhOffset)
            }.array()
        } else {
            ByteArray(0)
        }
        val cd = ByteBuffer.allocate(46).order(ByteOrder.LITTLE_ENDIAN).apply {
            putInt(0x02014b50)
            putShort(if (zip64) 45 else 20)
            putShort(if (zip64) 45 else 20)
            putShort(item.spec.gpFlags.toShort())
            putShort(item.spec.method.toShort())
            putShort(0)
            putShort(0)
            putInt(item.crc.toInt())
            putInt(if (item.spec.forceZip64Extra) -1 else item.compBytes.size)
            putInt(if (item.spec.forceZip64Extra) -1 else item.spec.payload.size)
            putShort(item.nameBytes.size.toShort())
            putShort(extra.size.toShort())
            putShort(0)
            putShort(0)
            putShort(0)
            putInt(0)
            putInt(if (item.spec.forceZip64Extra) -1 else item.lfhOffset.toInt())
        }
        out.write(cd.array())
        out.write(item.nameBytes)
        out.write(extra)
    }

    private fun writeEocd(
        out: ByteArrayOutputStream,
        count: Int,
        cdOffset: Long,
        cdSize: Long,
        comment: ByteArray,
        zip64: Boolean,
    ) {
        if (zip64) {
            val zip64EocdOffset = out.size().toLong()
            val z64 = ByteBuffer.allocate(56).order(ByteOrder.LITTLE_ENDIAN).apply {
                putInt(0x06064b50)
                putLong(44L)
                putShort(45)
                putShort(45)
                putInt(0)
                putInt(0)
                putLong(count.toLong())
                putLong(count.toLong())
                putLong(cdSize)
                putLong(cdOffset)
            }
            out.write(z64.array())
            val loc = ByteBuffer.allocate(20).order(ByteOrder.LITTLE_ENDIAN).apply {
                putInt(0x07064b50)
                putInt(0)
                putLong(zip64EocdOffset)
                putInt(1)
            }
            out.write(loc.array())
        }
        val eocd = ByteBuffer.allocate(22).order(ByteOrder.LITTLE_ENDIAN).apply {
            putInt(0x06054b50)
            putShort(0)
            putShort(0)
            putShort(if (zip64) -1 else count.toShort())
            putShort(if (zip64) -1 else count.toShort())
            putInt(if (zip64) -1 else cdSize.toInt())
            putInt(if (zip64) -1 else cdOffset.toInt())
            putShort(comment.size.toShort())
        }
        out.write(eocd.array())
        out.write(comment)
    }

    private fun alignPad(size: Int, align: Int): Int {
        val rem = size % align
        return if (rem == 0) 0 else align - rem
    }

    private fun deflateRaw(bytes: ByteArray): ByteArray {
        val deflater = Deflater(Deflater.DEFAULT_COMPRESSION, true)
        deflater.setInput(bytes)
        deflater.finish()
        val out = ByteArrayOutputStream()
        val buf = ByteArray(4096)
        while (!deflater.finished()) {
            val n = deflater.deflate(buf)
            if (n > 0) out.write(buf, 0, n)
        }
        deflater.end()
        return out.toByteArray()
    }
}
