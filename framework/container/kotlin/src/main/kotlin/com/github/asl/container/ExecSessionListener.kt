package com.github.asl.container

import com.github.asl.binder.annotations.BinderService
import com.github.asl.binder.annotations.Oneway

/** exec 会话事件监听（客户端宿主，注入 [ExecSessionControl]）。 */
@BinderService
interface ExecSessionListener {
    @Oneway
    fun onExit(code: Int)
}
