/* gofer 角色对象(gofer worker 宿主;被 sentry 持有)。
 * 无 attach 握手:就绪=attachMounts 首用自带 boot,死亡=
 * ServiceConnection+linkToDeath+LISAFS 对端死亡三路覆盖。
 * attachMounts 一次性调用,重复调用报错;重认养时 supervisor
 * 仅重绑挂 linkToDeath,无需调它。 */
package com.github.rosetta.workers;

import com.github.rosetta.workers.parcel.MountSpec;
import com.github.rosetta.workers.parcel.MountResult;

interface IGofer {
    /* 按挂载源建立 LISAFS 服务,返回每项 socketpair 端点
     * (sentry 挂进内核 VFS)。fd 所有权随 transact 移交。 */
    MountResult[] attachMounts(in List<MountSpec> sources);

    /* 进程 pid(落 supervisor 台账;attachMounts 之外的唯一读面,
     * 供 spawn 后登记,不触发 boot)。 */
    int pid();
}
