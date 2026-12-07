package buildbridge

import com.android.apksig.ApkSigner
import com.android.apksig.KeyConfig
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.RandomAccessFile
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.StandardCopyOption
import java.security.KeyStore
import java.security.PrivateKey
import java.security.cert.X509Certificate
import org.gradle.api.GradleException
import org.gradle.api.Project
import org.gradle.api.logging.Logger

/**
 * Shared Bazel artifact materialization, listing-file redirect writer, and local re-signing
 * helper supporting Android Studio's Generate Signed App Bundle / APK wizard properties.
 */
internal object IdeSigningHelper {
    internal data class InjectedSigning(
        val storeFile: String = "",
        val storePassword: String = "",
        val keyAlias: String = "",
        val keyPassword: String = "",
        val storeType: String = "",
    ) {
        val isConfigured: Boolean
            get() = storeFile.isNotBlank() && keyAlias.isNotBlank()
    }

    private data class LoadedKey(val privateKey: PrivateKey, val certs: List<X509Certificate>)

    fun readInjectedSigning(project: Project): InjectedSigning = InjectedSigning(
        storeFile = prop(project, "android.injected.signing.store.file"),
        storePassword = prop(project, "android.injected.signing.store.password"),
        keyAlias = prop(project, "android.injected.signing.key.alias"),
        keyPassword = prop(project, "android.injected.signing.key.password"),
        storeType = prop(project, "android.injected.signing.store.type"),
    )

    fun readIdeExportDir(project: Project, variantDirName: String): String {
        val base = prop(project, "android.injected.apk.location")
        if (base.isBlank()) return ""
        return File(base, variantDirName).absolutePath
    }

    fun buildBazelArtifact(
        workspaceDir: File,
        ndkVersion: String,
        bazel: String,
        target: String,
        extension: String,
        logger: Logger,
    ): Path {
        val env = BazelBootstrap.buildEnv(workspaceDir, ndkVersion)
        val lockFile = File(workspaceDir, ".ide/bazel-build.lock").apply { parentFile.mkdirs() }
        return RandomAccessFile(lockFile, "rw").use { raf ->
            raf.channel.lock().use {
                invokeBazelBuild(workspaceDir, env, bazel, target, extension, logger)
            }
        }
    }

    fun reSignApk(srcApk: Path, destApk: Path, signing: InjectedSigning, minSdk: Int) {
        val key = loadKey(signing)
        Files.createDirectories(destApk.toAbsolutePath().parent)
        Files.deleteIfExists(destApk)
        val signerConfig = ApkSigner.SignerConfig.Builder(
            signing.keyAlias,
            KeyConfig.Jca(key.privateKey),
            key.certs,
        ).build()
        ApkSigner.Builder(listOf(signerConfig))
            .setInputApk(srcApk.toFile())
            .setOutputApk(destApk.toFile())
            .setMinSdkVersion(minSdk)
            .setV1SigningEnabled(false)
            .setV2SigningEnabled(true)
            .setV3SigningEnabled(true)
            .setAlignmentPreserved(true)
            .setLibraryPageAlignmentBytes(16384)
            .build()
            .sign()
    }

    fun reSignAab(srcAab: Path, destAab: Path, signing: InjectedSigning, minSdk: Int) {
        val key = loadKey(signing)
        Files.createDirectories(destAab.toAbsolutePath().parent)
        Files.deleteIfExists(destAab)
        val signerConfig = ApkSigner.SignerConfig.Builder(
            signing.keyAlias,
            KeyConfig.Jca(key.privateKey),
            key.certs,
        ).build()
        ApkSigner.Builder(listOf(signerConfig))
            .setInputApk(srcAab.toFile())
            .setOutputApk(destAab.toFile())
            .setMinSdkVersion(minSdk)
            .setV1SigningEnabled(true)
            .setV2SigningEnabled(false)
            .setV3SigningEnabled(false)
            .build()
            .sign()
    }

    fun writeListingRedirect(metadataFile: File, redirectFile: File) {
        if (redirectFile.path.isBlank()) return
        redirectFile.parentFile?.mkdirs()
        val rel = runCatching {
            redirectFile.parentFile.toPath().relativize(metadataFile.toPath()).toString()
        }.getOrElse { metadataFile.canonicalPath }.replace('\\', '/')
        redirectFile.writeText("#- File Locator -\nlistingFile=$rel\n", Charsets.UTF_8)
    }

