package buildtools.apk

import buildtools.common.ArgParser
import buildtools.common.BridgeSupport
import com.android.apksig.ApkSigner
import com.android.apksig.ApkVerifier
import com.android.apksig.KeyConfig
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.security.MessageDigest
import java.security.cert.X509Certificate
import java.util.Locale
import java.util.jar.JarFile
import java.util.zip.ZipEntry

/**
 * Post-build local/CI artifact re-signer for APKs (v2+v3, v1 disabled, 16 KB `.so` alignment
 * preserved) and AABs (v1 JAR signature only, stripping prior debug signatures).
 *
 * Designed to run outside Bazel/RBE with zero Android SDK binary dependency, reading passwords
 * from environment variables and immediately self-verifying every signed output.
 */
object ApkResignerMain {
    private const val ELF_PAGE_ALIGNMENT = 16384
    private const val DEX_ALIGNMENT = 4L
    private const val V2_MIN_SDK = 24
    private const val V2_MAX_SDK = 27
    private const val EOCD_MIN_SIZE = 22
    private const val EOCD_MAX_SEARCH = 65535 + EOCD_MIN_SIZE
    private const val EOCD_SIGNATURE = 0x06054b50
    private const val CD_SIGNATURE = 0x02014b50
    private const val LFH_SIGNATURE = 0x04034b50
    private const val CD_HEADER_SIZE = 46
    private const val LFH_HEADER_SIZE = 30

    private data class CliConfig(
        val keystore: Path,
        val keyAlias: String,
        val storePass: String,
        val keyPass: String,
        val minSdk: Int,
        val apks: List<Pair<Path, Path>>,
        val aabs: List<Pair<Path, Path>>,
    )

    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val cfg = parseArgs(rawArgs)
        val signing = BridgeSupport.loadSigningKey(
            cfg.keystore,
            cfg.storePass,
            cfg.keyAlias,
            cfg.keyPass,
        )
        require(signing.certificates.isNotEmpty()) {
            "Keystore ${cfg.keystore} has no certificate chain for alias '${cfg.keyAlias}'"
        }
        val leafCert = signing.certificates.first()
        val expectedSha256 = certSha256Hex(leafCert)

        for ((inApk, outApk) in cfg.apks) {
            reSignApk(inApk, outApk, cfg.keyAlias, signing, cfg.minSdk, expectedSha256)
        }
        for ((inAab, outAab) in cfg.aabs) {
            reSignAab(inAab, outAab, cfg.keyAlias, signing, cfg.minSdk, expectedSha256)
        }

