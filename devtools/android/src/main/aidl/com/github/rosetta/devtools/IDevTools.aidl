package com.github.rosetta.devtools;

import com.github.rosetta.worker.ISupervisor;
import com.github.rosetta.worker.parcel.AsyncReply;
import kotlin.Unit;

/* DevToolsRole 在独立 Worker 进程中承载活跃 CLI gRPC 会话的唯一入口。 */
interface IDevTools {
    /* 登记并启动一条发往宿主 reverse 端口的认证 gRPC 会话，立即返回。 */
    oneway void attach(int port, String token, ISupervisor supervisor, in AsyncReply<Unit> reply);
}
