/* 反向通道(supervisor 宿主,经 ISentry.attach 注入 sentry)。
 * supervisor 即编排者;session 死亡 = supervisor 死亡的信号。 */
package com.github.rosetta.workers;

import android.os.ParcelFileDescriptor;
import com.github.rosetta.workers.IGofer;
import com.github.rosetta.workers.parcel.AddressSpaceInfo;
import com.github.rosetta.workers.parcel.ExecutorConfig;
import com.github.rosetta.workers.parcel.GoferInfo;

interface ISentrySession {
    /* guest fork 要新地址空间:supervisor 拉 executor(SpawnParams 带
     * nativeThreads)、转发 fd、attach 学容量并 commit(首个容量为锚,
     * 拒绝更小者),返回对象与容量。原 rendezvous/Announce 整体消失。 */
    AddressSpaceInfo spawnAddressSpace(in ExecutorConfig config, in ParcelFileDescriptor memoryFile, in ParcelFileDescriptor courier, in ParcelFileDescriptor control);

    /* stage 期间建文件服务(原 host.AttachGofer 流程)。 */
    GoferInfo spawnGofer();

    /* guest init 死亡上报;驱动落库、onExit 广播、reap。 */
    void containerExited(int code);
}
