package com.github.rosetta.workers;

import com.github.rosetta.workers.parcel.WorkerIdentity;
import com.github.rosetta.workers.ISupervisor;

/* Service 的宿主壳。身份查询不加载 Go/Rust,使初始化失败也可定位并回收。
 * role 返回另一个 Binder 对象,其实际逻辑留在所属进程的 Go/Rust 中。 */
interface ISystem {
    WorkerIdentity identity();
    void register(in ISupervisor host);
    IBinder role();
    oneway void stop();
}
