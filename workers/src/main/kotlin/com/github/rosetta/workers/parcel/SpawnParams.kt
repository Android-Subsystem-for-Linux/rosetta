/* worker 身份与生命期恒定参数:bind Intent extras 的载体。
 * fd/session 一律不走 extras(IntentBindRecord 忽略 extras 差异,
 * 且 extras 的 fd 会被 system_server 常驻)——它们在 attach 握手交付。 */
package com.github.rosetta.workers.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class SpawnParams(
    val workerId: String,
    val role: String,
    val containerId: String,
    val requestId: String,
    /* executor 角色必需:原生执行线程数(rust 拒 >128;其余角色为 0)。 */
    val nativeThreads: Int,
    /* sentry 角色必需:OCI 配置全文(不可变);其余角色为空。 */
    val specJson: String?,
) : Parcelable {
    companion object {
        const val ROLE_SENTRY = "sentry"
        const val ROLE_GOFER = "gofer"
        const val ROLE_EXECUTOR = "executor"
    }
}
