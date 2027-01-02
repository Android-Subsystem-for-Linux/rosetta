# Keep Split APK Hilt bridge SPI interface, generated contributor implementations, and ASM hook
# entry points intact under R8 shrinking and obfuscation.
-keep interface com.github.asl.hilt.FeatureHiltContributor { *; }
-keep class * implements com.github.asl.hilt.FeatureHiltContributor {
    public <init>();
}
-keep class com.github.asl.hilt.FeatureHiltContext { *; }
-keep class com.github.asl.hilt.FeatureHiltViewModelContext { *; }
-keep class com.github.asl.hilt.FeatureHiltBridge {
    public static void inject(java.lang.Object, java.lang.Object, java.lang.Class);
    public static androidx.lifecycle.ViewModelProvider$Factory wrapViewModelFactory(androidx.lifecycle.ViewModelProvider$Factory, java.lang.Object);
}
