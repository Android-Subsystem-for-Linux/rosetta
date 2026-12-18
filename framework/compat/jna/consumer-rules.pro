# JNA 的 Android 规则保留 UniFFI 与 NDK（libandroid / libbinder_ndk）原生调用所需的 JNI 查找、
# 反射访问成员、动态代理接口及异常表属性。
# https://github.com/java-native-access/jna/blob/master/www/FrequentlyAskedQuestions.md#jna-on-android
-dontwarn java.awt.*
-keepattributes Exceptions
-keep class com.sun.jna.** { *; }
-keep class * extends com.sun.jna.* { *; }
-keep interface * extends com.sun.jna.Library { *; }
-keepclassmembers class * extends com.sun.jna.* { public *; }
