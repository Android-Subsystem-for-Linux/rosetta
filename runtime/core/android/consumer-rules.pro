# 保留 NDK Binder JNI 入口类与方法名，避免 R8 混淆导致动态符号查找失败。
-keep class com.github.rosetta.sys.core.ExecutorNative {
    public static native android.os.IBinder nativeCreateEndpoint(int, int, java.lang.String);
}
-keep class com.github.rosetta.sys.core.ExecutorBinder {
    public static native long nativeAdopt(android.os.IBinder);
}
