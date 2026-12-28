package com.github.asl.foundation.io

import java.io.ByteArrayOutputStream
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.file.Files
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * End-to-end host Linux JVM tests exercising [Elf64Inspector] + UniFFI +
 * `libasl.foundation.jni.so` (`goblin`).
 */
class Elf64InspectorJvmTest {
    @Test
    fun inspectsValidAlignedUnalignedAndRejectedInputs() {
        val dir = Files.createTempDirectory("asl-elf-inspect-jvm-")
        try {
            val alignedSo = dir.resolve("libvulkan_aligned.so").toFile()
            val alignedBytes = buildSyntheticAarch64Elf(loadAlign = 16_384L)
            alignedSo.writeBytes(alignedBytes)

            val info = Elf64Inspector.inspectSharedLibrary(
                file = alignedSo,
                requiredExports = listOf("vk_icdGetInstanceProcAddr", "vk_weak_fn"),
            )
            assertEquals(alignedBytes.size.toLong(), info.fileSize)
            assertEquals(16_384L, info.minLoadAlign)
            assertTrue(info.is16KbAligned)
            assertEquals("libvulkan.test.so", info.soname)
            assertEquals(listOf("liblog.so"), info.neededLibraries)
            assertEquals(emptyList<String>(), info.missingExports)

            val missing = Elf64Inspector.inspectSharedLibrary(
                file = alignedSo,
                requiredExports = listOf("vk_absent", "vk_local_fn", "vk_icdGetInstanceProcAddr"),
            )
            assertEquals(listOf("vk_absent", "vk_local_fn"), missing.missingExports)

            val unalignedSo = dir.resolve("libvulkan_4k.so").toFile()
            unalignedSo.writeBytes(buildSyntheticAarch64Elf(loadAlign = 4_096L))
            val unalignedInfo = Elf64Inspector.inspectSharedLibrary(unalignedSo)
            assertEquals(4_096L, unalignedInfo.minLoadAlign)
            assertFalse(unalignedInfo.is16KbAligned)

            val badElf = dir.resolve("bad.so").toFile()
            badElf.writeBytes("not-an-elf".toByteArray())
            assertThrows(IOException::class.java) {
                Elf64Inspector.inspectSharedLibrary(badElf)
            }
            assertThrows(IllegalArgumentException::class.java) {
                Elf64Inspector.inspectSharedLibrary(dir.toFile())
            }
            assertThrows(IOException::class.java) {
                Elf64Inspector.inspectSharedLibrary(dir.resolve("missing.so").toFile())
            }
        } finally {
            dir.toFile().deleteRecursively()
        }
    }

    private fun buildSyntheticAarch64Elf(loadAlign: Long): ByteArray {
        val strtabBuf = ByteArrayOutputStream().apply { write(0) }

        fun addStr(text: String): Int {
            val offset = strtabBuf.size()
            strtabBuf.write(text.toByteArray())
            strtabBuf.write(0)
            return offset
        }
        val sonameOff = addStr("libvulkan.test.so")
        val neededOff = addStr("liblog.so")
        val globalSymOff = addStr("vk_icdGetInstanceProcAddr")
        val weakSymOff = addStr("vk_weak_fn")
        val localSymOff = addStr("vk_local_fn")
        val strtab = strtabBuf.toByteArray()

        val strtabOff = 64 + 2 * 56
        val symtabOff = (strtabOff + strtab.size + 7) and 7.inv()
        val symCount = 4
        val hashOff = (symtabOff + symCount * 24 + 3) and 3.inv()
        val dynOff = (hashOff + (2 + 1 + symCount) * 4 + 7) and 7.inv()
        val dynEntries = listOf(
            5L to strtabOff.toLong(), // DT_STRTAB
            10L to strtab.size.toLong(), // DT_STRSZ
            6L to symtabOff.toLong(), // DT_SYMTAB
            11L to 24L, // DT_SYMENT
            4L to hashOff.toLong(), // DT_HASH
            14L to sonameOff.toLong(), // DT_SONAME
            1L to neededOff.toLong(), // DT_NEEDED
            0L to 0L, // DT_NULL
        )
        val total = dynOff + dynEntries.size * 16
        val buf = ByteBuffer.allocate(total).order(ByteOrder.LITTLE_ENDIAN)
        buf.put(byteArrayOf(0x7F, 'E'.code.toByte(), 'L'.code.toByte(), 'F'.code.toByte(), 2, 1, 1))
        buf.putShort(16, 3) // ET_DYN
        buf.putShort(18, 183) // EM_AARCH64
        buf.putInt(20, 1)
        buf.putLong(32, 64L)
        buf.putShort(52, 64)
        buf.putShort(54, 56)
        buf.putShort(56, 2)
        buf.putShort(58, 64)
        putPhdr(buf, 64, 1, 5, 0L, total.toLong(), loadAlign)
        putPhdr(buf, 64 + 56, 2, 4, dynOff.toLong(), (dynEntries.size * 16).toLong(), 8L)
        buf.position(strtabOff)
        buf.put(strtab)
        putSym(buf, symtabOff + 24, globalSymOff, 0x12, 1)
        putSym(buf, symtabOff + 48, weakSymOff, 0x22, 1)
        putSym(buf, symtabOff + 72, localSymOff, 0x02, 1)
        buf.putInt(hashOff, 1)
        buf.putInt(hashOff + 4, symCount)
        buf.putInt(hashOff + 8, 1)
        dynEntries.forEachIndexed { idx, (tag, value) ->
            buf.putLong(dynOff + idx * 16, tag)
            buf.putLong(dynOff + idx * 16 + 8, value)
        }
        return buf.array()
    }

    private fun putPhdr(
        buf: ByteBuffer,
        at: Int,
        type: Int,
        flags: Int,
        off: Long,
        size: Long,
        align: Long,
    ) {
        buf.putInt(at, type)
        buf.putInt(at + 4, flags)
        buf.putLong(at + 8, off)
        buf.putLong(at + 16, off)
        buf.putLong(at + 24, off)
        buf.putLong(at + 32, size)
        buf.putLong(at + 40, size)
        buf.putLong(at + 48, align)
    }

    private fun putSym(buf: ByteBuffer, at: Int, nameOff: Int, info: Int, shndx: Short) {
        buf.putInt(at, nameOff)
        buf.put(at + 4, info.toByte())
        buf.putShort(at + 6, shndx)
        buf.putLong(at + 8, 0x1000L)
    }
}
