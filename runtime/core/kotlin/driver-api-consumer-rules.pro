# ContainerDriver SPI providers are discovered at runtime by ApkServiceLoader.
-keep interface com.github.asl.sys.core.ContainerDriver
-keep class * implements com.github.asl.sys.core.ContainerDriver {
    public <init>();
}
