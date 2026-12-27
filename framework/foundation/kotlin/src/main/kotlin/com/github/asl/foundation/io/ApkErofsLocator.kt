package com.github.asl.foundation.io

import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileNotFoundException
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.channels.FileChannel
import java.nio.file.StandardOpenOption
import java.util.zip.ZipFile

/**
 * Pure-JVM parser mapping logical EROFS image names to `lib/arm64-v8a/libasl.erofs.<dotted>.so`
 * and locating the embedded raw 16 KiB EROFS payload via ZIP/ZIP64 Central Directory + LFH and
 * ELF64 `PT_NOTE` (`ASL_EROFS`).
 */
internal object ApkErofsLocator {
    const val NATIVE_LIB_ABI = "arm64-v8a"
    const val SO_NAME_PREFIX = "libasl.erofs."
    const val SO_NAME_SUFFIX = ".so"
    const val ZIP_STORED = 0
    const val ZIP_DEFLATED = 8

    private const val LOGICAL_SUFFIX = ".erofs"
    private val SEGMENT_PATTERN = Regex("^[A-Za-z0-9_-]+$")
    private const val EROFS_ENTRY_PREFIX = "lib/$NATIVE_LIB_ABI/$SO_NAME_PREFIX"

    private const val EOCD_SIG = 0x06054b50L
    private const val ZIP64_LOCATOR_SIG = 0x07064b50L
    private const val ZIP64_EOCD_SIG = 0x06064b50L
    private const val CD_SIG = 0x02014b50L
    private const val LFH_SIG = 0x04034b50L
    private const val EOCD_MIN_SIZE = 22
    private const val ZIP64_LOCATOR_SIZE = 20
    private const val ZIP64_EOCD_MIN_SIZE = 56
    private const val MAX_ZIP_COMMENT = 65_535
    private const val CD_FIXED_SIZE = 46
    private const val LFH_FIXED_SIZE = 30
    private const val GP_FLAG_ENCRYPTED = 0x0001
    private const val EXTRA_ZIP64_ID = 0x0001

    private const val ELF_HDR_SIZE = 64
    private const val ELF_CLASS_64 = 2
    private const val ELF_DATA_LSB = 1
    private const val ELF_TYPE_DYN = 3
    private const val ELF_MACHINE_AARCH64 = 183
    private const val ELF_PHDR_MIN_SIZE = 56
    private const val PT_NOTE = 4L
    private const val NOTE_TYPE_ASL_EROFS = 0x41534c01L
    private const val NOTE_VERSION = 1L
    private const val EROFS_BLOCK_SIZE = 16_384L
    private const val EROFS_BLKSZBITS_16K = 14
    private const val EROFS_SUPERBLOCK_OFFSET = 1024L
    private const val EROFS_SUPERBLOCK_MIN_BYTES = 128L
    private const val EROFS_MAGIC_V1 = 0xe0f5e1e2L
    private const val MAX_NOTE_BYTES = 1024L * 1024L
    private const val MAX_DEFLATED_HEADER_BYTES = 1024 * 1024
    private const val COPY_BUFFER_BYTES = 64 * 1024
    private val NOTE_NAME_BYTES = "ASL_EROFS\u0000".toByteArray(Charsets.US_ASCII)

    data class CentralDirectory(val offset: Long, val size: Long, val entries: Long)

    data class ZipEntryInfo(
        val method: Int,
        val dataOffset: Long,
        val compSize: Long,
        val uncompSize: Long,
        val crc32: Long,
        val lfhOffset: Long,
    )

    data class ErofsPayloadRange(val offset: Long, val size: Long)

    private interface RandomAccessReader {
        fun read(offset: Long, length: Int): ByteArray
    }

    /** Validates a bijective logical EROFS image name (no dots inside path stems). */
    fun validateImageName(imageName: String) {
        require(imageName.endsWith(LOGICAL_SUFFIX)) {
            "EROFS image name must end with $LOGICAL_SUFFIX: $imageName"
        }
        val stem = imageName.removeSuffix(LOGICAL_SUFFIX)
        require(stem.isNotEmpty()) { "EROFS image name stem is empty: $imageName" }
        for (segment in stem.split('/')) {
            require(SEGMENT_PATTERN.matches(segment)) {
                "Invalid EROFS image name segment '$segment' in '$imageName'"
            }
        }
    }

