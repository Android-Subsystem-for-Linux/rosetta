package com.github.asl.rosetta

import android.annotation.SuppressLint
import android.content.Context
import android.content.res.AssetManager
import java.io.File
import java.nio.file.Files
import java.nio.file.LinkOption
import java.nio.file.Paths

/** Instrumentation fixture rootfs built from the bundled busybox binary. */
object RootfsManager {
    private val exampleDirectories = listOf("bin", "etc", "proc", "sys", "dev/pts", "tmp")
    private val exampleFiles = listOf(
        "etc/hostname" to "rosetta\n",
        "etc/motd" to "欢迎使用 Rosetta\n",
        // 容器网关在 10.0.2.3 提供 DNS。
        "etc/resolv.conf" to "nameserver 10.0.2.3\n",
    )
    private val exampleApplets = listOf(
        "cat", "cp", "date", "echo", "env", "false", "hostname", "id", "ip", "ls", "mkdir",
        "mv", "nc", "nslookup", "ping", "ps", "pwd", "readlink", "rm", "sh", "sleep", "stat",
        "touch", "true", "uname", "wget",
    )

    fun location(context: Context): File = File(context.filesDir, "rootfs")

    /**
     * 写入测试示例的 busybox、applet 链接与基础目录;已存在的文件保留调用方提供的内容。
     *
     * decorfs 直接以宿主 mode 作为 guest mode，根目录、子目录与 busybox 均需 0755、
     * `/etc` 文件需 0644 才能被非 root 的 guest 用户遍历和执行；文件位于目标 App 私有目录内。
     */
    @SuppressLint("SetWorldReadable")
    fun prepareExample(context: Context, testAssets: AssetManager): File {
        val root = location(context)
        ensureDirectory(root)
        for (path in exampleDirectories) {
            val directory = File(root, path)
            ensureDirectory(directory)
            var parent = directory.parentFile
            while (parent != null && parent != root) {
                ensureDirectory(parent)
                parent = parent.parentFile
            }
        }
        val busybox = File(root, "bin/busybox")
        if (!busybox.isFile) {
            testAssets.open("rootfs/busybox-aarch64").use { input ->
                busybox.outputStream().use { output -> input.copyTo(output) }
            }
        }
        check(busybox.setReadable(true, false) && busybox.setExecutable(true, false)) {
            "Cannot make ${busybox.path} executable"
        }
        for (applet in exampleApplets) {
            val link = File(root, "bin/$applet")
            if (!Files.exists(link.toPath(), LinkOption.NOFOLLOW_LINKS)) {
                Files.createSymbolicLink(link.toPath(), Paths.get("busybox"))
            }
        }
        for ((path, content) in exampleFiles) {
            val file = File(root, path)
            if (!file.exists()) file.writeText(content)
            check(file.setReadable(true, false)) { "Cannot make ${file.path} readable" }
        }
        return root
    }

    @SuppressLint("SetWorldReadable")
    private fun ensureDirectory(directory: File) {
        check(directory.isDirectory || directory.mkdirs()) {
            "Cannot create rootfs directory ${directory.path}"
        }
        check(directory.setReadable(true, false) && directory.setExecutable(true, false)) {
            "Cannot make ${directory.path} traversable"
        }
    }
}
