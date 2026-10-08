/* exec 会话(sentry 宿主,经 supervisor 透传):对象活在真相所在处。
 * wait 不是阻塞 binder 调用(binder pool ~15 线程,长 exec 会饿死池);
 * 阻塞 wait 由桥用监听+本地条件变量组合。 */
package com.github.rosetta.processes;

import com.github.rosetta.processes.IExecSessionListener;

interface IExecSession {
    /* 给 exec 进程发信号(终端 Ctrl-C 转发路径)。 */
    void signal(int signo);

    /* 退出事件订阅。 */
    void addListener(IExecSessionListener l);
}
