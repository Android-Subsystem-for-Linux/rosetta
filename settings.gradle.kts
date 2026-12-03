import io.github.pplr.bazelcache.BazelRemoteBuildCache
import java.io.File

pluginManagement {
    // 约定插件与任务类型：每类构建（Go、Cargo、CMake、pnpm、资源打包）只有一份实现。
    includeBuild("toolchains")
    repositories {
        google {
            content {
                includeGroupByRegex("com\\.android.*")
                includeGroupByRegex("com\\.google.*")
                includeGroupByRegex("androidx.*")
            }
        }
        mavenCentral()
        gradlePluginPortal()
    }
}

plugins {
    id("io.github.pplr.bazel-cache") version "1.0.0"
}

// 复用 Bazel 的 HTTP(S) 远程缓存配置：优先读取显式 Gradle 属性 / 环境变量，
// 否则回退读取 ~/.bazelrc 与工作区 .bazelrc.user 中的 --remote_cache。
data class BazelRcCacheConfig(val endpoint: String? = null, val upload: Boolean? = null)

fun parseBazelRcCache(vararg files: File): BazelRcCacheConfig {
    var endpoint: String? = null
    var upload: Boolean? = null
    for (file in files) {
        if (!file.isFile) continue
        for (rawLine in file.readLines()) {
            val line = rawLine.substringBefore('#').trim()
            if (line.isEmpty()) continue
            val tokens = line.split(Regex("\\s+"))
            if (tokens.size < 2 || (tokens[0] != "common" && tokens[0] != "build")) continue
            var i = 1
            while (i < tokens.size) {
                val token = tokens[i]
                when {
                    token.startsWith("--remote_cache=") -> {
                        endpoint = token.substringAfter('=').trim('"', '\'')
                    }

                    token == "--remote_cache" && i + 1 < tokens.size -> {
                        endpoint = tokens[++i].trim('"', '\'')
                    }

                    token == "--noremote_cache" -> endpoint = null

                    token == "--remote_upload_local_results" -> upload = true

                    token == "--noremote_upload_local_results" -> upload = false

                    token.startsWith("--remote_upload_local_results=") -> {
                        val value = token.substringAfter('=').lowercase()
                        upload = when (value) {
                            "true", "1", "yes" -> true
                            "false", "0", "no" -> false
                            else -> upload
                        }
                    }
                }
                i++
            }
        }
    }
    return BazelRcCacheConfig(endpoint = endpoint?.ifBlank { null }, upload = upload)
}

fun parseStrictBoolean(name: String, raw: String): Boolean = when (raw.trim().lowercase()) {
    "true" -> true
    "false" -> false
    else -> throw GradleException("Invalid boolean for $name: '$raw' (expected true or false)")
}

val bazelRcCache = parseBazelRcCache(
    File(System.getProperty("user.home"), ".bazelrc"),
    settingsDir.resolve(".bazelrc.user"),
)
val explicitRemoteCache = providers.gradleProperty("bazel.remoteCache").orNull?.trim()
    ?.ifEmpty { null }
    ?: providers.environmentVariable("BAZEL_REMOTE_CACHE").orNull?.trim()?.ifEmpty { null }
val resolvedRemoteCache = when {
    explicitRemoteCache != null -> explicitRemoteCache

    bazelRcCache.endpoint == null -> null

    bazelRcCache.endpoint.startsWith("http://", ignoreCase = true) ||
        bazelRcCache.endpoint.startsWith("https://", ignoreCase = true) -> bazelRcCache.endpoint

    else -> {
        logger.lifecycle(
            "bazel-cache: ignoring non-HTTP Bazel --remote_cache (${bazelRcCache.endpoint}); " +
                "set BAZEL_REMOTE_CACHE or -Pbazel.remoteCache to an http(s):// endpoint " +
                "to share cache with Gradle.",
        )
        null
    }
}
val remoteCachePush = providers.gradleProperty("bazel.remoteCache.push").orNull
    ?.let { parseStrictBoolean("bazel.remoteCache.push", it) }
    ?: providers.environmentVariable("BAZEL_REMOTE_CACHE_PUSH").orNull
        ?.let { parseStrictBoolean("BAZEL_REMOTE_CACHE_PUSH", it) }
    ?: bazelRcCache.upload
    ?: true

buildCache {
    local {
        isEnabled = true
    }
    if (resolvedRemoteCache != null) {
        remote(BazelRemoteBuildCache::class) {
            endpoint = resolvedRemoteCache
            isPush = remoteCachePush
        }
    }
}
dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google {
            content {
                includeGroupByRegex("com\\.android.*")
                includeGroupByRegex("com\\.google.*")
                includeGroupByRegex("androidx.*")
            }
        }
        mavenCentral()
        maven("https://maven.mozilla.org/maven2/") {
            name = "mozilla"
            content { includeGroup("org.mozilla.geckoview") }
        }
        // winsys 客体 ARM64 交叉编译 sysroot 与官方预编译 libc++ 18 运行库（glibc 2.37、wlroots 0.17.1 ABI），
        // 版本与 SHA-256 固定在 winsys/build.gradle.kts。
        ivy("https://snapshot.debian.org/archive/debian/20240415T000000Z/pool/main/") {
            name = "debianWinsysSnapshot"
            patternLayout { artifact("[classifier]/[module]/[artifact]_[revision]_arm64.[ext]") }
            metadataSources { artifact() }
            content { includeGroup("debian-winsys") }
        }
        // vcpkg 端口注册表归档，commit 与 SHA-256 固定在根 build.gradle.kts；vcpkg-tool 由归档自带的官方 bootstrap 脚本校验安装。
        ivy("https://github.com/microsoft/vcpkg/archive/") {
            name = "vcpkgArchive"
            patternLayout { artifact("[revision].[ext]") }
            metadataSources { artifact() }
            content { includeGroup("vcpkg") }
        }
    }
}

rootProject.name = "rosetta"
include(":app")
include(":audiosys")
include(":displaysys")
include(":core")
include(":arch")
include(":proto")
include(":ksp")
include(":annotations")
include(":shim")
include(":xta64")
include(":winsys")
include(":uds")
include(":devtools")
