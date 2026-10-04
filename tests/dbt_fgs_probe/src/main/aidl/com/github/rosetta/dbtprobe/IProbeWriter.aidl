package com.github.rosetta.dbtprobe;
import android.os.ParcelFileDescriptor;

// 诊断写入方：FD 由 Binder 复制，返回真实写入进程 PID。
interface IProbeWriter {
    int write(in ParcelFileDescriptor file, long offset, in byte[] bytes);
}
