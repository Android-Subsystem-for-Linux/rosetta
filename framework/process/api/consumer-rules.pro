# ServiceLoader uses this base class name to locate the generated SPI resources.
-keepnames class com.github.asl.process.EmployeeFactory
# AutoService is a compile-only processor annotation, not a runtime dependency.
-dontwarn com.google.auto.service.AutoService
# Providers are discovered through SPI; actual instances use normal constructors.
-keep,allowoptimization class * extends com.github.asl.process.EmployeeFactory {
    public <init>();
}
-keepnames interface com.github.asl.process.SupervisorNotificationConfig
-keep,allowoptimization class * implements com.github.asl.process.SupervisorNotificationConfig {
    public <init>();
}
