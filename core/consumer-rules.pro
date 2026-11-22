# ServiceLoader uses these interface names to locate the generated SPI resources.
-keepnames interface com.github.rosetta.core.RoleFactory
-keepnames interface com.github.rosetta.core.SupervisorPlugin
# AutoService is a compile-only processor annotation, not a runtime dependency.
-dontwarn com.google.auto.service.AutoService
# Providers are discovered through SPI; actual Role instances use normal constructors.
-keep,allowoptimization class * implements com.github.rosetta.core.RoleFactory {
    public <init>();
}
-keep,allowoptimization class * implements com.github.rosetta.core.SupervisorPlugin {
    public <init>();
}
