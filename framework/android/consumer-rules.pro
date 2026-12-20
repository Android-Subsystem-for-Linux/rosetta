# Keep JNA runtime classes used by UniFFI Kotlin bindings for libasl.android.so.
-dontwarn java.awt.*
-keep class com.sun.jna.** { *; }
-keep class * extends com.sun.jna.* { *; }
-keep interface * extends com.sun.jna.Library { *; }
-keepclassmembers class * extends com.sun.jna.* { public *; }

# Keep GcSentinel.finalize() for SystemCleaner API 29-32 GC wakeup under R8.
-keepclassmembers class com.github.asl.android.SystemCleaner$FallbackCleaner$GcSentinel {
    protected void finalize();
}
