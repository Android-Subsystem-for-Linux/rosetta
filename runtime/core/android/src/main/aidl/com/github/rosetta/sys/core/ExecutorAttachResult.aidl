/* IExecutor.attach 的返回载荷：序列化 ExecutorReady protobuf 与两个在 Executor 侧
 * 打开并绑定其内核 struct pid 的只读 procfs FD（移交后由 BnExecutor 析构立即关闭本地副本）。 */
package com.github.rosetta.sys.core;

parcelable ExecutorAttachResult {
    byte[] ready;
    ParcelFileDescriptor procFdDir;
    ParcelFileDescriptor procLimitsFile;
}
