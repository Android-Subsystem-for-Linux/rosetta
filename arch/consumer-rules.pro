# ServiceLoader uses this interface name to locate the generated SPI resources.
-keepnames interface com.github.rosetta.arch.RoleFactory
# AutoService is a compile-only processor annotation, not a runtime dependency.
-dontwarn com.google.auto.service.AutoService
# Providers are discovered through SPI; actual instances use normal constructors.
-keep,allowoptimization class * implements com.github.rosetta.arch.RoleFactory {
    public <init>();
}
