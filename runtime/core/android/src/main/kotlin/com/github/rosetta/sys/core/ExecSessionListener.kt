package com.github.rosetta.sys.core

import com.github.rosetta.binder.annotations.BinderService
import com.github.rosetta.binder.annotations.Oneway

/** exec 会话事件监听（客户端宿主，注入 [ExecSessionControl]）。 */
@BinderService
interface ExecSessionListener {
    @Oneway
    fun onExit(code: Int)
}
