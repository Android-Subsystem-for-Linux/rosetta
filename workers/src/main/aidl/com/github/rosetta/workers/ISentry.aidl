/* sentry 角色对象(sentry worker 宿主;onBind 返回;被 IContainer 转发)。 */
package com.github.rosetta.workers;

import android.os.ParcelFileDescriptor;
import com.github.rosetta.workers.IExecSession;
import com.github.rosetta.workers.ISentrySession;
import com.github.rosetta.workers.parcel.SentryState;

interface ISentry {
    /* 唯一握手。首启:按 SpawnParams.specJson 建内核运行时(原
     * StageContainer 语义;gofer 源由 spec 派生,经 session.spawnGofer
     * 拉起);重认养:校验 workerId、换 session、回报当前状态。 */
    SentryState attach(in ISentrySession session);

    /* 启动容器 init;stdio 落位(原 StageContainer 认领 3 fd 的语义)。 */
    void start(in ParcelFileDescriptor[] stdio);

    /* 内核容器操作直通。 */
    void pause();
    void resume();
    void signal(int signo, boolean all);
    void stop();
    oneway void releaseChild(String workerId);

    /* 内核侧真相;supervisor 恢复对账/reconcile 用。 */
    SentryState state();

    /* 进容器执行;session 在 sentry 宿主。 */
    IExecSession exec(in String[] argv, in ParcelFileDescriptor[] stdio);
}
