/* exec 会话(sentry 宿主,经 supervisor 透传):对象活在真相所在处。
 * wait 不是阻塞 binder 调用(binder pool ~15 线程,长 exec 会饿死池);
 * 阻塞 wait 由桥用监听+本地条件变量组合。 */
package com.github.rosetta.sys.core;

import com.github.rosetta.sys.core.IExecSessionListener;

interface IExecSession {
    /* 给 exec 进程发信号。 */
    void signal(int signo);
    /* 给 exec 终端前台进程组发信号（如 SIGWINCH、Ctrl-C）。 */
    void signalForeground(int signo);

    /* 退出事件订阅。 */
    void addListener(IExecSessionListener l);
}
