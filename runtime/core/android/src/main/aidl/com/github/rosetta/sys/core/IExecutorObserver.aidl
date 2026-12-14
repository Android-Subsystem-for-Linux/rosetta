/* Sentry 侧实现、Executor 侧持有的反向 FD 压力通知接口。
 * 声明为 oneway：同对象严格 FIFO 保序，且绝不阻塞执行端或与正向 filesUpdated 互等。 */
package com.github.rosetta.sys.core;

oneway interface IExecutorObserver {
    void onFdSnapshot(int softLimit, int openCount, int reserve);
}
