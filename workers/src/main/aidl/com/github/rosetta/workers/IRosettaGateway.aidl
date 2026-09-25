// IRosettaGateway.aidl —— OCI 容器 API(唯一执行面;docs/spec/oci.md
// §3)。消费者 = UI / 外部 APK(持 dangerous 权限)/ JVM 边缘
// (runsc 入口)。gateway = 纯接入层(worker-lifecycle.md §1):
// 本面不承载任何生命周期/观测动作(那些归集群自己)。
package com.github.rosetta.workers;

interface IRosettaGateway {
    /** 建容器(specJson = ContainerSpec protojson;stdio fd 所有权
     * 移交,可空 = 该路丢弃)。0=成;负 = -errno。 */
    int create(String id, String specJson,
            in ParcelFileDescriptor stdin,
            in ParcelFileDescriptor stdout,
            in ParcelFileDescriptor stderr);

    /** 启动容器 init(created → running)。 */
    int start(String id);

    /** 阻塞至容器退出;返回退出码(0..255;信号死 = 128+signo)
     * 或负 errno。 */
    int waitExit(String id);

    /** OCI State JSON(oci.md §6;空串 = 失败)。 */
    String state(String id);

    /** 信号投递(all = 容器全进程)。 */
    int kill(String id, int signo, boolean all);

    /** 容器内第二进程(procJson = ExecProcess protojson;阻塞至其
     * 退出;stdio fd 所有权移交)。返回 = exec 进程退出码或负 errno。 */
    int exec(String id, String procJson,
            in ParcelFileDescriptor stdin,
            in ParcelFileDescriptor stdout,
            in ParcelFileDescriptor stderr);

    /** 容器冻结(running → paused)。 */
    int pause(String id);

    /** 容器解冻(paused → running)。 */
    int resume(String id);

    /** 回收容器(force 唯一形态:级联清扫,worker-lifecycle.md §6.4)。 */
    int delete(String id);

    /** ContainerInfo JSON 数组。 */
    String list();

    /** runsc argv 入口(JVM 边缘消费者;argv = \0 拼接串,阻塞至
     * 命令完成;stdio fd 所有权移交)。返回 = runsc 退出码。 */
    int runsc(String argv0,
            in ParcelFileDescriptor stdin,
            in ParcelFileDescriptor stdout,
            in ParcelFileDescriptor stderr);
}
