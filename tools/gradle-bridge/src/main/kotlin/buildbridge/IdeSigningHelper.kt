package buildbridge

import com.android.apksig.ApkSigner
import com.android.apksig.KeyConfig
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
        variantName: String,
        logger: Logger,
    ): Path {
        val env = BazelBootstrap.buildEnv(workspaceDir, ndkVersion)
        val lockFile = File(workspaceDir, ".ide/bazel-build.lock").apply { parentFile.mkdirs() }
        return RandomAccessFile(lockFile, "rw").use { raf ->
            raf.channel.lock().use {
                invokeBazelBuild(workspaceDir, env, bazel, target, extension, variantName, logger)
            }
        }
    }

    fun reSign(src: Path, dest: Path, signing: InjectedSigning, minSdk: Int, isApk: Boolean) {
        val key = loadKey(signing)
        Files.createDirectories(dest.toAbsolutePath().parent)
        Files.deleteIfExists(dest)
        val signerConfig = ApkSigner.SignerConfig.Builder(
            signing.keyAlias,
            KeyConfig.Jca(key.privateKey),
            key.certs,
        ).build()
        val builder = ApkSigner.Builder(listOf(signerConfig))
            .setInputApk(src.toFile())
            .setOutputApk(dest.toFile())
            .setMinSdkVersion(minSdk)
            .setV1SigningEnabled(!isApk)
            .setV2SigningEnabled(isApk)
            .setV3SigningEnabled(isApk)
        if (isApk) {
            builder.setAlignmentPreserved(true).setLibraryPageAlignmentBytes(16384)
        }
        builder.build().sign()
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

    internal fun buildArgsForVariant(variantName: String, target: String): List<String> =
        if (variantName.equals("release", ignoreCase = true)) {
            listOf("--stamp", target)
        } else {
            listOf(target)
        }

    private fun invokeBazelBuild(
        workspaceDir: File,
        env: Map<String, String>,
        bazel: String,
        target: String,
        extension: String,
        variantName: String,
        logger: Logger,
    ): Path {
        val execRootStr = BazelExec.runCapture(
            workspaceDir,
            env,
            listOf(bazel, "info", "execution_root"),
        ).trim()
        val execRoot = Path.of(execRootStr)
        val buildArgs = buildArgsForVariant(variantName, target)
        logger.lifecycle("Building artifact via Bazel: $bazel build ${buildArgs.joinToString(" ")}")
        val files = BazelExec.runBazelBuildWithBep(
            workspaceDir = workspaceDir,
            env = env,
            bazelExe = bazel,
            bepPrefix = "bazel-artifact-bep-",
            buildArgs = buildArgs,
            execRoot = execRoot,
            suffix = extension,
            failureLabel = "Bazel build for $target",
            targetLabel = target,
            outputLogger = logger,
        )
        return selectArtifact(files, target, extension)
            ?: throw GradleException(
                "Bazel build succeeded for $target but emitted no $extension",
            )
    }

    internal fun selectArtifact(files: List<Path>, target: String, extension: String): Path? {
        if (files.size <= 1) return files.firstOrNull()
        val rawName = if (':' in target) {
            target.substringAfter(':')
        } else {
            target.substringAfterLast('/')
        }
        val extBase = extension.removePrefix(".")
        val trimmed = rawName.removeSuffix("_$extBase").removeSuffix("-$extBase")
        val candidates = linkedSetOf(
            rawName + extension,
            rawName.replace('_', '-') + extension,
            trimmed + extension,
            trimmed.replace('_', '-') + extension,
        )
        for (candidate in candidates) {
            files.firstOrNull { it.fileName.toString() == candidate }?.let { return it }
        }
        return files.lastOrNull()
    }
}
