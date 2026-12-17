# JNA 的 Android 规则保留 UniFFI 与 NDK（libandroid / libbinder_ndk）原生调用所需的 JNI 查找与反射访问成员。
# https://github.com/java-native-access/jna/blob/master/www/FrequentlyAskedQuestions.md#jna-on-android
-dontwarn java.awt.*
-keep class com.sun.jna.* { *; }
-keep class * extends com.sun.jna.* { *; }
-keepclassmembers class * extends com.sun.jna.* { public *; }
