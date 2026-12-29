# ContainerDriver and HostFontImage SPI providers are discovered at runtime by ApkServiceLoader.
-keep interface com.github.asl.container.ContainerDriver
-keep interface com.github.asl.container.HostFontImage
-keep interface com.github.asl.container.SingletonDispatcher
-keep interface com.github.asl.container.SingletonPeeker
-keep class * implements com.github.asl.container.ContainerDriver {
    public <init>();
}
-keep class * implements com.github.asl.container.HostFontImage {
    public <init>();
}
