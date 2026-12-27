# Keep gobind JNA runtime native bridge and callback interfaces for Native.register / libffi.
-keep class com.github.asl.gobind.GoRuntime$NativeBridge { *; }
-keep interface com.github.asl.gobind.GoRuntime$* extends com.sun.jna.Callback { *; }
-keep class * implements com.github.asl.gobind.GoRuntime$* {
    <methods>;
}
