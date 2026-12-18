# Keep JNA runtime classes used by UniFFI Kotlin bindings for libasl.foundation.so.
-dontwarn java.awt.*
-keep class com.sun.jna.** { *; }
-keep class * extends com.sun.jna.* { *; }
-keep interface * extends com.sun.jna.Library { *; }
-keepclassmembers class * extends com.sun.jna.* { public *; }
