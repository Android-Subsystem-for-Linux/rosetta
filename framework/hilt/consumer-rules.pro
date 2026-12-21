# Keep Split APK Hilt bridge SPI interface, generated contributor implementations, and ASM hook
# entry points intact under R8 shrinking and obfuscation.
-keep interface com.github.asl.hilt.FeatureHiltContributor { *; }
-keep class * implements com.github.asl.hilt.FeatureHiltContributor {
    public <init>();
}
-keep class com.github.asl.hilt.FeatureHiltContext { *; }
-keep class com.github.asl.hilt.FeatureHiltViewModelContext { *; }
-keepclassmembers class com.github.asl.hilt.FeatureHiltBridge {
    public static void inject(java.lang.Object, java.lang.Object);
    public static androidx.lifecycle.ViewModelProvider$Factory wrapViewModelFactory(androidx.lifecycle.ViewModelProvider$Factory, java.lang.Object, java.lang.Object);
}

# Keep ActivityComponentManager's retained component manager field for Splits bridging
# @InstallIn(ActivityRetainedComponent) base entry points.
-keepclassmembers class dagger.hilt.android.internal.managers.ActivityComponentManager {
    private final dagger.hilt.internal.GeneratedComponentManager activityRetainedComponentManager;
}
