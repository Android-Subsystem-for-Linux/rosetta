package buildtools.hilt

import com.squareup.javapoet.ClassName
import com.squareup.javapoet.CodeBlock
import com.squareup.javapoet.JavaFile
import com.squareup.javapoet.MethodSpec
import com.squareup.javapoet.ParameterizedTypeName
import com.squareup.javapoet.TypeName
import com.squareup.javapoet.TypeSpec
import com.squareup.javapoet.WildcardTypeName
import javax.lang.model.element.Modifier

/**
 * Generates a completely stateless `<Name>HiltContributor` implementing the caller-configured SPI
 * interface: static metadata queries (`injectorComponent`, `ownsViewModel`, `ownsEntryPoint`),
 * pure component factories for active tiers only, exact-class `inject`, and ViewModel accessors.
 */
object FeatureContributorCodegen {
    private val ENTRY_POINTS = ClassName.get("dagger.hilt", "EntryPoints")
    private val VIEW_MODEL = ClassName.get("androidx.lifecycle", "ViewModel")
    private val VIEW_MODEL_COMPONENT_BUILDER =
        ClassName.get("dagger.hilt.android.internal.builders", "ViewModelComponentBuilder")
    private val ANDROID_APPLICATION = ClassName.get("android.app", "Application")

    private val CLASS_WILDCARD = ParameterizedTypeName.get(
        ClassName.get(Class::class.java),
        WildcardTypeName.subtypeOf(TypeName.OBJECT),
    )
    private val VIEW_MODEL_CLASS_WILDCARD = ParameterizedTypeName.get(
        ClassName.get(Class::class.java),
        WildcardTypeName.subtypeOf(VIEW_MODEL),
    )

    private data class SubcomponentFactorySpec(
        val tier: HiltTier,
        val methodName: String,
        val parentParamName: String,
        val bindMethodName: String,
        val bindContextGetter: String,
        val baseComponentGetter: String,
        val usesViewModelContext: Boolean = false,
    )

    private val SUBCOMPONENT_SPECS = listOf(
        SubcomponentFactorySpec(
            tier = HiltTier.ACTIVITY_RETAINED,
            methodName = "createActivityRetainedComponent",
            parentParamName = "singletonComponent",
            bindMethodName = "activityRetainedLifecycle",
            bindContextGetter = "getRetainedLifecycle",
            baseComponentGetter = "getBaseActivityRetainedComponent",
            usesViewModelContext = true,
        ),
        SubcomponentFactorySpec(
            tier = HiltTier.ACTIVITY,
            methodName = "createActivityComponent",
            parentParamName = "activityRetainedComponent",
            bindMethodName = "activity",
            bindContextGetter = "getActivity",
            baseComponentGetter = "getBaseActivityComponent",
        ),
        SubcomponentFactorySpec(
            tier = HiltTier.FRAGMENT,
            methodName = "createFragmentComponent",
            parentParamName = "activityComponent",
            bindMethodName = "fragment",
            bindContextGetter = "getFragment",
            baseComponentGetter = "getBaseFragmentComponent",
        ),
        SubcomponentFactorySpec(
            tier = HiltTier.VIEW,
            methodName = "createViewComponent",
            parentParamName = "activityComponent",
            bindMethodName = "view",
            bindContextGetter = "getView",
            baseComponentGetter = "getBaseViewComponent",
        ),
        SubcomponentFactorySpec(
            tier = HiltTier.VIEW_WITH_FRAGMENT,
            methodName = "createViewWithFragmentComponent",
            parentParamName = "fragmentComponent",
            bindMethodName = "view",
            bindContextGetter = "getView",
            baseComponentGetter = "getBaseViewWithFragmentComponent",
        ),
        SubcomponentFactorySpec(
            tier = HiltTier.SERVICE,
            methodName = "createServiceComponent",
            parentParamName = "singletonComponent",
            bindMethodName = "service",
            bindContextGetter = "getService",
            baseComponentGetter = "getBaseServiceComponent",
        ),
    )

    fun contributorClassName(model: FeatureBridgeModel): ClassName =
        ClassName.get(model.packageName, "${model.bridgeName}HiltContributor")

