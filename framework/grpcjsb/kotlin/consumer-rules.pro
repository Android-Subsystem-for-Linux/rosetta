# Keep Split APK GrpcJsbServiceContributor SPI contract and provider zero-arg constructors.
-keep interface com.github.asl.grpcjsb.GrpcJsbServiceContributor { *; }
-keep class * implements com.github.asl.grpcjsb.GrpcJsbServiceContributor {
    public <init>();
}
