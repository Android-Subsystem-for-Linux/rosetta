# Keep Split APK GrpcJsbServiceSpi subinterfaces and zero-arg provider implementations.
-keep interface com.github.asl.grpcjsb.GrpcJsbServiceSpi { *; }
-keep interface * implements com.github.asl.grpcjsb.GrpcJsbServiceSpi { *; }
-keep class * implements com.github.asl.grpcjsb.GrpcJsbServiceSpi {
    public <init>();
}
