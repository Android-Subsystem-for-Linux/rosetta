# InferenceBackendProvider SPI implementations live in independent vendor Split APKs and are
# discovered at runtime by ApkServiceLoader.
-keep interface com.github.asl.sys.inference.backend.InferenceBackendProvider
-keep class com.github.asl.sys.inference.backend.PreparedBackend { *; }
-keep class com.github.asl.sys.inference.backend.VirtualDirEntry { *; }
-keep class com.github.asl.sys.inference.backend.VirtualTarZstDir { *; }
-keep class * implements com.github.asl.sys.inference.backend.InferenceBackendProvider {
    public <init>();
}
