# JNA 的 Android 规则保留 UniFFI（libasl.foundation.jni.so）与 NDK（libandroid / libbinder_ndk）
# 原生调用所需的 JNI 查找、反射访问成员、动态代理接口及异常表属性。
# https://github.com/java-native-access/jna/blob/master/www/FrequentlyAskedQuestions.md#jna-on-android
-dontwarn java.awt.*
-keepattributes Exceptions
-keep class com.sun.jna.** { *; }
-keep class * extends com.sun.jna.* { *; }
-keep interface * extends com.sun.jna.Library { *; }
-keepclassmembers class * extends com.sun.jna.* { public *; }

# Keep GcSentinel.finalize() for SystemCleaner.cleaner API 29-32 GC wakeup under R8.
-keepclassmembers class com.github.asl.foundation.os.SystemCleaner$FallbackCleaner$GcSentinel {
    protected void finalize();
}

# Keep ActivityOverride & ServiceOverride SPI contracts and provider zero-arg constructors.
-keep interface com.github.asl.foundation.split.ActivityOverride { *; }
-keep class * implements com.github.asl.foundation.split.ActivityOverride { public <init>(); }
-keep interface com.github.asl.foundation.split.ServiceOverride { *; }
-keep class * implements com.github.asl.foundation.split.ServiceOverride { public <init>(); }

# Keep ZstdBundle SPI contract and provider zero-arg constructors for ApkServiceLoader.
-keep interface com.github.asl.foundation.io.ZstdBundle { *; }
-keep class * implements com.github.asl.foundation.io.ZstdBundle { public <init>(); }

# Keep RuntimePermission SPI contract and provider zero-arg constructors for ApkServiceLoader.
-keep interface com.github.asl.foundation.os.RuntimePermission { *; }
-keep class * implements com.github.asl.foundation.os.RuntimePermission { public <init>(); }
