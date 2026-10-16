package com.github.rosetta.app

import android.content.Context
import java.io.File

/** App 选择已准备好的示例 rootfs,不安装或覆盖其中的程序。 */
object RootfsManager {
    fun location(context: Context): File = File(context.filesDir, "rootfs")
}
