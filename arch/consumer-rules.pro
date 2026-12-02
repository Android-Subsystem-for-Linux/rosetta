# ServiceLoader uses these interface names to locate the generated SPI resources.
-keepnames interface com.github.rosetta.arch.RoleFactory
-keepnames interface com.github.rosetta.arch.ExtensionFactory
# AutoService is a compile-only processor annotation, not a runtime dependency.
-dontwarn com.google.auto.service.AutoService
# Providers are discovered through SPI; actual instances use normal constructors.
-keep,allowoptimization class * implements com.github.rosetta.arch.RoleFactory {
    public <init>();
}
-keep,allowoptimization class * implements com.github.rosetta.arch.ExtensionFactory {
    public <init>();
}
