// IWorker.aidl —— 壳观测面(最小面;认领/收割的正确性全在槽位
// 文件协议(SlotStore),不经本面)。
package com.github.rosetta.workers;

import com.github.rosetta.workers.WorkerStatus;

interface IWorker {
    /** 观测态(定型 parcelable;字段见 WorkerStatus)。 */
    WorkerStatus status();
}
