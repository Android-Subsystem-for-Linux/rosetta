# JNA's documented Android rules preserve JNI lookups and reflected Structure/Library members.
# https://github.com/java-native-access/jna/blob/master/www/FrequentlyAskedQuestions.md#jna-on-android
# JNA includes desktop AWT helpers; Android has no java.awt implementation.
-dontwarn java.awt.*
-keep class com.sun.jna.* { *; }
-keep class * extends com.sun.jna.* { *; }
-keepclassmembers class * extends com.sun.jna.* { public *; }
