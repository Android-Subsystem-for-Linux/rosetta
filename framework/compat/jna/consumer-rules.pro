# JNA 的 Android 规则保留 UniFFI、NDK（libandroid / libbinder_ndk）与 libc 原生调用所需的 JNI 查找、
# 反射访问成员、动态代理接口及 LastErrorException 异常表属性。
# https://github.com/java-native-access/jna/blob/master/www/FrequentlyAskedQuestions.md#jna-on-android
-dontwarn java.awt.*
-keepattributes Exceptions
-keep class com.sun.jna.** { *; }
-keep class * extends com.sun.jna.* { *; }
-keep interface * extends com.sun.jna.Library { *; }
-keepclassmembers class * extends com.sun.jna.* { public *; }