    fun soFileName(imageName: String): String {
        validateImageName(imageName)
        val dotted = imageName.removeSuffix(LOGICAL_SUFFIX).replace('/', '.')
        return "$SO_NAME_PREFIX$dotted$SO_NAME_SUFFIX"
    }

    fun apkEntryName(imageName: String): String = "lib/$NATIVE_LIB_ABI/${soFileName(imageName)}"

    /** Returns all `lib/arm64-v8a/libasl.erofs.*.so` entry names in [apkFile]. */
    @Throws(IOException::class)
    fun scanErofsEntries(apkFile: File): Set<String> {
        FileChannel.open(apkFile.toPath(), StandardOpenOption.READ).use { channel ->
            val fileSize = channel.size()
            val cd = findCentralDirectory(channel, fileSize)
            val result = LinkedHashSet<String>()
            forEachCentralDirectoryEntry(channel, cd) { nameBytes, _, _ ->
                if (nameBytes.size > EROFS_ENTRY_PREFIX.length + SO_NAME_SUFFIX.length) {
                    val name = nameBytes.toString(Charsets.UTF_8)
                    if (name.startsWith(EROFS_ENTRY_PREFIX) && name.endsWith(SO_NAME_SUFFIX)) {
                        result.add(name)
                    }
                }
                true
            }
            return result
        }
    }

    @Throws(IOException::class)
    fun findZipEntry(channel: FileChannel, fileSize: Long, entryName: String): ZipEntryInfo? {
        val targetBytes = entryName.toByteArray(Charsets.UTF_8)
        val cd = findCentralDirectory(channel, fileSize)
        var found: ZipEntryInfo? = null
        forEachCentralDirectoryEntry(channel, cd) { nameBytes, header, extraPos ->
            if (!nameBytes.contentEquals(targetBytes)) return@forEachCentralDirectoryEntry true
            found = parseMatchedZipEntry(channel, cd.offset, entryName, header, extraPos)
            false
        }
        return found
    }

    @Throws(IOException::class)
    fun parseErofsElfNote(
        channel: FileChannel,
        entryOffset: Long,
        entrySize: Long,
    ): ErofsPayloadRange = parseErofsElfNote(
        reader = object : RandomAccessReader {
            override fun read(offset: Long, length: Int): ByteArray {
                val abs = checkedAdd(entryOffset, offset, "ELF read offset")
                return readFully(channel, abs, length)
            }
        },
        entrySize = entrySize,
    )

    @Throws(IOException::class)
    fun readDeflatedErofsHeader(apkFile: File, entryName: String): ErofsPayloadRange {
        ZipFile(apkFile).use { zip ->
            val entry = zip.getEntry(entryName)
                ?: throw FileNotFoundException("Entry $entryName missing from ${apkFile.path}")
            val entrySize = entry.size
            if (entrySize < ELF_HDR_SIZE.toLong()) {
                throw IOException("Entry $entryName has invalid uncompressed size: $entrySize")
            }
            zip.getInputStream(entry).use { input ->
                val prefix = readDeflatedPrefix(input, entrySize, entryName)
                return parseErofsElfNote(
                    reader = object : RandomAccessReader {
                        override fun read(offset: Long, length: Int): ByteArray {
                            val end = checkedAdd(offset, length.toLong(), "deflated ELF read")
                            if (end > prefix.size.toLong()) {
                                throw IOException("Truncated deflated ELF header in $entryName")
                            }
                            return prefix.copyOfRange(offset.toInt(), end.toInt())
                        }
                    },
                    entrySize = entrySize,
                )
            }
        }
    }

    @Throws(IOException::class)
    fun extractStoredPayload(
        apkFile: File,
        entry: ZipEntryInfo,
        payload: ErofsPayloadRange,
        destTemp: File,
    ): Long {
        val absOffset = checkedAdd(entry.dataOffset, payload.offset, "stored payload offset")
        return copyFileSlice(apkFile, absOffset, payload.size, destTemp, "stored:$apkFile")
    }

    @Throws(IOException::class)
    fun extractFilePayload(soFile: File, payload: ErofsPayloadRange, destTemp: File): Long =
        copyFileSlice(soFile, payload.offset, payload.size, destTemp, soFile.path)

