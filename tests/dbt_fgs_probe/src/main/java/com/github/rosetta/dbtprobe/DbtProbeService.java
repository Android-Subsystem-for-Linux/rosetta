package com.github.rosetta.dbtprobe;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.Service;
import android.content.Intent;
import android.content.ComponentName;
import android.content.ServiceConnection;
import android.os.IBinder;
import android.os.ParcelFileDescriptor;
import android.os.RemoteException;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;
import android.util.Log;
import java.io.File;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicReference;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/** 两个 AMS 可见 FGS 进程运行同一产品执行路径,可额外加载 Go 运行时。 */
public abstract class DbtProbeService extends Service {
    public static final class A extends DbtProbeService {}
    public static final class B extends DbtProbeService {}
    private final AtomicBoolean started = new AtomicBoolean();
    private static native String runNative(String directory, IProbeWriter writer, boolean executionFilter);
    private static native boolean prepareSignals();
    private static native boolean startGo();
    private static native boolean stopGo();
    private static volatile byte[] artAllocation;
    private final IProbeWriter.Stub writer = new IProbeWriter.Stub() {
        @Override public int write(ParcelFileDescriptor file, long offset, byte[] bytes) throws RemoteException {
            try (ParcelFileDescriptor owned = file) {
                int written = 0;
                while (written < bytes.length) {
                    try {
                        int count = Os.pwrite(owned.getFileDescriptor(), bytes, written, bytes.length - written, offset + written);
                        if (count <= 0) throw new IllegalStateException("pwrite 未前进");
                        written += count;
                    } catch (ErrnoException error) {
                        if (error.errno != OsConstants.EINTR) throw error;
                    }
                }
                int pid = android.os.Process.myPid();
                Log.i("RosettaDbtWriter", "pid=" + pid + " offset=" + offset + " bytes=" + bytes.length);
                return pid;
            } catch (Exception error) {
                throw new RemoteException("探针远程写入失败: " + error);
            }
        }
    };

    // 从原生探针调用。传递宿主 FD 编号仅限本进程，Binder 编组的是 FD。
    private static int writeRemote(IProbeWriter writer, int fd, long offset, byte[] bytes) throws Exception {
        try (ParcelFileDescriptor file = ParcelFileDescriptor.fromFd(fd)) {
            return writer.write(file, offset, bytes);
        }
    }

    private static void artActivity(AtomicBoolean active, AtomicReference<Throwable> failure) {
        try {
            int round = 0;
            while (active.get()) {
                artAllocation = new byte[1 << 20];
                artAllocation[artAllocation.length - 1] = 1;
                Object missing = null;
                try {
                    missing.toString();
                    throw new AssertionError("ART 空指针没有抛出异常");
                } catch (NullPointerException expected) {
                    // 持续运行 ART 的分配/异常路径,与原生 guest 并发。
                }
                if (++round % 10 == 0) System.gc();
                Thread.sleep(50);
            }
        } catch (Throwable error) {
            failure.set(error);
        }
    }