        println(
            "Signed & verified ${cfg.apks.size} APK(s) and ${cfg.aabs.size} AAB(s) " +
                "with ${leafCert.subjectX500Principal.name} (SHA-256: $expectedSha256)",
        )
    }

    private fun parseArgs(rawArgs: Array<String>): CliConfig {
        val parser = ArgParser.parse(rawArgs)
        val keystore = parser.requirePath("--keystore")
        val keyAlias = parser.string("--key-alias", "")
        require(keyAlias.isNotEmpty()) { "Missing --key-alias" }

        val storePass = resolveSecret(
            directValue = parser.string("--store-pass", ""),
            envVarName = parser.string("--store-pass-env", ""),
            fallback = null,
            directFlag = "--store-pass",
            envFlag = "--store-pass-env",
        )
        val keyPass = resolveSecret(
            directValue = parser.string("--key-pass", ""),
            envVarName = parser.string("--key-pass-env", ""),
            fallback = storePass,
            directFlag = "--key-pass",
            envFlag = "--key-pass-env",
        )
        val minSdk = parser.int("--min-sdk", 29)
        val apks = parser.keyPathPairs("--apk").map { (src, dst) -> Path.of(src) to dst }
        val aabs = parser.keyPathPairs("--aab").map { (src, dst) -> Path.of(src) to dst }
        parser.requireAllConsumed()

        require(apks.isNotEmpty() || aabs.isNotEmpty()) {
            "At least one --apk <in>=<out> or --aab <in>=<out> argument is required"
        }
        return CliConfig(
            keystore = keystore,
            keyAlias = keyAlias,
            storePass = storePass,
            keyPass = keyPass,
            minSdk = minSdk,
            apks = apks,
            aabs = aabs,
        )
    }

    private fun resolveSecret(
        directValue: String,
        envVarName: String,
        fallback: String?,
        directFlag: String,
        envFlag: String,
    ): String {
        require(!(directValue.isNotEmpty() && envVarName.isNotEmpty())) {
            "Specify only one of $directFlag or $envFlag"
        }
        if (envVarName.isNotEmpty()) {
            val fromEnv = System.getenv(envVarName)
            require(!fromEnv.isNullOrEmpty()) {
                "Environment variable '$envVarName' (from $envFlag) is not set or empty"
            }
            return fromEnv
        }
        if (directValue.isNotEmpty()) return directValue
        return requireNotNull(fallback) { "Must specify either $envFlag or $directFlag" }
    }

    internal fun reSignApk(
        inputApk: Path,
        outputApk: Path,
        keyAlias: String,
        signing: BridgeSupport.SigningMaterial,
        minSdk: Int,
        expectedCertSha256: String,
    ) {
        prepareDistinctOutput(inputApk, outputApk)
        val signerConfig = ApkSigner.SignerConfig.Builder(
            keyAlias,
            KeyConfig.Jca(signing.privateKey),
            signing.certificates,
        ).build()
        ApkSigner.Builder(listOf(signerConfig))
            .setInputApk(inputApk.toFile())
            .setOutputApk(outputApk.toFile())
            .setMinSdkVersion(minSdk)
            .setV1SigningEnabled(false)
            .setV2SigningEnabled(true)
            .setV3SigningEnabled(true)
            .setAlignmentPreserved(true)
            .setLibraryPageAlignmentBytes(ELF_PAGE_ALIGNMENT)
            .setOtherSignersSignaturesPreserved(false)
            .build()
            .sign()
        verifyApk(outputApk, minSdk, expectedCertSha256)
    }

    internal fun reSignAab(
        inputAab: Path,
        outputAab: Path,
        keyAlias: String,
        signing: BridgeSupport.SigningMaterial,
        minSdk: Int,
        expectedCertSha256: String,
    ) {
        prepareDistinctOutput(inputAab, outputAab)
        val signerConfig = ApkSigner.SignerConfig.Builder(
            keyAlias.uppercase(Locale.US),
            KeyConfig.Jca(signing.privateKey),
            signing.certificates,
        ).build()
        ApkSigner.Builder(listOf(signerConfig))
            .setInputApk(inputAab.toFile())
            .setOutputApk(outputAab.toFile())
            .setMinSdkVersion(minSdk)
            .setV1SigningEnabled(true)
            .setV2SigningEnabled(false)
            .setV3SigningEnabled(false)
            .setOtherSignersSignaturesPreserved(false)
            .build()
            .sign()
        verifyAab(outputAab, expectedCertSha256)
    }

    internal fun verifyApk(apk: Path, minSdk: Int, expectedCertSha256: String) {
        val v3Result = ApkVerifier.Builder(apk.toFile())
            .setMinCheckedPlatformVersion(minSdk)
            .build()
            .verify()
        check(v3Result.isVerified && !v3Result.containsErrors()) {
            "$apk: APK v3 verification failed: ${v3Result.allErrors}"
        }
        check(v3Result.isVerifiedUsingV3Scheme) {
            "$apk: expected APK Signature Scheme v3 verification"
        }
        check(!v3Result.isVerifiedUsingV1Scheme) {
            "$apk: unexpected v1 JAR signature on minSdk $minSdk APK"
        }
        val v3Certs = v3Result.signerCertificates.map(::certSha256Hex)
        check(v3Certs == listOf(expectedCertSha256)) {
            "$apk: signer cert mismatch: got $v3Certs, expected [$expectedCertSha256]"
        }

        if (minSdk > V2_MIN_SDK) {
            val v2Result = ApkVerifier.Builder(apk.toFile())
                .setMinCheckedPlatformVersion(V2_MIN_SDK)
                .setMaxCheckedPlatformVersion(V2_MAX_SDK)
                .build()
                .verify()
            check(v2Result.isVerified && !v2Result.containsErrors()) {
                "$apk: APK v2 verification failed: ${v2Result.allErrors}"
            }
            check(v2Result.isVerifiedUsingV2Scheme) {
                "$apk: expected APK Signature Scheme v2 verification"
            }
            val v2Certs = v2Result.signerCertificates.map(::certSha256Hex)
            check(v2Certs == listOf(expectedCertSha256)) {
                "$apk: v2 signer cert mismatch: got $v2Certs, expected [$expectedCertSha256]"
            }
        }

        verifyApkZipLayout(apk)
    }

    internal fun verifyAab(aab: Path, expectedCertSha256: String) {
        var hasManifest = false
        val sfFiles = ArrayList<String>()
        val sigBlockFiles = ArrayList<String>()
        var signedEntryCount = 0
        val buffer = ByteArray(8192)

        JarFile(aab.toFile(), true).use { jf ->
            for (entry in jf.entries().asIterator()) {
                if (entry.isDirectory) continue
                // JarFile verifies digests and populates codeSigners only after reading to EOF.
                jf.getInputStream(entry).use { input ->
                    while (input.read(buffer) >= 0) {
                        // Drain stream completely.
                    }
                }
                val name = entry.name
                if (name == "META-INF/MANIFEST.MF") {
                    hasManifest = true
                    continue
                }
                if (isTopLevelMetaInf(name)) {
                    val upper = name.uppercase(Locale.US)
                    if (upper.endsWith(".SF")) {
                        sfFiles += name
                        continue
                    }
                    if (upper.endsWith(".RSA") ||
                        upper.endsWith(".EC") ||
                        upper.endsWith(".DSA") ||
                        upper.startsWith("META-INF/SIG-")
                    ) {
                        sigBlockFiles += name
                        continue
                    }
                }
                val signers = entry.codeSigners.orEmpty()
                check(signers.isNotEmpty()) { "$aab: unsigned entry '$name'" }
                val certHashes = signers.map { signer ->
                    val leaf = signer.signerCertPath.certificates.first() as X509Certificate
                    certSha256Hex(leaf)
                }.toSet()
                check(certHashes == setOf(expectedCertSha256)) {
                    "$aab: entry '$name' signed by unexpected cert(s): $certHashes " +
                        "(expected $expectedCertSha256)"
                }
                signedEntryCount++
            }
        }

        check(hasManifest) { "$aab: missing META-INF/MANIFEST.MF" }
        check(sfFiles.size == 1 && sigBlockFiles.size == 1) {
            "$aab: expected exactly 1 JAR signer, found sf=$sfFiles sig=$sigBlockFiles"
        }
        check(signedEntryCount > 0) { "$aab: contains no signed entries" }
    }

    internal fun certSha256Hex(cert: X509Certificate): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(cert.encoded)
        return digest.joinToString("") { byte -> "%02x".format(Locale.US, byte.toInt() and 0xFF) }
    }

    private fun prepareDistinctOutput(input: Path, output: Path) {
        val inNorm = input.toAbsolutePath().normalize()
        val outNorm = output.toAbsolutePath().normalize()
        require(inNorm != outNorm) { "Input and output paths must differ: $inNorm" }
        outNorm.parent?.let(Files::createDirectories)
        Files.deleteIfExists(outNorm)
    }

    private fun verifyApkZipLayout(apk: Path) {
        RandomAccessFile(apk.toFile(), "r").use { raf ->
            val (cdOffset, cdSize, cdCount) = locateCentralDirectory(raf)
            val cdBytes = ByteArray(cdSize)
            raf.seek(cdOffset)
            raf.readFully(cdBytes)
            val cdBuf = ByteBuffer.wrap(cdBytes).order(ByteOrder.LITTLE_ENDIAN)

            var pos = 0
            for (idx in 0 until cdCount) {
                check(pos + CD_HEADER_SIZE <= cdSize) {
                    "$apk: truncated ZIP Central Directory at entry $idx"
                }
                val sig = cdBuf.getInt(pos)
                check(sig == CD_SIGNATURE) {
                    "$apk: invalid ZIP Central Directory signature 0x${sig.toString(16)}"
                }
                val method = cdBuf.getShort(pos + 10).toInt() and 0xFFFF
                val nameLen = cdBuf.getShort(pos + 28).toInt() and 0xFFFF
                val extraLen = cdBuf.getShort(pos + 30).toInt() and 0xFFFF
                val commentLen = cdBuf.getShort(pos + 32).toInt() and 0xFFFF
                val lfhOffset = cdBuf.getInt(pos + 42).toLong() and 0xFFFF_FFFFL
                val name = String(cdBytes, pos + CD_HEADER_SIZE, nameLen, StandardCharsets.UTF_8)
                pos += CD_HEADER_SIZE + nameLen + extraLen + commentLen

                check(!BridgeSupport.isApkSignatureEntry(name)) {
                    "$apk: unexpected v1 JAR signature entry '$name'"
                }
                val requiredAlignment = when {
                    name.startsWith("lib/") && name.endsWith(".so") -> ELF_PAGE_ALIGNMENT.toLong()
                    name.startsWith("classes") && name.endsWith(".dex") -> DEX_ALIGNMENT
                    else -> 0L
                }
                if (requiredAlignment > 0L) {
                    check(method == ZipEntry.STORED) {
                        "$apk: entry '$name' must be ZIP_STORED (got method $method)"
                    }
                    val dataOffset = readLocalEntryDataOffset(raf, lfhOffset, apk, name)
                    check(dataOffset % requiredAlignment == 0L) {
                        "$apk: entry '$name' data offset 0x${dataOffset.toString(16)} is not " +
                            "$requiredAlignment-byte aligned"
                    }
                }
            }
        }
    }

    private fun locateCentralDirectory(raf: RandomAccessFile): Triple<Long, Int, Int> {
        val fileSize = raf.length()
        val searchLen = minOf(fileSize, EOCD_MAX_SEARCH.toLong()).toInt()
        check(searchLen >= EOCD_MIN_SIZE) { "File too small to be a ZIP archive ($fileSize bytes)" }
        val tail = ByteArray(searchLen)
        raf.seek(fileSize - searchLen)
        raf.readFully(tail)
        val buf = ByteBuffer.wrap(tail).order(ByteOrder.LITTLE_ENDIAN)

        for (i in searchLen - EOCD_MIN_SIZE downTo 0) {
            if (buf.getInt(i) == EOCD_SIGNATURE) {
                val commentLen = buf.getShort(i + 20).toInt() and 0xFFFF
                if (i + EOCD_MIN_SIZE + commentLen == searchLen) {
                    val count = buf.getShort(i + 10).toInt() and 0xFFFF
                    val cdSize = buf.getInt(i + 12)
                    val cdOffset = buf.getInt(i + 16).toLong() and 0xFFFF_FFFFL
                    check(cdSize >= 0) { "ZIP64 Central Directory is unsupported" }
                    return Triple(cdOffset, cdSize, count)
                }
            }
        }
        error("Unable to locate ZIP End of Central Directory record")
    }

    private fun readLocalEntryDataOffset(
        raf: RandomAccessFile,
        lfhOffset: Long,
        apk: Path,
        entryName: String,
    ): Long {
        val header = ByteArray(LFH_HEADER_SIZE)
        raf.seek(lfhOffset)
        raf.readFully(header)
        val buf = ByteBuffer.wrap(header).order(ByteOrder.LITTLE_ENDIAN)
        val sig = buf.getInt(0)
        check(sig == LFH_SIGNATURE) {
            "$apk: invalid ZIP local file header for '$entryName' at offset $lfhOffset"
        }
        val nameLen = buf.getShort(26).toInt() and 0xFFFF
        val extraLen = buf.getShort(28).toInt() and 0xFFFF
        return lfhOffset + LFH_HEADER_SIZE.toLong() + nameLen + extraLen
    }

    private fun isTopLevelMetaInf(name: String): Boolean =
        name.startsWith("META-INF/") && name.indexOf('/', "META-INF/".length) < 0
}