    fun generate(model: FeatureBridgeModel): JavaFile {
        val className = contributorClassName(model)
        val allInjectors = model.allInjectors()
        val type = TypeSpec.classBuilder(className)
            .addModifiers(Modifier.PUBLIC, Modifier.FINAL)
            .addSuperinterface(model.contributorInterface)
            .addMethod(MethodSpec.constructorBuilder().addModifiers(Modifier.PUBLIC).build())
            .apply {
                if (allInjectors.isNotEmpty()) {
                    addMethod(buildInjectorComponentMethod(allInjectors))
                }
                if (model.needViewModel) {
                    addMethod(buildOwnsViewModelMethod(model))
                }
                if (model.entryPointsByTier.values.any { it.isNotEmpty() }) {
                    addMethod(buildOwnsEntryPointMethod(model))
                }
                addMethod(buildCreateSingletonMethod(model))
                for (spec in SUBCOMPONENT_SPECS) {
                    if (model.isTierActive(spec.tier)) {
                        addMethod(buildCreateSubcomponentMethod(model, spec))
                    }
                }
                if (allInjectors.isNotEmpty()) {
                    addMethod(buildInjectMethod(model, allInjectors))
                }
                if (model.needViewModel) {
                    addMethod(buildViewModelKeysMethod(model))
                    addMethod(buildViewModelComponentBuilderMethod(model))
                }
            }
            .build()
        return JavaFile.builder(model.packageName, type).build()
    }

    private fun buildInjectorComponentMethod(
        injectors: List<FeatureBridgeModel.InjectorSpec>,
    ): MethodSpec = MethodSpec.methodBuilder("injectorComponent")
        .addAnnotation(Override::class.java)
        .addModifiers(Modifier.PUBLIC)
        .addParameter(CLASS_WILDCARD, "targetClass")
        .returns(CLASS_WILDCARD)
        .apply {
            for (injector in injectors) {
                beginControlFlow("if (targetClass == \$T.class)", injector.targetClassName)
                    .addStatement("return \$T.class", injector.tier.componentClassName)
                    .endControlFlow()
            }
            addStatement("return null")
        }
        .build()

    private fun buildOwnsViewModelMethod(model: FeatureBridgeModel): MethodSpec {
        val checks = CodeBlock.join(
            model.viewModelClasses.map { CodeBlock.of("modelClass == \$T.class", it) },
            " || ",
        )
        return MethodSpec.methodBuilder("ownsViewModel")
            .addAnnotation(Override::class.java)
            .addModifiers(Modifier.PUBLIC)
            .addParameter(VIEW_MODEL_CLASS_WILDCARD, "modelClass")
            .returns(TypeName.BOOLEAN)
            .addStatement("return \$L", checks)
            .build()
    }

    private fun buildOwnsEntryPointMethod(model: FeatureBridgeModel): MethodSpec =
        MethodSpec.methodBuilder("ownsEntryPoint")
            .addAnnotation(Override::class.java)
            .addModifiers(Modifier.PUBLIC)
            .addParameter(CLASS_WILDCARD, "componentClass")
            .addParameter(CLASS_WILDCARD, "entryPoint")
            .returns(TypeName.BOOLEAN)
            .apply {
                for (tier in HiltTier.entries) {
                    val eps = model.entryPointsByTier[tier].orEmpty()
                    if (eps.isEmpty()) continue
                    val checks = CodeBlock.join(
                        eps.map { CodeBlock.of("entryPoint == \$T.class", it) },
                        " || ",
                    )
                    beginControlFlow("if (componentClass == \$T.class)", tier.componentClassName)
                        .addStatement("return \$L", checks)
                        .endControlFlow()
                }
                addStatement("return false")
            }
            .build()

    private fun buildCreateSingletonMethod(model: FeatureBridgeModel): MethodSpec {
        val comp = HiltTier.SINGLETON.componentClassName(model.packageName, model.bridgeName)
        val dagger = ClassName.get(model.packageName, "Dagger${model.bridgeName}SingletonC")
        return MethodSpec.methodBuilder("createSingletonComponent")
            .addAnnotation(Override::class.java)
            .addModifiers(Modifier.PUBLIC)
            .addParameter(ANDROID_APPLICATION, "application")
            .addParameter(TypeName.OBJECT, "baseSingletonComponent")
            .returns(TypeName.OBJECT)
            .addStatement("\$T.Builder builder = \$T.builder()", comp, dagger)
            .apply {
                if (FeatureModuleCodegen.needsBindsInstance(model, HiltTier.SINGLETON)) {
                    addStatement("builder.application(application)")
                }
                addBaseBridgeCalls(this, model, HiltTier.SINGLETON, "baseSingletonComponent")
            }
            .addStatement("return builder.build()")
            .build()
    }

