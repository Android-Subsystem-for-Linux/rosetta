package com.github.rosetta.app

import android.content.Context
import com.github.rosetta.workers.GoferRole
import java.io.File

/** 默认测试 rootfs 的布局;内容由实际 Gofer 在挂载前准备。 */
object RootfsManager {
    data class Rootfs(val dir: File, val busybox: File)

    fun location(context: Context): Rootfs {
        val root = GoferRole.defaultRootfs(context)
        return Rootfs(root, File(root, "bin/busybox"))
    }
}
