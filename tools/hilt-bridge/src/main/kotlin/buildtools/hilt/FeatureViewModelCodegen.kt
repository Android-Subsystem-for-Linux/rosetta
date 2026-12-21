package buildtools.hilt

import com.squareup.javapoet.AnnotationSpec
import com.squareup.javapoet.ClassName
import com.squareup.javapoet.MethodSpec
import com.squareup.javapoet.ParameterizedTypeName
import com.squareup.javapoet.TypeName
import com.squareup.javapoet.WildcardTypeName
import java.io.Closeable
import javax.lang.model.element.Modifier

/**
 * Generates `createViewModel` and `instantiateViewModel` methods for `<Name>HiltContributor`,
 * faithfully replicating Hilt 2.61 `HiltViewModelFactory` semantics (`KeySet` fast path,
 * `RetainedLifecycleImpl`, `SavedStateHandle`, `@HiltViewModelMap`, `@HiltViewModelAssistedMap`,
 * `CREATION_CALLBACK_KEY`, and `ViewModel.addCloseable`).
 */
object FeatureViewModelCodegen {
    private val RETAINED_LIFECYCLE_IMPL =
        ClassName.get("dagger.hilt.android.internal.lifecycle", "RetainedLifecycleImpl")
    private val HILT_VIEW_MODEL_FACTORY =
        ClassName.get("dagger.hilt.android.internal.lifecycle", "HiltViewModelFactory")
    private val SAVED_STATE_HANDLE_SUPPORT =
        ClassName.get("androidx.lifecycle", "SavedStateHandleSupport")
    private val SAVED_STATE_HANDLE = ClassName.get("androidx.lifecycle", "SavedStateHandle")
    private val VIEW_MODEL = ClassName.get("androidx.lifecycle", "ViewModel")
    private val CREATION_EXTRAS = ClassName.get("androidx.lifecycle.viewmodel", "CreationExtras")
    private val KOTLIN_FUNCTION1 = ClassName.get("kotlin.jvm.functions", "Function1")
    private val JAVAX_PROVIDER = ClassName.get("javax.inject", "Provider")

    fun buildCreateViewModelMethod(model: FeatureBridgeModel): MethodSpec {
        val retainedC = HiltTier.ACTIVITY_RETAINED.componentClassName(
            model.packageName,
            model.bridgeName,
        )
        val viewModelC = HiltTier.VIEW_MODEL.componentClassName(
            model.packageName,
            model.bridgeName,
        )
        val modelClassType = ParameterizedTypeName.get(
            ClassName.get(Class::class.java),
            WildcardTypeName.subtypeOf(VIEW_MODEL),
        )
        val method = MethodSpec.methodBuilder("createViewModel")
            .addAnnotation(Override::class.java)
            .addModifiers(Modifier.PUBLIC)
            .addParameter(model.viewModelContextClass, "context")
            .addParameter(modelClassType, "modelClass")
            .addParameter(CREATION_EXTRAS, "extras")
            .returns(VIEW_MODEL)

        method.addStatement(
            "\$T retainedC = getOrCreateRetained(context.getApplication(), " +
                "context.getBaseSingletonComponent(), context.getRetainedLifecycle(), " +
                "context::requireBaseActivityRetainedComponent)",
            retainedC,
        )
        method.beginControlFlow("if (!retainedC.hiltViewModelKeySet().containsKey(modelClass))")
        method.addStatement("return null")
        method.endControlFlow()
        method.addStatement(
            "\$T lifecycle = new \$T()",
            RETAINED_LIFECYCLE_IMPL,
            RETAINED_LIFECYCLE_IMPL,
        )
        method.addStatement(
            "\$T savedStateHandle = \$T.createSavedStateHandle(extras)",
            SAVED_STATE_HANDLE,
            SAVED_STATE_HANDLE_SUPPORT,
        )
        method.addStatement(
            "\$T viewModelC = retainedC.viewModelComponentBuilder()" +
                ".savedStateHandle(savedStateHandle)" +
                ".viewModelLifecycle(lifecycle)" +
                ".build()",
            viewModelC,
        )
        method.addStatement(
            "\$T viewModel = instantiateViewModel(viewModelC, modelClass, extras)",
            VIEW_MODEL,
        )
        method.addStatement(
            "viewModel.addCloseable((\$T) lifecycle::dispatchOnCleared)",
            Closeable::class.java,
        )
        method.addStatement("return viewModel")
        return method.build()
    }

