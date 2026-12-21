# ServiceLoader / ApkServiceLoader uses this interface name to locate SPI resources.
-keepnames interface com.github.asl.parcel.hosted.ContainerDriver
# AutoService is a compile-only processor annotation, not a runtime dependency.
-dontwarn com.google.auto.service.AutoService
# Providers are discovered through SPI and instantiated via public no-arg constructors.
-keep,allowoptimization class * implements com.github.asl.parcel.hosted.ContainerDriver {
    public <init>();
}
