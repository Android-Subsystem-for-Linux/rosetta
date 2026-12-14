package com.github.rosetta.sys.core

import com.github.rosetta.binder.annotations.BinderService
import com.github.rosetta.binder.annotations.Oneway

/** oneway：挂死的客户端不阻塞 Sentry 的退出通知。 */
@BinderService
interface SentryListener {
    /** 容器 init 退出。 */
    @Oneway
    fun onExit(code: Int)
}