    @Throws(IOException::class)
    fun extractDeflatedPayload(
        apkFile: File,
        entryName: String,
        payload: ErofsPayloadRange,
        destTemp: File,
    ): Long {
        ZipFile(apkFile).use { zip ->
            val entry = zip.getEntry(entryName)
                ?: throw FileNotFoundException("Entry $entryName missing from ${apkFile.path}")
            zip.getInputStream(entry).use { input ->
                skipExact(input, payload.offset, entryName)
                FileOutputStream(destTemp).use { output ->
                    val buffer = ByteArray(COPY_BUFFER_BYTES)
                    var copied = 0L
                    while (copied < payload.size) {
                        val toRead = minOf(buffer.size.toLong(), payload.size - copied).toInt()
                        val n = input.read(buffer, 0, toRead)
                        if (n <= 0) {
                            throw IOException(
                                "Short inflate for $entryName at $copied/${payload.size}",
                            )
                        }
                        output.write(buffer, 0, n)
                        copied += n.toLong()
                    }
                    return copied
                }
            }
        }
    }

    private fun readDeflatedPrefix(
        input: InputStream,
        entrySize: Long,
        entryName: String,
    ): ByteArray {
        val out = ByteArrayOutputStream(COPY_BUFFER_BYTES)

        fun ensureBuffered(needed: Long) {
            if (needed > MAX_DEFLATED_HEADER_BYTES.toLong()) {
                throw IOException(
                    "ELF/EROFS header in $entryName exceeds $MAX_DEFLATED_HEADER_BYTES B",
                )
            }
            if (needed > entrySize) {
                throw IOException("Truncated ELF/EROFS header in $entryName ($needed > $entrySize)")
            }
            val missing = (needed - out.size().toLong()).toInt()
            if (missing <= 0) return
            val buf = ByteArray(missing)
            var done = 0
            while (done < missing) {
                val n = input.read(buf, done, missing - done)
                if (n <= 0) {
                    throw IOException("Unexpected EOF reading header of $entryName")
                }
                done += n
            }
            out.write(buf, 0, done)
        }

        ensureBuffered(ELF_HDR_SIZE.toLong())
        val (ePhoff, ePhentsize, ePhnum) = validateElf64Header(out.toByteArray())
        val phTableSize = checkedMul(ePhnum.toLong(), ePhentsize.toLong(), "phdr table size")
        ensureBuffered(checkedAdd(ePhoff, phTableSize, "phdr table end"))
        val phBytes = out.toByteArray()
        val phBuf = wrapLE(phBytes)
        var maxHeaderEnd = phBytes.size.toLong()
        for (i in 0 until ePhnum) {
            val base = (ePhoff + i.toLong() * ePhentsize.toLong()).toInt()
            if (phBuf.getU32LE(base) != PT_NOTE) continue
            val pOffset = phBuf.getU63LE(base + 8)
            val pFilesz = phBuf.getU63LE(base + 32)
            val noteEnd = checkedAdd(pOffset, pFilesz, "PT_NOTE end")
            ensureBuffered(noteEnd)
            val payloadRange = tryFindNotePayload(
                reader = object : RandomAccessReader {
                    override fun read(offset: Long, length: Int): ByteArray {
                        val all = out.toByteArray()
                        val end = checkedAdd(offset, length.toLong(), "deflated note read")
                        if (end > all.size.toLong()) {
                            throw IOException("Truncated PT_NOTE in $entryName")
                        }
                        return all.copyOfRange(offset.toInt(), end.toInt())
                    }
                },
                entrySize = entrySize,
                pOffset = pOffset,
                pFilesz = pFilesz,
                pAlign = phBuf.getU63LE(base + 48),
                verifySuperblock = false,
            )
            if (payloadRange != null) {
                val sbEnd = checkedAdd(
                    checkedAdd(payloadRange.offset, EROFS_SUPERBLOCK_OFFSET, "sb offset"),
                    EROFS_SUPERBLOCK_MIN_BYTES,
                    "sb end",
                )
                maxHeaderEnd = maxOf(maxHeaderEnd, sbEnd)
                ensureBuffered(maxHeaderEnd)
                return out.toByteArray()
            }
        }
        throw IOException("Missing ASL_EROFS PT_NOTE in $entryName")
    }

