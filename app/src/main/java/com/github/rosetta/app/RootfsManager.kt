/*
 * RootfsManager.kt —— rootfs 资产展开(ADR-0011:assets 内置最小语料)
 *
 * assets/rootfs/busybox-aarch64 → filesDir/rootfs/bin/busybox
 * 另铺 etc/hostname 与 tmp/。幂等(版本戳文件)。不 execve(红线 2),
 * busybox 只被 core 的 loader read+mmap。
 */
package com.github.rosetta.app

import android.content.Context
import java.io.File

object RootfsManager {
    private const val STAMP = ".v2" // 版本戳 bump = 强制重建(v2:x 位修复)

    data class Rootfs(val dir: File, val busybox: File)

    fun ensure(context: Context): Rootfs {
        val root = File(context.filesDir, "rootfs")
        val stamp = File(root, STAMP)
        val bb = File(root, "bin/busybox")
        if (!stamp.exists() || !bb.exists()) {
            File(root, "bin").mkdirs()
            File(root, "etc").mkdirs()
            File(root, "tmp").mkdirs()
            context.assets.open("rootfs/busybox-aarch64").use { input ->
                bb.writeBytes(input.readBytes())
            }
            bb.setReadable(true)
            bb.setExecutable(true) // guest 装载检查执行位(gVisor loader;EACCES 实证)
            File(root, "etc/hostname").writeText("shim\n")
            File(root, "etc/motd").writeText("welcome to shim rootfs\n")
            stamp.writeText("ok")
        }
        return Rootfs(root, bb)
    }
}
