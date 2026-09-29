/* 地址空间角色对象(executor worker 宿主;被 sentry 持有)。
 * 对象身份即语义:一个对象 = 一个客体地址空间。
 * 无 codeRegister/Invalidate/Unregister——现行无跨进程调用方,
 * 客体 syscall 路径 rust 内部自达 stalker。 */
package com.github.rosetta.workers;

import android.os.ParcelFileDescriptor;

interface IAddressSpace {
    /* 唯一握手:接收 systrap 四件套 fd、以 SpawnParams.nativeThreads
     * 起 worker 运行时,返回 guest 窗口容量(运行时输出,只能此处回传);
     * 重认养幂等返回容量。返回值即就绪。fd 所有权随 transact 移交。 */
    long attach(in ParcelFileDescriptor[] systrapFds);

    /* 拆除地址空间(停线程、释上下文),随后进入自终结合同;
     * linkToDeath 做崩溃兜底。 */
    void detach();
}