    private data class ElfHeaderInfo(val phoff: Long, val phentsize: Int, val phnum: Int)

    private fun validateElf64Header(ehdrBytes: ByteArray): ElfHeaderInfo {
        if (ehdrBytes[0] != 0x7f.toByte() ||
            ehdrBytes[1] != 'E'.code.toByte() ||
            ehdrBytes[2] != 'L'.code.toByte() ||
            ehdrBytes[3] != 'F'.code.toByte()
        ) {
            throw IOException("Invalid ELF magic")
        }
        if ((ehdrBytes[4].toInt() and 0xFF) != ELF_CLASS_64 ||
            (ehdrBytes[5].toInt() and 0xFF) != ELF_DATA_LSB
        ) {
            throw IOException("Expected little-endian ELF64")
        }
        val ehdr = wrapLE(ehdrBytes)
        val eType = ehdr.getU16LE(16)
        val eMachine = ehdr.getU16LE(18)
        if (eType != ELF_TYPE_DYN || eMachine != ELF_MACHINE_AARCH64) {
            throw IOException("Expected ET_DYN EM_AARCH64 ELF64, got type=$eType machine=$eMachine")
        }
        val ePhoff = ehdr.getU63LE(32)
        val ePhentsize = ehdr.getU16LE(54)
        val ePhnum = ehdr.getU16LE(56)
        if (ePhentsize < ELF_PHDR_MIN_SIZE || ePhnum == 0) {
            throw IOException("Invalid ELF64 program header table: size=$ePhentsize count=$ePhnum")
        }
        return ElfHeaderInfo(ePhoff, ePhentsize, ePhnum)
    }

    private fun parseErofsElfNote(reader: RandomAccessReader, entrySize: Long): ErofsPayloadRange {
        if (entrySize < ELF_HDR_SIZE.toLong()) {
            throw IOException("ELF entry too small: $entrySize")
        }
        val (ePhoff, ePhentsize, ePhnum) = validateElf64Header(reader.read(0L, ELF_HDR_SIZE))
        val phTableSize = checkedMul(ePhnum.toLong(), ePhentsize.toLong(), "phdr table size")
        if (checkedAdd(ePhoff, phTableSize, "phdr table end") > entrySize) {
            throw IOException("ELF64 program header table exceeds entry bounds")
        }
        for (i in 0 until ePhnum) {
            val phOff = ePhoff + i.toLong() * ePhentsize.toLong()
            val phdr = wrapLE(reader.read(phOff, ELF_PHDR_MIN_SIZE))
            if (phdr.getU32LE(0) != PT_NOTE) continue
            val pOffset = phdr.getU63LE(8)
            val pFilesz = phdr.getU63LE(32)
            val pAlign = phdr.getU63LE(48)
            val found = tryFindNotePayload(
                reader = reader,
                entrySize = entrySize,
                pOffset = pOffset,
                pFilesz = pFilesz,
                pAlign = pAlign,
                verifySuperblock = true,
            )
            if (found != null) return found
        }
        throw IOException("Missing ASL_EROFS PT_NOTE in ELF64 wrapper")
    }

