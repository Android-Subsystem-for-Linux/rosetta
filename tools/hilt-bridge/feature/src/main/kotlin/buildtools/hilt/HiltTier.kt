package buildtools.hilt

import com.squareup.javapoet.ClassName

/** Standard Hilt Android component tiers supported by Split APK Dagger component generation. */
enum class HiltTier(
    val componentClassName: ClassName,
    val scopeClassNames: List<ClassName>,
    val componentSuffix: String,
    val builderMethodName: String,
) {
    SINGLETON(
        componentClassName = ClassName.get("dagger.hilt.components", "SingletonComponent"),
        scopeClassNames = listOf(
            ClassName.get("javax.inject", "Singleton"),
            ClassName.get("jakarta.inject", "Singleton"),
        ),
        componentSuffix = "SingletonC",
        builderMethodName = "",
    ),
    ACTIVITY_RETAINED(
        componentClassName = ClassName.get(
            "dagger.hilt.android.components",
            "ActivityRetainedComponent",
        ),
        scopeClassNames = listOf(
            ClassName.get("dagger.hilt.android.scopes", "ActivityRetainedScoped"),
        ),
        componentSuffix = "ActivityRetainedC",
        builderMethodName = "activityRetainedComponentBuilder",
    ),
    ACTIVITY(
        componentClassName = ClassName.get("dagger.hilt.android.components", "ActivityComponent"),
        scopeClassNames = listOf(ClassName.get("dagger.hilt.android.scopes", "ActivityScoped")),
        componentSuffix = "ActivityC",
        builderMethodName = "activityComponentBuilder",
    ),
    VIEW_MODEL(
        componentClassName = ClassName.get(
            "dagger.hilt.android.components",
            "ViewModelComponent",
        ),
        scopeClassNames = listOf(ClassName.get("dagger.hilt.android.scopes", "ViewModelScoped")),
        componentSuffix = "ViewModelC",
        builderMethodName = "viewModelComponentBuilder",
    ),
    FRAGMENT(
        componentClassName = ClassName.get("dagger.hilt.android.components", "FragmentComponent"),
        scopeClassNames = listOf(ClassName.get("dagger.hilt.android.scopes", "FragmentScoped")),
        componentSuffix = "FragmentC",
        builderMethodName = "fragmentComponentBuilder",
    ),
    VIEW(
        componentClassName = ClassName.get("dagger.hilt.android.components", "ViewComponent"),
        scopeClassNames = listOf(ClassName.get("dagger.hilt.android.scopes", "ViewScoped")),
        componentSuffix = "ViewC",
        builderMethodName = "viewComponentBuilder",
    ),
    VIEW_WITH_FRAGMENT(
        componentClassName = ClassName.get(
            "dagger.hilt.android.components",
            "ViewWithFragmentComponent",
        ),
        scopeClassNames = listOf(ClassName.get("dagger.hilt.android.scopes", "ViewScoped")),
        componentSuffix = "ViewWithFragmentC",
        builderMethodName = "viewWithFragmentComponentBuilder",
    ),
    SERVICE(
        componentClassName = ClassName.get("dagger.hilt.android.components", "ServiceComponent"),
        scopeClassNames = listOf(ClassName.get("dagger.hilt.android.scopes", "ServiceScoped")),
        componentSuffix = "ServiceC",
        builderMethodName = "serviceComponentBuilder",
    ),
    ;

    val componentFqcn: String
        get() = componentClassName.canonicalName()

    fun parent(): HiltTier? = when (this) {
        SINGLETON -> null
        ACTIVITY_RETAINED, SERVICE -> SINGLETON
        ACTIVITY, VIEW_MODEL -> ACTIVITY_RETAINED
        FRAGMENT, VIEW -> ACTIVITY
        VIEW_WITH_FRAGMENT -> FRAGMENT
    }

    fun ancestorChain(): List<HiltTier> = buildList {
        var cur: HiltTier? = this@HiltTier
        while (cur != null) {
            add(cur)
            cur = cur.parent()
        }
    }

    fun componentClassName(packageName: String, bridgeName: String): ClassName =
        ClassName.get(packageName, "$bridgeName$componentSuffix")

    fun bridgeModuleClassName(packageName: String, bridgeName: String): ClassName =
        ClassName.get(packageName, "$bridgeName${componentSuffix}_BaseBridgeModule")

    fun builtinModuleClassName(packageName: String, bridgeName: String): ClassName =
        ClassName.get(packageName, "$bridgeName${componentSuffix}_BuiltinModule")

    companion object {
        private val byComponentFqcn = entries.associateBy { it.componentFqcn }

        fun fromComponentFqcn(fqcn: String): HiltTier? = byComponentFqcn[fqcn]
    }
}
