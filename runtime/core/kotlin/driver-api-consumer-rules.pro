# ContainerDriver SPI providers are discovered at runtime by ApkServiceLoader.
-keep interface com.github.asl.sys.core.ContainerDriver
-keep interface com.github.asl.sys.core.SingletonDispatcher
-keep interface com.github.asl.sys.core.SingletonPeeker
-keep class * implements com.github.asl.sys.core.ContainerDriver {
    public <init>();
}
