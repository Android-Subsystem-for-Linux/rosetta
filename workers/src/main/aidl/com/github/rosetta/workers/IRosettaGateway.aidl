// OCI 容器与 runsc 的接入面；gateway 将请求交给当前编排者。
package com.github.rosetta.workers;

interface IRosettaGateway {
    /** 建容器(specJson = OCI config.json;stdio fd 所有权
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

    /** OCI State JSON；空串表示失败。 */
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

    /** 回收容器及其工作进程。 */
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
