package buildtools.apk

import buildtools.common.ArgParser
import buildtools.common.BridgeSupport
import com.android.apksig.ApkSigner
import com.android.apksig.KeyConfig
import java.io.BufferedOutputStream
import java.io.FileOutputStream
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.util.TreeMap
import java.util.zip.Deflater
import java.util.zip.ZipFile
import java.util.zip.ZipOutputStream

/** Shared ZIP assembly, asset ingestion, 16 KB alignment, and apksig v2/v3 helpers. */
object ApkZipSupport {
    const val DEFAULT_STORE_PASS = "android"
    const val DEFAULT_KEY_ALIAS = "androiddebugkey"
    const val DEFAULT_KEY_PASS = "android"
    private val SPLIT_NAME_RE = Regex("^[A-Za-z][A-Za-z0-9_]*$")
    private val EXCLUDED_RESOURCE_EXTENSIONS = listOf(
        ".aidl",
        ".rs",
        ".fs",
        ".rsh",
        ".d",
        ".java",
        ".scala",
        ".class",
        ".scc",
        ".swp",
        ".gwt.xml",
        "~",
        "/",
        ".autodepsmetadata.pb",
    )
    private val EXCLUDED_RESOURCE_FILENAMES = setOf(
        "thumbs.db",
        "picasa.ini",
        "package.html",
        "overview.html",
        "protobuf.meta",
        "flags.xml",
    )
    private val EXCLUDED_RESOURCE_DIRS = setOf("cvs", ".svn", "sccs", "meta-inf")

    class EntryData(val bytes: ByteArray, val stored: Boolean)

    data class SigningConfig(
        val keystore: Path,
        val storePass: String,
        val keyAlias: String,
        val keyPass: String,
        val minSdk: Int,
    )

    fun requireValidSplitName(splitName: String, context: String) {
        require(splitName.isNotEmpty() && splitName != "base" && SPLIT_NAME_RE.matches(splitName)) {
            "Invalid $context '$splitName': must match ${SPLIT_NAME_RE.pattern} and not be 'base'"
        }
    }

    fun parseSigningConfig(parser: ArgParser): SigningConfig = SigningConfig(
        keystore = parser.requirePath("--keystore"),
        storePass = parser.string("--store-pass", DEFAULT_STORE_PASS),
        keyAlias = parser.string("--key-alias", DEFAULT_KEY_ALIAS),
        keyPass = parser.string("--key-pass", DEFAULT_KEY_PASS),
        minSdk = parser.int("--min-sdk", 29),
    )

    fun ingestAssets(
        storedAssets: Map<String, Path>,
        compressedAssets: Map<String, Path>,
        storedAssetDirs: List<Pair<String, Path>>,
        compressedAssetDirs: List<Pair<String, Path>>,
        entries: TreeMap<String, EntryData>,
    ) {
        for ((rel, path) in storedAssets) {
            val zipPath = if (rel.startsWith("assets/")) rel else "assets/$rel"
            entries[zipPath] = EntryData(Files.readAllBytes(path), stored = true)
        }
        for ((rel, path) in compressedAssets) {
            val zipPath = if (rel.startsWith("assets/")) rel else "assets/$rel"
            entries[zipPath] = EntryData(Files.readAllBytes(path), stored = false)
        }
        ingestAssetDirs(storedAssetDirs, stored = true, entries)
        ingestAssetDirs(compressedAssetDirs, stored = false, entries)
    }

    private fun ingestAssetDirs(
        assetDirs: List<Pair<String, Path>>,
        stored: Boolean,
        entries: TreeMap<String, EntryData>,
    ) {
        for ((rawPrefix, dir) in assetDirs) {
            val prefix = rawPrefix.trim('/')
            val files = Files.walk(dir).use { stream ->
                stream.filter(Files::isRegularFile)
                    .sorted(compareBy { dir.relativize(it).toString().replace('\\', '/') })
                    .toList()
            }
            for (file in files) {
                val rel = dir.relativize(file).toString().replace('\\', '/')
                val full = if (prefix.isEmpty()) rel else "$prefix/$rel"
                val zipPath = if (full.startsWith("assets/")) full else "assets/$full"
                entries[zipPath] = EntryData(Files.readAllBytes(file), stored = stored)
            }
        }
    }

    fun ingestDexZip(dexZip: Path, entries: TreeMap<String, EntryData>) {
        ZipFile(dexZip.toFile()).use { zf ->
            for (ze in zf.entries().asIterator()) {
                if (!ze.isDirectory && ze.name.endsWith(".dex")) {
                    entries[ze.name] =
                        EntryData(zf.getInputStream(ze).use { it.readAllBytes() }, stored = true)
                }
            }
        }
    }

    fun addServiceLines(
        services: TreeMap<String, MutableSet<String>>,
        key: String,
        data: ByteArray,
    ) {
        val target = services.computeIfAbsent(key) { LinkedHashSet() }
        BridgeSupport.parseServiceEntries(String(data, StandardCharsets.UTF_8))
            .forEach(target::add)
    }