    private fun tryFindNotePayload(
        reader: RandomAccessReader,
        entrySize: Long,
        pOffset: Long,
        pFilesz: Long,
        pAlign: Long,
        verifySuperblock: Boolean,
    ): ErofsPayloadRange? {
        if (pFilesz < 12L || pFilesz > MAX_NOTE_BYTES) {
            throw IOException("Invalid PT_NOTE size: $pFilesz")
        }
        if (checkedAdd(pOffset, pFilesz, "PT_NOTE end") > entrySize) {
            throw IOException("PT_NOTE exceeds ELF entry bounds")
        }
        val align = if (pAlign == 8L) 8L else 4L
        val noteBytes = reader.read(pOffset, pFilesz.toInt())
        val noteBuf = wrapLE(noteBytes)
        var cursor = 0L
        while (cursor + 12L <= pFilesz) {
            val namesz = noteBuf.getU32LE(cursor.toInt())
            val descsz = noteBuf.getU32LE(cursor.toInt() + 4)
            val ntype = noteBuf.getU32LE(cursor.toInt() + 8)
            val nameStart = cursor + 12L
            val nameEnd = checkedAdd(nameStart, namesz, "note name end")
            val descStart = checkedAdd(nameStart, alignUp(namesz, align), "note desc start")
            val descEnd = checkedAdd(descStart, descsz, "note desc end")
            if (nameEnd > pFilesz || descEnd > pFilesz) {
                throw IOException("Truncated PT_NOTE record")
            }
            if (ntype == NOTE_TYPE_ASL_EROFS &&
                namesz == NOTE_NAME_BYTES.size.toLong() &&
                sliceEquals(noteBytes, nameStart.toInt(), NOTE_NAME_BYTES)
            ) {
                if (descsz < 24L) {
                    throw IOException("ASL_EROFS note desc too small: $descsz")
                }
                val d = descStart.toInt()
                val version = noteBuf.getU32LE(d)
                val blockSize = noteBuf.getU32LE(d + 4)
                val payloadOffset = noteBuf.getU63LE(d + 8)
                val payloadSize = noteBuf.getU63LE(d + 16)
                if (version != NOTE_VERSION || blockSize != EROFS_BLOCK_SIZE) {
                    throw IOException(
                        "Unsupported ASL_EROFS note: version=$version blockSize=$blockSize",
                    )
                }
                if (payloadSize < EROFS_SUPERBLOCK_OFFSET + EROFS_SUPERBLOCK_MIN_BYTES) {
                    throw IOException("EROFS payload too small: $payloadSize")
                }
                if (checkedAdd(payloadOffset, payloadSize, "EROFS payload end") > entrySize) {
                    throw IOException(
                        "EROFS payload [$payloadOffset..+$payloadSize] exceeds $entrySize",
                    )
                }
                if (verifySuperblock) {
                    val sbOffset = checkedAdd(payloadOffset, EROFS_SUPERBLOCK_OFFSET, "sb offset")
                    val sbBytes = reader.read(sbOffset, 16)
                    val sb = wrapLE(sbBytes)
                    val magic = sb.getU32LE(0)
                    val blkszbits = sbBytes[12].toInt() and 0xFF
                    if (magic != EROFS_MAGIC_V1 || blkszbits != EROFS_BLKSZBITS_16K) {
                        throw IOException(
                            "Invalid EROFS superblock: magic=0x${magic.toString(16)} " +
                                "blkszbits=$blkszbits",
                        )
                    }
                }
                return ErofsPayloadRange(payloadOffset, payloadSize)
            }
            val next = checkedAdd(descStart, alignUp(descsz, align), "note next offset")
            if (next <= cursor) throw IOException("PT_NOTE cursor stalled")
            cursor = next
        }
        return null
    }

    private fun findCentralDirectory(channel: FileChannel, fileSize: Long): CentralDirectory {
        if (fileSize < EOCD_MIN_SIZE.toLong()) {
            throw IOException("File too small to be a ZIP archive: $fileSize")
        }
        val tailLen = minOf(fileSize, (EOCD_MIN_SIZE + MAX_ZIP_COMMENT).toLong()).toInt()
        val tailStart = fileSize - tailLen.toLong()
        val tailBytes = readFully(channel, tailStart, tailLen)
        val tailBuf = wrapLE(tailBytes)
        for (i in tailLen - EOCD_MIN_SIZE downTo 0) {
            if (tailBuf.getU32LE(i) != EOCD_SIG) continue
            val commentLen = tailBuf.getU16LE(i + 20)
            if (i + EOCD_MIN_SIZE + commentLen != tailLen) continue

            val eocdPos = tailStart + i.toLong()
            val diskNo = tailBuf.getU16LE(i + 4)
            val cdDisk = tailBuf.getU16LE(i + 6)
            val entriesDisk = tailBuf.getU16LE(i + 8)
            val entriesTotal = tailBuf.getU16LE(i + 10)
            val cdSize32 = tailBuf.getU32LE(i + 12)
            val cdOffset32 = tailBuf.getU32LE(i + 16)
            val hasSentinel = diskNo == 0xFFFF ||
                cdDisk == 0xFFFF ||
                entriesDisk == 0xFFFF ||
                entriesTotal == 0xFFFF ||
                cdSize32 == 0xFFFF_FFFFL ||
                cdOffset32 == 0xFFFF_FFFFL

            val zip64Loc = if (eocdPos >= ZIP64_LOCATOR_SIZE.toLong()) {
                val locOffset = eocdPos - ZIP64_LOCATOR_SIZE.toLong()
                val locBytes = readFully(channel, locOffset, ZIP64_LOCATOR_SIZE)
                val locBuf = wrapLE(locBytes)
                if (locBuf.getU32LE(0) == ZIP64_LOCATOR_SIG) locOffset to locBuf else null
            } else {
                null
            }
            if (zip64Loc != null) {
                return parseZip64CentralDirectory(channel, zip64Loc.first, zip64Loc.second)
            }
            if (hasSentinel) {
                throw IOException("ZIP64 sentinel present without ZIP64 EOCD locator")
            }
            if (diskNo != 0 || cdDisk != 0 || entriesDisk != entriesTotal) continue
            if (cdOffset32 > eocdPos || cdSize32 > eocdPos - cdOffset32) continue
            if (entriesTotal > 0 &&
                (
                    cdSize32 < 4L ||
                        wrapLE(readFully(channel, cdOffset32, 4)).getU32LE(0) != CD_SIG
                    )
            ) {
                continue
            }
            return CentralDirectory(cdOffset32, cdSize32, entriesTotal.toLong())
        }
        throw IOException("ZIP End of Central Directory not found")
    }

