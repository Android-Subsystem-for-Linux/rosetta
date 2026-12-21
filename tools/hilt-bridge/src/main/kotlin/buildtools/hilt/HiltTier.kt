package buildtools.hilt

import com.squareup.javapoet.ClassName

/** Standard Hilt Android component tiers supported by Split APK Dagger component generation. */
enum class HiltTier(
    val componentFqcn: String,
    val scopeClassName: ClassName,
    val componentSuffix: String,
    val builderMethodName: String,
) {
    SINGLETON(
        componentFqcn = "dagger.hilt.components.SingletonComponent",
        scopeClassName = ClassName.get("javax.inject", "Singleton"),
        componentSuffix = "SingletonC",
        builderMethodName = "",
    ),
    ACTIVITY_RETAINED(
        componentFqcn = "dagger.hilt.android.components.ActivityRetainedComponent",
        scopeClassName = ClassName.get("dagger.hilt.android.scopes", "ActivityRetainedScoped"),
        componentSuffix = "ActivityRetainedC",
        builderMethodName = "activityRetainedComponentBuilder",
    ),
    ACTIVITY(
        componentFqcn = "dagger.hilt.android.components.ActivityComponent",
        scopeClassName = ClassName.get("dagger.hilt.android.scopes", "ActivityScoped"),
        componentSuffix = "ActivityC",
        builderMethodName = "activityComponentBuilder",
    ),
    VIEW_MODEL(
        componentFqcn = "dagger.hilt.android.components.ViewModelComponent",
        scopeClassName = ClassName.get("dagger.hilt.android.scopes", "ViewModelScoped"),
        componentSuffix = "ViewModelC",
        builderMethodName = "viewModelComponentBuilder",
    ),
    FRAGMENT(
        componentFqcn = "dagger.hilt.android.components.FragmentComponent",
        scopeClassName = ClassName.get("dagger.hilt.android.scopes", "FragmentScoped"),
        componentSuffix = "FragmentC",
        builderMethodName = "fragmentComponentBuilder",
    ),
    VIEW(
        componentFqcn = "dagger.hilt.android.components.ViewComponent",
        scopeClassName = ClassName.get("dagger.hilt.android.scopes", "ViewScoped"),
        componentSuffix = "ViewC",
        builderMethodName = "viewComponentBuilder",
    ),
    VIEW_WITH_FRAGMENT(
        componentFqcn = "dagger.hilt.android.components.ViewWithFragmentComponent",
        scopeClassName = ClassName.get("dagger.hilt.android.scopes", "ViewScoped"),
        componentSuffix = "ViewWithFragmentC",
        builderMethodName = "viewWithFragmentComponentBuilder",
    ),
    SERVICE(
        componentFqcn = "dagger.hilt.android.components.ServiceComponent",
        scopeClassName = ClassName.get("dagger.hilt.android.scopes", "ServiceScoped"),
        componentSuffix = "ServiceC",
        builderMethodName = "serviceComponentBuilder",
    ),
    ;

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
