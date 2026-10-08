/* 容器事件监听(客户端宿主,注入 IContainer)。oneway:挂死客户端
 * 不得拖死事件路径(binder pool 饥饿防护)。 */
package com.github.rosetta.processes;

oneway interface IContainerListener {
    /* 容器 init 退出的唯一事件。 */
    void onExit(int code);
}