    private fun parseZip64CentralDirectory(
        channel: FileChannel,
        locatorOffset: Long,
        locBuf: ByteBuffer,
    ): CentralDirectory {
        val eocdDisk = locBuf.getU32LE(4)
        val zip64EocdOffset = locBuf.getU63LE(8)
        val totalDisks = locBuf.getU32LE(16)
        if (eocdDisk != 0L || totalDisks != 1L) {
            throw IOException("Multi-disk ZIP64 archives are not supported")
        }
        val zip64End = checkedAdd(zip64EocdOffset, ZIP64_EOCD_MIN_SIZE.toLong(), "ZIP64 EOCD end")
        if (zip64End > locatorOffset) {
            throw IOException("ZIP64 EOCD offset out of bounds: $zip64EocdOffset")
        }
        val rec = wrapLE(readFully(channel, zip64EocdOffset, ZIP64_EOCD_MIN_SIZE))
        if (rec.getU32LE(0) != ZIP64_EOCD_SIG) {
            throw IOException("Invalid ZIP64 EOCD signature")
        }
        val sizeOfRecord = rec.getU63LE(4)
        if (sizeOfRecord < 44L) {
            throw IOException("Invalid ZIP64 EOCD record size: $sizeOfRecord")
        }
        val diskNo = rec.getU32LE(16)
        val cdDisk = rec.getU32LE(20)
        val entriesDisk = rec.getU63LE(24)
        val entriesTotal = rec.getU63LE(32)
        val cdSize = rec.getU63LE(40)
        val cdOffset = rec.getU63LE(48)
        if (diskNo != 0L || cdDisk != 0L || entriesDisk != entriesTotal) {
            throw IOException("Multi-disk ZIP64 Central Directory is not supported")
        }
        if (cdOffset > zip64EocdOffset || cdSize > zip64EocdOffset - cdOffset) {
            throw IOException("ZIP64 Central Directory exceeds archive bounds")
        }
        return CentralDirectory(cdOffset, cdSize, entriesTotal)
    }

    private fun forEachCentralDirectoryEntry(
        channel: FileChannel,
        cd: CentralDirectory,
        visitor: (nameBytes: ByteArray, header: ByteBuffer, extraPos: Long) -> Boolean,
    ) {
        val cdEnd = checkedAdd(cd.offset, cd.size, "CD end")
        var pos = cd.offset
        var count = 0L
        while (count < cd.entries) {
            if (checkedAdd(pos, CD_FIXED_SIZE.toLong(), "CD entry header") > cdEnd) {
                throw IOException("Truncated ZIP Central Directory entry at $pos")
            }
            val header = wrapLE(readFully(channel, pos, CD_FIXED_SIZE))
            if (header.getU32LE(0) != CD_SIG) {
                throw IOException("Invalid Central Directory signature at $pos")
            }
            val nameLen = header.getU16LE(28)
            val extraLen = header.getU16LE(30)
            val commentLen = header.getU16LE(32)
            val namePos = pos + CD_FIXED_SIZE.toLong()
            val extraPos = namePos + nameLen.toLong()
            val entryEnd = extraPos + extraLen.toLong() + commentLen.toLong()
            if (entryEnd > cdEnd) {
                throw IOException("ZIP Central Directory entry extends past CD end")
            }
            val nameBytes = if (nameLen == 0) ByteArray(0) else readFully(channel, namePos, nameLen)
            if (!visitor(nameBytes, header, extraPos)) return
            pos = entryEnd
            count++
        }
    }