    @Override public void onCreate() {
        super.onCreate();
        NotificationManager manager = getSystemService(NotificationManager.class);
        manager.createNotificationChannel(new NotificationChannel("dbt-probe", "DBT 产品路径探针", NotificationManager.IMPORTANCE_LOW));
        startForeground(0x7300 + (this instanceof A ? 1 : 2), new Notification.Builder(this,"dbt-probe")
            .setContentTitle("DBT 产品路径探针").setSmallIcon(android.R.drawable.stat_notify_more).build());
    }
    @Override public int onStartCommand(Intent intent,int flags,int startId) {
        if (started.compareAndSet(false,true)) {
            boolean go = intent != null && intent.getBooleanExtra("load_go",false);
            String order = intent == null ? null : intent.getStringExtra("signal_order");
            if (order == null) order = go ? "go_before" : "rust_only";
            final String signalOrder = order;
            final String runId = intent != null && intent.hasExtra("run_id") ? intent.getStringExtra("run_id") : "manual";
            final boolean crossProcess = intent != null && intent.getBooleanExtra("cross_process", false);
            final boolean executionFilter = intent == null || intent.getBooleanExtra("execution_filter", true);
            new Thread(() -> {
                AtomicBoolean artActive = new AtomicBoolean(true);
                AtomicReference<Throwable> artFailure = new AtomicReference<>();
                Thread art = new Thread(() -> artActivity(artActive, artFailure), "dbt-art-activity");
                art.setDaemon(true);
                CountDownLatch connected = new CountDownLatch(1);
                AtomicReference<IProbeWriter> remote = new AtomicReference<>();
                ServiceConnection connection = new ServiceConnection() {
                    @Override public void onServiceConnected(ComponentName name, IBinder binder) {
                        remote.set(IProbeWriter.Stub.asInterface(binder));
                        connected.countDown();
                    }
                    @Override public void onServiceDisconnected(ComponentName name) { remote.set(null); }
                    @Override public void onNullBinding(ComponentName name) { connected.countDown(); }
                };
                boolean bound = false;
                try {
                    Log.i("RosettaDbtProbe", "BEGIN role=" + getClass().getSimpleName() + " signal_order=" + signalOrder + " run_id=" + runId);
                    if (!signalOrder.equals("go_before") && !signalOrder.equals("go_after") && !signalOrder.equals("rust_only")) {
                        throw new IllegalArgumentException("未知 signal_order=" + signalOrder);
                    }
                    System.loadLibrary("a64shim_probes");
                    if (signalOrder.equals("go_after") && !prepareSignals()) {
                        throw new IllegalStateException("Rust 信号处理器预安装失败");
                    }
                    boolean withGo = !signalOrder.equals("rust_only");
                    if (withGo) {
                        System.loadLibrary("goprobe");
                        if (!startGo()) throw new IllegalStateException("Go 的初始化、空指针或通知检查失败");
                    }
                    if (crossProcess) {
                        Class<?> peer = this instanceof A ? B.class : A.class;
                        bound = bindService(new Intent(this, peer), connection, BIND_AUTO_CREATE | BIND_IMPORTANT);
                        if (!bound || !connected.await(10, TimeUnit.SECONDS) || remote.get() == null) {
                            throw new IllegalStateException("写入方 Service 绑定失败");
                        }
                    }
                    art.start();
                    String result = runNative(new File(getCacheDir(),"dbt-probe").getAbsolutePath(), remote.get(), executionFilter);
                    if (result == null || !result.startsWith("{\"result\":\"PASS\"")) {
                        throw new IllegalStateException("原生探针失败: " + result);
                    }
                    artActive.set(false);
                    art.join(5000);
                    if (art.isAlive()) throw new IllegalStateException("ART 活动未退出");
                    if (artFailure.get() != null) throw new IllegalStateException("ART 活动失败", artFailure.get());
                    if (withGo) {
                        if (!startGo()) throw new IllegalStateException("DBT 执行后的 Go 信号检查失败");
                        if (!stopGo()) throw new IllegalStateException("Go GC 活动未退出");
                    }
                    Log.i("RosettaDbtProbe", "role=" + getClass().getSimpleName() + " pid=" + android.os.Process.myPid() + " signal_order=" + signalOrder + " run_id=" + runId + " art_activity=PASS " + result);
                } catch (Throwable error) {
                    artActive.set(false);
                    Log.e("RosettaDbtProbe", "role=" + getClass().getSimpleName() + " signal_order=" + signalOrder + " run_id=" + runId + " 探针异常",error);
                } finally {
                    if (bound) unbindService(connection);
                }
                android.os.Process.killProcess(android.os.Process.myPid());
            },"dbt-product-probe").start();
        }
        return START_NOT_STICKY;
    }
    @Override public IBinder onBind(Intent intent) { return writer; }
}
