/* 地址空间角色对象(executor worker 宿主;被 sentry 持有)。
 * 对象身份即语义:一个对象 = 一个客体地址空间。
 * 无 codeRegister/Invalidate/Unregister——现行无跨进程调用方,
 * 客体 syscall 路径 rust 内部自达 stalker。 */
package com.github.rosetta.workers;

import android.os.ParcelFileDescriptor;
import com.github.rosetta.workers.parcel.AttachResult;

interface IAddressSpace {
    /* 唯一握手:接收 systrap 四件套 fd、以 SpawnParams.nativeThreads
     * 起 worker 运行时;回执 = guest 窗口容量(运行时输出,只能此处
     * 回传)+ worker 进程 pid(落 supervisor 台账)。一次性调用——
     * supervisor 重启后旧 executor 随 binding 消亡,恢复只重绑挂
     * linkToDeath,不会二次 attach。fd 所有权随 transact 移交。 */
    AttachResult attach(in ParcelFileDescriptor[] systrapFds);

    /* 拆除地址空间(停线程、释上下文),随后进程即自杀——oneway:
     * 回复可能永远写不出(进程先死),调用方不得等待。 */
    oneway void detach();
}
