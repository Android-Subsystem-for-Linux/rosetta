package com.github.rosetta.sys.core;
/* oneway：挂死的客户端不阻塞 Sentry 的退出通知。 */
oneway interface ISentryListener {
    /* 容器 init 退出。 */
    void onExit(int code);
}
