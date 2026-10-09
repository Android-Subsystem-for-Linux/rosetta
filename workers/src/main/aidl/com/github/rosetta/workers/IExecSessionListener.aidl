/* exec 会话事件监听(客户端宿主,注入 IExecSession)。 */
package com.github.rosetta.workers;

oneway interface IExecSessionListener {
    void onExit(int code);
}
