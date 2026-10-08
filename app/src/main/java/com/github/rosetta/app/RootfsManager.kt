package com.github.rosetta.app

import android.content.Context
import java.io.File
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.security.MessageDigest
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/** 把随 APK 分发的 arm64 测试根文件系统装入应用私有目录。 */
object RootfsManager {
    data class Rootfs(val dir: File, val busybox: File)

    private val mutex = Mutex()
    suspend fun ensure(context: Context): Rootfs = withContext(Dispatchers.IO) {
        mutex.withLock {
            val root = File(context.filesDir, "rootfs")
            val bin = File(root, "bin")
            val busybox = File(bin, "busybox")
            val bytes = context.assets.open("rootfs/busybox-aarch64").use { it.readBytes() }
            val expected = digest(bytes)
            val valid = busybox.isFile && busybox.canExecute() && runCatching {
                digest(busybox.readBytes()).contentEquals(expected)
            }.getOrDefault(false)
            if (!valid) {
                check(bin.mkdirs() || bin.isDirectory) { "无法创建 rootfs/bin" }
                val staged = Files.createTempFile(bin.toPath(), ".busybox-", ".tmp")
                try {
                    Files.write(staged, bytes)
                    check(staged.toFile().setReadable(true)) { "无法设置 busybox 读取权限" }
                    check(staged.toFile().setExecutable(true)) { "无法设置 busybox 执行权限" }
                    Files.move(
                        staged,
                        busybox.toPath(),
                        StandardCopyOption.ATOMIC_MOVE,
                        StandardCopyOption.REPLACE_EXISTING,
                    )
                } finally {
                    Files.deleteIfExists(staged)
                }
            }
            check(File(root, "etc").mkdirs() || File(root, "etc").isDirectory)
            check(File(root, "proc").mkdirs() || File(root, "proc").isDirectory)
            check(File(root, "sys").mkdirs() || File(root, "sys").isDirectory)
            check(File(root, "dev/pts").mkdirs() || File(root, "dev/pts").isDirectory)
            check(File(root, "tmp").mkdirs() || File(root, "tmp").isDirectory)
            File(root, "etc/hostname").writeText("rosetta\n")
            File(root, "etc/motd").writeText("欢迎使用 Rosetta\n")
            Rootfs(root, busybox)
        }
    }

    private fun digest(bytes: ByteArray): ByteArray =
        MessageDigest.getInstance("SHA-256").digest(bytes)
}