    private fun parseMatchedZipEntry(
        channel: FileChannel,
        cdOffset: Long,
        entryName: String,
        header: ByteBuffer,
        extraPos: Long,
    ): ZipEntryInfo {
        val gpFlags = header.getU16LE(8)
        if (gpFlags and GP_FLAG_ENCRYPTED != 0) {
            throw IOException("Encrypted ZIP entry is not supported: $entryName")
        }
        val method = header.getU16LE(10)
        val crc32 = header.getU32LE(16)
        var compSize = header.getU32LE(20)
        var uncompSize = header.getU32LE(24)
        val extraLen = header.getU16LE(30)
        var diskStart = header.getU16LE(34).toLong()
        var lfhOffset = header.getU32LE(42)

        val needsZip64 = uncompSize == 0xFFFF_FFFFL ||
            compSize == 0xFFFF_FFFFL ||
            lfhOffset == 0xFFFF_FFFFL ||
            diskStart == 0xFFFFL
        if (needsZip64) {
            val extraBytes = readFully(channel, extraPos, extraLen)
            val extra = parseZip64ExtraField(extraBytes, uncompSize, compSize, lfhOffset, diskStart)
            uncompSize = extra.uncompSize
            compSize = extra.compSize
            lfhOffset = extra.lfhOffset
            diskStart = extra.diskStart
        }
        if (diskStart != 0L) {
            throw IOException("Multi-disk ZIP entry is not supported: $entryName")
        }
        if (checkedAdd(lfhOffset, LFH_FIXED_SIZE.toLong(), "LFH end") > cdOffset) {
            throw IOException("LFH offset out of bounds for $entryName: $lfhOffset")
        }
        val lfh = wrapLE(readFully(channel, lfhOffset, LFH_FIXED_SIZE))
        if (lfh.getU32LE(0) != LFH_SIG) {
            throw IOException("Invalid Local File Header signature for $entryName")
        }
        val lfhNameLen = lfh.getU16LE(26)
        val lfhExtraLen = lfh.getU16LE(28)
        val dataOffset =
            lfhOffset + LFH_FIXED_SIZE.toLong() + lfhNameLen.toLong() + lfhExtraLen.toLong()
        if (dataOffset > cdOffset || compSize > cdOffset - dataOffset) {
            throw IOException("ZIP entry data exceeds archive bounds for $entryName")
        }
        if (method == ZIP_STORED && compSize != uncompSize) {
            throw IOException(
                "ZIP_STORED entry $entryName has compSize=$compSize != uncompSize=$uncompSize",
            )
        }
        return ZipEntryInfo(
            method = method,
            dataOffset = dataOffset,
            compSize = compSize,
            uncompSize = uncompSize,
            crc32 = crc32,
            lfhOffset = lfhOffset,
        )
    }

    private data class Zip64Extra(
        val uncompSize: Long,
        val compSize: Long,
        val lfhOffset: Long,
        val diskStart: Long,
    )

