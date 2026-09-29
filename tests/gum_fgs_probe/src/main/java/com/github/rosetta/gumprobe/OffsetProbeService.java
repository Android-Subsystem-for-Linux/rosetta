package com.github.rosetta.gumprobe;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.Service;
import android.content.Intent;
import android.os.Build;
import android.os.IBinder;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;
import android.util.Log;

import java.io.FileDescriptor;
import java.util.concurrent.atomic.AtomicBoolean;

/** 只验证 ART 管理的两个 FGS 进程能否各自持有同容量的地址窗口。 */
public abstract class OffsetProbeService extends Service {
    private static final String TAG = "GumOffsetProbe";
    private static final String CHANNEL = "gum-offset-probe";
    private static final long LOW_GUEST_PAGE = 2L << 30;
    private static final long PAGE = 4096;
    // Linux UAPI MAP_FIXED_NOREPLACE；只用于探针强制验证 B₁ 与 B₂ 不同。
    private static final int MAP_FIXED_NOREPLACE = 0x100000;
    private volatile long base;
    private volatile long capacity;
    private FileDescriptor floorFd;
    private final AtomicBoolean started = new AtomicBoolean();

    private static native void runOffsetNative(long base);
    private static native void runBenchNative(long base, int kind);
    private static native void runInterruptNative(long base, int kind);
    private static native void runFaultNative(long base);
    private static native void runEntryNative();
    private static native void runCallEntryNative();
    private static native void runCallOffsetEntryNative(long base);
    private static native void runProductWindowNative();
    private static native void runGuardNative(long base);
    private static native void runPollBenchNative(long base, boolean raw);
    private static native void runCodeMapNative(long base);
    private static native void runCodeMapFaultNative(long base);

    public static final class A extends OffsetProbeService {}
    public static final class B extends OffsetProbeService {}

    @Override public void onCreate() {
        super.onCreate();
        NotificationManager manager = getSystemService(NotificationManager.class);
        manager.createNotificationChannel(new NotificationChannel(
            CHANNEL, "Gum 地址探针", NotificationManager.IMPORTANCE_LOW));
        Notification note = new Notification.Builder(this, CHANNEL)
            .setContentTitle("Gum 地址探针")
            .setContentText(getClass().getSimpleName())
            .setSmallIcon(android.R.drawable.stat_notify_more)
            .build();
        startForeground(0x7200 + (this instanceof A ? 1 : 2), note);
    }