    /** Matches `rules_android` `resource_extractor.py`'s `IsValidPath` filter for JAR resources. */
    fun isJavaResourcePath(path: String): Boolean {
        val lower = path.lowercase()
        if (EXCLUDED_RESOURCE_EXTENSIONS.any { lower.endsWith(it) }) return false
        val segments = lower.split('/')
        val filename = segments.last()
        if (filename.startsWith(".") || filename in EXCLUDED_RESOURCE_FILENAMES) return false
        val dirs = segments.dropLast(1)
        if (dirs.size >= 2 && dirs[0] == "meta-inf" && dirs[1] == "services") return true
        return dirs.none { it in EXCLUDED_RESOURCE_DIRS }
    }

    fun normalizeAarNativeLibPath(name: String, abiFilters: Set<String>): String? {
        val normalized = when {
            name.startsWith("lib/") && name.endsWith(".so") -> name
            name.startsWith("jni/") && name.endsWith(".so") -> "lib/" + name.removePrefix("jni/")
            else -> return null
        }
        if (abiFilters.isNotEmpty()) {
            val abi = normalized.removePrefix("lib/").substringBefore('/')
            if (abi !in abiFilters) return null
        }
        return normalized
    }

    fun readAarNativeLibEntries(aarZips: List<Path>, abiFilters: Set<String>): Set<String> {
        val out = HashSet<String>()
        for (zipPath in aarZips) {
            ZipFile(zipPath.toFile()).use { zf ->
                for (ze in zf.entries().asIterator()) {
                    if (ze.isDirectory) continue
                    normalizeAarNativeLibPath(ze.name, abiFilters)?.let(out::add)
                }
            }
        }
        return out
    }

    fun extractAarNativeLibs(
        aarZips: List<Path>,
        abiFilters: Set<String>,
        forbiddenLibEntries: Set<String>,
        entries: TreeMap<String, EntryData>,
    ) {
        for (zipPath in aarZips) {
            ZipFile(zipPath.toFile()).use { zf ->
                val names = zf.entries().asSequence()
                    .filter { !it.isDirectory }
                    .map { it.name }
                    .sorted()
                    .toList()
                for (name in names) {
                    val normalized = normalizeAarNativeLibPath(name, abiFilters) ?: continue
                    check(normalized !in forbiddenLibEntries) {
                        "Feature AAR native library $normalized (from $zipPath) already exists in base APK"
                    }
                    val bytes = zf.getInputStream(zf.getEntry(name)).use { it.readAllBytes() }
                    val existing = entries[normalized]
                    if (existing != null) {
                        check(existing.bytes.contentEquals(bytes)) {
                            "Conflicting duplicate AAR native library $normalized from $zipPath"
                        }
                    } else {
                        entries[normalized] = EntryData(bytes, stored = true)
                    }
                }
            }
        }
    }

    fun writeDeterministicZip(entries: TreeMap<String, EntryData>, outZip: Path) {
        ZipOutputStream(
            BufferedOutputStream(FileOutputStream(outZip.toFile())),
            StandardCharsets.UTF_8,
        ).use { zos ->
            zos.setLevel(Deflater.BEST_COMPRESSION)
            for ((name, ed) in entries) {
                BridgeSupport.writeZipEntry(zos, name, ed.bytes, stored = ed.stored)
            }
        }
    }

    fun runZipAlign(zipalignBin: Path, inApk: Path, outApk: Path) {
        BridgeSupport.runProcessChecked(
            "zipalign",
            zipalignBin.toAbsolutePath().toString(),
            "-P",
            "16",
            "-f",
            "4",
            inApk.toString(),
            outApk.toString(),
        )
    }

    fun signApk(alignedApk: Path, outApk: Path, cfg: SigningConfig) {
        val signing = BridgeSupport.loadSigningKey(
            cfg.keystore,
            cfg.storePass,
            cfg.keyAlias,
            cfg.keyPass,
        )
        Files.createDirectories(outApk.toAbsolutePath().parent)
        val signerConfig = ApkSigner.SignerConfig.Builder(
            cfg.keyAlias,
            KeyConfig.Jca(signing.privateKey),
            signing.certificates,
        ).build()
        ApkSigner.Builder(listOf(signerConfig))
            .setInputApk(alignedApk.toFile())
            .setOutputApk(outApk.toFile())
            .setMinSdkVersion(cfg.minSdk)
            .setV1SigningEnabled(false)
            .setV2SigningEnabled(true)
            .setV3SigningEnabled(true)
            .setAlignmentPreserved(true)
            .setLibraryPageAlignmentBytes(16384)
            .build()
            .sign()
    }

    fun runProcessCapture(description: String, errFile: Path, vararg args: String): String {
        val proc = ProcessBuilder(*args).redirectError(errFile.toFile()).start()
        val stdout = proc.inputStream.use { it.readAllBytes() }.toString(StandardCharsets.UTF_8)
        val rc = proc.waitFor()
        if (rc != 0) {
            val stderr = if (Files.exists(errFile)) {
                Files.readString(errFile, StandardCharsets.UTF_8)
            } else {
                ""
            }
            error("$description failed with exit code $rc:\n$stderr")
        }
        return stdout
    }
}