    fun buildInstantiateViewModelMethod(model: FeatureBridgeModel): MethodSpec {
        val viewModelC = HiltTier.VIEW_MODEL.componentClassName(
            model.packageName,
            model.bridgeName,
        )
        val modelClassType = ParameterizedTypeName.get(
            ClassName.get(Class::class.java),
            WildcardTypeName.subtypeOf(VIEW_MODEL),
        )
        val providerType = ParameterizedTypeName.get(JAVAX_PROVIDER, VIEW_MODEL)
        val callbackType = ParameterizedTypeName.get(KOTLIN_FUNCTION1, TypeName.OBJECT, VIEW_MODEL)

        return MethodSpec.methodBuilder("instantiateViewModel")
            .addModifiers(Modifier.PRIVATE)
            .addAnnotation(
                AnnotationSpec.builder(SuppressWarnings::class.java)
                    .addMember("value", "\$S", "unchecked")
                    .build(),
            )
            .addParameter(viewModelC, "viewModelC")
            .addParameter(modelClassType, "modelClass")
            .addParameter(CREATION_EXTRAS, "extras")
            .returns(VIEW_MODEL)
            .addStatement(
                "\$T provider = viewModelC.hiltViewModelMap().get(modelClass)",
                providerType,
            )
            .addStatement(
                "\$T creationCallback = extras.get(\$T.CREATION_CALLBACK_KEY)",
                callbackType,
                HILT_VIEW_MODEL_FACTORY,
            )
            .addStatement(
                "\$T assistedFactory = viewModelC.hiltViewModelAssistedMap().get(modelClass)",
                TypeName.OBJECT,
            )
            .beginControlFlow("if (assistedFactory == null)")
            .beginControlFlow("if (creationCallback == null)")
            .beginControlFlow("if (provider == null)")
            .addStatement(
                "throw new \$T(\"Expected the @HiltViewModel-annotated class \" + " +
                    "modelClass.getName() + \" to be available in the multi-binding of " +
                    "@HiltViewModelMap but none was found.\")",
                IllegalStateException::class.java,
            )
            .endControlFlow()
            .addStatement("return provider.get()")
            .nextControlFlow("else")
            .addStatement(
                "throw new \$T(\"Found creation callback but class \" + modelClass.getName() + " +
                    "\" does not have an assisted factory specified in @HiltViewModel.\")",
                IllegalStateException::class.java,
            )
            .endControlFlow()
            .nextControlFlow("else")
            .beginControlFlow("if (provider == null)")
            .beginControlFlow("if (creationCallback == null)")
            .addStatement(
                "throw new \$T(\"Found @HiltViewModel-annotated class \" + " +
                    "modelClass.getName() + \" using @AssistedInject but no creation callback " +
                    "was provided in CreationExtras.\")",
                IllegalStateException::class.java,
            )
            .endControlFlow()
            .addStatement("return creationCallback.invoke(assistedFactory)")
            .nextControlFlow("else")
            .addStatement(
                "throw new \$T(\"Found the @HiltViewModel-annotated class \" + " +
                    "modelClass.getName() + \" in both the multi-bindings of " +
                    "@HiltViewModelMap and @HiltViewModelAssistedMap.\")",
                AssertionError::class.java,
            )
            .endControlFlow()
            .endControlFlow()
            .build()
    }
}
