package com.github.rosetta.sys.core

import com.github.rosetta.binder.annotations.BinderService

/**
 * exec 会话（sentry 宿主，经 supervisor 透传）：对象活在真相所在处。
 * wait 不是阻塞 binder 调用；阻塞 wait 由桥用监听与本地挂起点组合。
 */
@BinderService
interface ExecSessionControl {
    /** 给 exec 进程发信号。 */
    fun signal(signo: Int)

    /** 给 exec 终端前台进程组发信号（如 SIGWINCH、Ctrl-C）。 */
    fun signalForeground(signo: Int)

    /** 退出事件订阅。 */
    fun addListener(listener: ExecSessionListener)
}
