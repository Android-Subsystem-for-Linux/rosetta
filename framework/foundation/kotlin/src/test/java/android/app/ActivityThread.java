package android.app;

/** Pure-JVM test stub supplying a process Application instance for ProcessContext resolution. */
public final class ActivityThread {
    private static final Application APP = new Application();

    private ActivityThread() {}

    public static Application currentApplication() {
        return APP;
    }
}
