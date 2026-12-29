# Keep VulkanDriverSplitProvider SPI contract and provider zero-arg constructors for
# ApkServiceLoader across independent optional Vulkan driver Split APKs.
-keep interface com.github.asl.sys.graphics.VulkanDriverSplitProvider { *; }
-keep class * implements com.github.asl.sys.graphics.VulkanDriverSplitProvider {
    public <init>();
}