    private void runProbe(String mode) {
        if ("product_window_go".equals(mode)) {
            try {
                Thread.sleep(5000);
                System.loadLibrary("goprobe");
                System.loadLibrary("a64shim_probes");
                runProductWindowNative();
            } catch (InterruptedException | UnsatisfiedLinkError e) {
                Log.e(TAG, "result=PRODUCT_WINDOW_SETUP_FAIL", e);
            }
            return;
        }
        final long[] candidates = {256L << 30, 128L << 30, 64L << 30, 32L << 30, 16L << 30};
        final long[] hints = this instanceof A
            ? new long[] {64L << 30, 48L << 30, 32L << 30}
            : new long[] {80L << 30, 48L << 30, 32L << 30, 96L << 30, 112L << 30};
        if (Build.VERSION.SDK_INT < 30) {
            Log.e(TAG, "result=UNSUPPORTED_JAVA_MEMFD pid=" + android.os.Process.myPid());
            return;
        }
        try {
            floorFd = Os.memfd_create("gum-guest-floor", OsConstants.MFD_CLOEXEC);
            for (long size : candidates) {
                for (long hint : hints) {
                    try {
                        long got = Os.mmap(hint, size, OsConstants.PROT_NONE,
                            OsConstants.MAP_SHARED | MAP_FIXED_NOREPLACE, floorFd, 0);
                        if (got != hint) {
                            Os.munmap(got, size);
                            continue;
                        }
                        base = got;
                        capacity = size;
                        break;
                    } catch (ErrnoException e) {
                        Log.i(TAG, "candidate_gib=" + (size >> 30)
                            + " hint_gib=" + (hint >> 30) + " errno=" + e.errno);
                    }
                }
                if (base != 0) break;
            }
            if (base == 0) {
                Log.e(TAG, "result=NO_WINDOW pid=" + android.os.Process.myPid());
                return;
            }
            FileDescriptor pageFd = Os.memfd_create("gum-guest-low-page", OsConstants.MFD_CLOEXEC);
            Os.ftruncate(pageFd, PAGE);
            long physical = Math.addExact(base, LOW_GUEST_PAGE);
            long mapped = Os.mmap(physical, PAGE,
                OsConstants.PROT_READ | OsConstants.PROT_WRITE,
                OsConstants.MAP_SHARED | OsConstants.MAP_FIXED, pageFd, 0);
            if (mapped != physical) {
                throw new AssertionError("固定逻辑页没有映射到预留窗口内");
            }
            long restored = Os.mmap(physical, PAGE, OsConstants.PROT_NONE,
                OsConstants.MAP_SHARED | OsConstants.MAP_FIXED, floorFd, 0);
            if (restored != physical) {
                throw new AssertionError("解除 guest 映射未恢复底板");
            }
            Os.close(pageFd);
            Log.i(TAG, "result=PASS role=" + getClass().getSimpleName()
                + " pid=" + android.os.Process.myPid()
                + " base=" + base + " capacity_gib=" + (capacity >> 30)
                + " logical_page=" + LOW_GUEST_PAGE
                + " mapped_and_restored=1");
            if (capacity == (256L << 30)) {
                // 先让 AMS 的 FGS 状态可观察，再在同一 Service PID 的
                // 原生线程执行偏移代码；native 探针会记录结果并退出本 PID。
                Thread.sleep(5000);
                if (mode != null && mode.endsWith("_go")) {
                    System.loadLibrary("goprobe");
                    mode = mode.substring(0, mode.length() - 3);
                    Log.i(TAG, "go_runtime_loaded pid=" + android.os.Process.myPid());
                }
                System.loadLibrary("a64shim_probes");
                Log.i(TAG, "native_start role=" + getClass().getSimpleName()
                    + " pid=" + android.os.Process.myPid() + " base=" + base);
                if ("poll_bench".equals(mode) || "poll_bench_raw".equals(mode)) {
                    runPollBenchNative(base, "poll_bench_raw".equals(mode));
                } else if ("guard".equals(mode)) {
                    runGuardNative(base);
                } else if ("entry".equals(mode)) {
                    runEntryNative();
                } else if ("entry_call".equals(mode)) {
                    runCallEntryNative();
                } else if ("entry_call_offset".equals(mode)) {
                    runCallOffsetEntryNative(base);
                } else if ("code_map".equals(mode)) {
                    runCodeMapNative(base);
                } else if ("code_map_fault".equals(mode)) {
                    runCodeMapFaultNative(base);
                } else if ("fault".equals(mode)) {
                    runFaultNative(base);
                } else if ("interrupt".equals(mode) || "interrupt_jit".equals(mode)
                    || "interrupt_threads".equals(mode) || "interrupt_direct".equals(mode)
                    || "interrupt_preserve".equals(mode)) {
                    runInterruptNative(base, "interrupt_jit".equals(mode) ? 1
                        : "interrupt_threads".equals(mode) ? 2
                        : "interrupt_direct".equals(mode) ? 3
                        : "interrupt_preserve".equals(mode) ? 4 : 0);
                } else if ("bench".equals(mode) || "bench_raw".equals(mode) || "bench_pair".equals(mode)) {
                    runBenchNative(base, "bench_raw".equals(mode) ? 1 : "bench_pair".equals(mode) ? 2 : 0);
                } else {
                    runOffsetNative(base);
                }
                Log.e(TAG, "native 探针意外返回");
            }
        } catch (ErrnoException | ArithmeticException e) {
            Log.e(TAG, "result=FAIL pid=" + android.os.Process.myPid(), e);
        } catch (InterruptedException | UnsatisfiedLinkError e) {
            Log.e(TAG, "result=NATIVE_SETUP_FAIL pid=" + android.os.Process.myPid(), e);
        }
    }

    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        if (started.compareAndSet(false, true)) {
            String mode = intent == null ? "offset" : intent.getStringExtra("probe_mode");
            new Thread(() -> runProbe(mode), "gum-offset-probe").start();
        }
        return START_NOT_STICKY;
    }

    @Override public IBinder onBind(Intent intent) { return null; }

    @Override public void onDestroy() {
        if (base != 0 && capacity != 0) {
            try { Os.munmap(base, capacity); } catch (ErrnoException e) { Log.e(TAG, "munmap", e); }
        }
        if (floorFd != null) {
            try { Os.close(floorFd); } catch (ErrnoException e) { Log.e(TAG, "close", e); }
        }
        super.onDestroy();
    }
}