    fun mirrorToWorkspaceOutputs(
        workspaceDir: File,
        bazelArtifact: Path,
        materializedFile: Path,
        fallbackRelPath: String,
    ): Path {
        val normalized = bazelArtifact.toAbsolutePath().toString().replace('\\', '/')
        val marker = "/outputs/"
        val idx = normalized.lastIndexOf(marker)
        val relPath = if (idx >= 0) {
            normalized.substring(idx + marker.length)
        } else {
            fallbackRelPath
        }
        val outputsRoot = workspaceDir.toPath().resolve("build/outputs").normalize()
        val dest = outputsRoot.resolve(relPath).normalize()
        require(dest.startsWith(outputsRoot)) {
            "Refusing to mirror artifact outside build/outputs: $relPath"
        }
        Files.createDirectories(dest.parent)
        Files.deleteIfExists(dest)
        materializedFile.toFile().setWritable(true)
        try {
            Files.createLink(dest, materializedFile)
        } catch (_: UnsupportedOperationException) {
            Files.copy(materializedFile, dest, StandardCopyOption.REPLACE_EXISTING)
        } catch (_: IOException) {
            Files.copy(materializedFile, dest, StandardCopyOption.REPLACE_EXISTING)
        }
        return dest
    }

    private fun loadKey(signing: InjectedSigning): LoadedKey {
        val file = File(signing.storeFile)
        val types = buildList {
            if (signing.storeType.isNotBlank()) add(signing.storeType)
            add(KeyStore.getDefaultType())
            add("PKCS12")
            add("JKS")
        }.distinct()
        var lastError: Throwable? = null
        for (type in types) {
            try {
                val ks = KeyStore.getInstance(type)
                file.inputStream().use { ks.load(it, signing.storePassword.toCharArray()) }
                val candidates = listOf(signing.keyPassword, signing.storePassword)
                    .filter { it.isNotEmpty() }
                    .distinct()
                val privKey = candidates.firstNotNullOfOrNull { pass ->
                    runCatching { ks.getKey(signing.keyAlias, pass.toCharArray()) as? PrivateKey }
                        .getOrNull()
                } ?: throw GradleException(
                    "Unable to unlock key alias '${signing.keyAlias}' in $file",
                )
                val certs = ks.getCertificateChain(signing.keyAlias)
                    ?.map { it as X509Certificate }
                    .orEmpty()
                if (certs.isEmpty()) {
                    throw GradleException("No certificate chain for '${signing.keyAlias}' in $file")
                }
                return LoadedKey(privKey, certs)
            } catch (t: Throwable) {
                lastError = t
            }
        }
        throw GradleException(
            "Failed to load keystore $file (alias=${signing.keyAlias}): ${lastError?.message}",
            lastError,
        )
    }

    private fun prop(project: Project, key: String): String =
        project.gradle.startParameter.projectProperties[key]
            ?: project.findProperty(key)?.toString()
            ?: ""

    private fun invokeBazelBuild(
        workspaceDir: File,
        env: Map<String, String>,
        bazel: String,
        target: String,
        extension: String,
        logger: Logger,
    ): Path {
        val execRoot = Path.of(
            captureStdout(workspaceDir, env, listOf(bazel, "info", "execution_root")).trim(),
        )
        val bepFile = Files.createTempFile("bazel-artifact-bep-", ".json")
        try {
            val cmd = listOf(
                bazel,
                "build",
                "--remote_download_toplevel",
                "--build_event_json_file=$bepFile",
                target,
            )
            logger.lifecycle("Building artifact via Bazel: ${cmd.joinToString(" ")}")
            val proc = ProcessBuilder(cmd)
                .directory(workspaceDir)
                .apply { environment().putAll(env) }
                .inheritIO()
                .start()
            val rc = proc.waitFor()
            if (rc != 0) {
                throw GradleException("Bazel build failed for $target (exit code $rc)")
            }
            val expectedName = target.substringAfter(':') + extension
            val files = BazelIdeSync.parseBepFiles(bepFile, execRoot, extension)
            return files.firstOrNull { it.fileName.toString() == expectedName }
                ?: files.lastOrNull()
                ?: throw GradleException(
                    "Bazel build succeeded for $target but emitted no $extension",
                )
        } finally {
            Files.deleteIfExists(bepFile)
        }
    }

    private fun captureStdout(dir: File, env: Map<String, String>, cmd: List<String>): String {
        val proc = ProcessBuilder(cmd)
            .directory(dir)
            .apply { environment().putAll(env) }
            .redirectErrorStream(false)
            .start()
        val out = ByteArrayOutputStream()
        val err = ByteArrayOutputStream()
        val tOut = Thread { proc.inputStream.copyTo(out) }.apply { start() }
        val tErr = Thread { proc.errorStream.copyTo(err) }.apply { start() }
        val rc = proc.waitFor()
        tOut.join()
        tErr.join()
        if (rc != 0) {
            throw GradleException("Command failed ($rc): ${err.toString(Charsets.UTF_8)}")
        }
        return out.toString(Charsets.UTF_8)
    }
}