    private fun parseZip64ExtraField(
        extraBytes: ByteArray,
        rawUncompSize: Long,
        rawCompSize: Long,
        rawLfhOffset: Long,
        rawDiskStart: Long,
    ): Zip64Extra {
        val buf = wrapLE(extraBytes)
        var off = 0
        while (off + 4 <= extraBytes.size) {
            val id = buf.getU16LE(off)
            val dataSize = buf.getU16LE(off + 2)
            val dataStart = off + 4
            val dataEnd = dataStart + dataSize
            if (dataEnd > extraBytes.size) {
                throw IOException("Truncated ZIP extra field 0x${id.toString(16)}")
            }
            if (id == EXTRA_ZIP64_ID) {
                var cur = dataStart
                var uncomp = rawUncompSize
                var comp = rawCompSize
                var lfh = rawLfhOffset
                var disk = rawDiskStart
                if (uncomp == 0xFFFF_FFFFL) {
                    if (cur + 8 > dataEnd) throw IOException("Truncated ZIP64 uncompSize")
                    uncomp = buf.getU63LE(cur)
                    cur += 8
                }
                if (comp == 0xFFFF_FFFFL) {
                    if (cur + 8 > dataEnd) throw IOException("Truncated ZIP64 compSize")
                    comp = buf.getU63LE(cur)
                    cur += 8
                }
                if (lfh == 0xFFFF_FFFFL) {
                    if (cur + 8 > dataEnd) throw IOException("Truncated ZIP64 lfhOffset")
                    lfh = buf.getU63LE(cur)
                    cur += 8
                }
                if (disk == 0xFFFFL) {
                    if (cur + 4 > dataEnd) throw IOException("Truncated ZIP64 diskStart")
                    disk = buf.getU32LE(cur)
                }
                return Zip64Extra(uncomp, comp, lfh, disk)
            }
            off = dataEnd
        }
        throw IOException("Missing ZIP64 0x0001 extra field for sentinel CD values")
    }

    private fun copyFileSlice(
        srcFile: File,
        startOffset: Long,
        length: Long,
        destTemp: File,
        label: String,
    ): Long {
        FileChannel.open(srcFile.toPath(), StandardOpenOption.READ).use { src ->
            FileOutputStream(destTemp).use { output ->
                val dst = output.channel
                var copied = 0L
                while (copied < length) {
                    val n = src.transferTo(startOffset + copied, length - copied, dst)
                    if (n <= 0L) {
                        throw IOException("Short transfer for $label at $copied/$length")
                    }
                    copied += n
                }
                return copied
            }
        }
    }

    private fun skipExact(input: InputStream, bytes: Long, label: String) {
        var remaining = bytes
        val discard = ByteArray(minOf(COPY_BUFFER_BYTES.toLong(), remaining).toInt())
        while (remaining > 0L) {
            val n = input.read(discard, 0, minOf(discard.size.toLong(), remaining).toInt())
            if (n <= 0) {
                throw IOException("Unexpected EOF skipping $label ($remaining bytes left)")
            }
            remaining -= n.toLong()
        }
    }

    private fun readFully(channel: FileChannel, offset: Long, length: Int): ByteArray {
        val bytes = ByteArray(length)
        val buf = ByteBuffer.wrap(bytes)
        var pos = offset
        while (buf.hasRemaining()) {
            val n = channel.read(buf, pos)
            if (n <= 0) {
                throw IOException("Unexpected EOF reading offset=$pos len=$length")
            }
            pos += n.toLong()
        }
        return bytes
    }

    private fun sliceEquals(haystack: ByteArray, start: Int, expected: ByteArray): Boolean {
        for (i in expected.indices) {
            if (haystack[start + i] != expected[i]) return false
        }
        return true
    }

    private fun alignUp(value: Long, alignment: Long): Long {
        val mask = alignment - 1L
        val sum = checkedAdd(value, mask, "alignment overflow")
        return sum and mask.inv()
    }

    private fun checkedAdd(a: Long, b: Long, label: String): Long {
        if (a < 0L || b < 0L || a > Long.MAX_VALUE - b) {
            throw IOException("$label overflow: $a + $b")
        }
        return a + b
    }

    private fun checkedMul(a: Long, b: Long, label: String): Long {
        if (a < 0L || b < 0L || (b != 0L && a > Long.MAX_VALUE / b)) {
            throw IOException("$label overflow: $a * $b")
        }
        return a * b
    }

    private fun wrapLE(bytes: ByteArray): ByteBuffer =
        ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)

    private fun ByteBuffer.getU16LE(pos: Int): Int = getShort(pos).toInt() and 0xFFFF

    private fun ByteBuffer.getU32LE(pos: Int): Long = getInt(pos).toLong() and 0xFFFF_FFFFL

    private fun ByteBuffer.getU63LE(pos: Int): Long {
        val value = getLong(pos)
        if (value < 0L) {
            throw IOException("64-bit unsigned value overflows signed Long: $value")
        }
        return value
    }
}