    private fun buildCreateSubcomponentMethod(
        model: FeatureBridgeModel,
        spec: SubcomponentFactorySpec,
    ): MethodSpec {
        val tier = spec.tier
        val parentTier = requireNotNull(tier.parent()) { "Missing parent tier for $tier" }
        val parentComp = parentTier.componentClassName(model.packageName, model.bridgeName)
        val comp = tier.componentClassName(model.packageName, model.bridgeName)
        val contextType = if (spec.usesViewModelContext) {
            model.viewModelContextClass
        } else {
            model.contextClass
        }
        val bridges = model.baseEntryPointsByTier[tier].orEmpty()
        return MethodSpec.methodBuilder(spec.methodName)
            .addAnnotation(Override::class.java)
            .addModifiers(Modifier.PUBLIC)
            .addParameter(TypeName.OBJECT, spec.parentParamName)
            .addParameter(contextType, "context")
            .returns(TypeName.OBJECT)
            .addStatement(
                "\$T.Builder builder = ((\$T) \$L).\$L()",
                comp,
                parentComp,
                spec.parentParamName,
                tier.builderMethodName,
            )
            .apply {
                if (FeatureModuleCodegen.needsBindsInstance(model, tier)) {
                    addStatement(
                        "builder.\$L(context.\$L())",
                        spec.bindMethodName,
                        spec.bindContextGetter,
                    )
                }
                if (bridges.isNotEmpty()) {
                    addStatement(
                        "\$T baseComp = context.\$L()",
                        TypeName.OBJECT,
                        spec.baseComponentGetter,
                    )
                    addBaseBridgeCalls(this, model, tier, "baseComp")
                }
            }
            .addStatement("return builder.build()")
            .build()
    }

    private fun buildInjectMethod(
        model: FeatureBridgeModel,
        injectors: List<FeatureBridgeModel.InjectorSpec>,
    ): MethodSpec = MethodSpec.methodBuilder("inject")
        .addAnnotation(Override::class.java)
        .addModifiers(Modifier.PUBLIC)
        .addParameter(TypeName.OBJECT, "component")
        .addParameter(TypeName.OBJECT, "target")
        .addParameter(CLASS_WILDCARD, "targetClass")
        .returns(TypeName.VOID)
        .apply {
            for (injector in injectors) {
                val tierComp = injector.tier.componentClassName(model.packageName, model.bridgeName)
                beginControlFlow("if (targetClass == \$T.class)", injector.targetClassName)
                    .addStatement(
                        "((\$T) component).\$L((\$T) target)",
                        tierComp,
                        injector.methodName,
                        injector.targetClassName,
                    )
                    .addStatement("return")
                    .endControlFlow()
            }
            addStatement(
                "throw new \$T(\$S + targetClass.getName())",
                IllegalArgumentException::class.java,
                "Unsupported injection target: ",
            )
        }
        .build()

    private fun buildViewModelKeysMethod(model: FeatureBridgeModel): MethodSpec {
        val retainedC = HiltTier.ACTIVITY_RETAINED.componentClassName(
            model.packageName,
            model.bridgeName,
        )
        val keysMapType = ParameterizedTypeName.get(
            ClassName.get(Map::class.java),
            CLASS_WILDCARD,
            ClassName.get(Boolean::class.javaObjectType),
        )
        return MethodSpec.methodBuilder("viewModelKeys")
            .addAnnotation(Override::class.java)
            .addModifiers(Modifier.PUBLIC)
            .addParameter(TypeName.OBJECT, "activityRetainedComponent")
            .returns(keysMapType)
            .addStatement(
                "return ((\$T) activityRetainedComponent).hiltViewModelKeySet()",
                retainedC,
            )
            .build()
    }

    private fun buildViewModelComponentBuilderMethod(model: FeatureBridgeModel): MethodSpec {
        val retainedC = HiltTier.ACTIVITY_RETAINED.componentClassName(
            model.packageName,
            model.bridgeName,
        )
        return MethodSpec.methodBuilder("viewModelComponentBuilder")
            .addAnnotation(Override::class.java)
            .addModifiers(Modifier.PUBLIC)
            .addParameter(TypeName.OBJECT, "activityRetainedComponent")
            .returns(VIEW_MODEL_COMPONENT_BUILDER)
            .addStatement(
                "return ((\$T) activityRetainedComponent).viewModelComponentBuilder()",
                retainedC,
            )
            .build()
    }

    private fun addBaseBridgeCalls(
        method: MethodSpec.Builder,
        model: FeatureBridgeModel,
        tier: HiltTier,
        baseCompExpr: String,
    ) {
        model.baseEntryPointsByTier[tier].orEmpty().forEachIndexed { idx, ep ->
            method.addStatement(
                "builder.baseBridge\$L(\$T.get(\$L, \$T.class))",
                idx,
                ENTRY_POINTS,
                baseCompExpr,
                ep.className,
            )
        }
    }
}
