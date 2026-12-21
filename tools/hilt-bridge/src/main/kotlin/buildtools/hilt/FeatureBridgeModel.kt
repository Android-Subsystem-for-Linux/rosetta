package buildtools.hilt

import com.squareup.javapoet.ClassName
import com.squareup.javapoet.TypeName

/** Immutable IR describing a Split APK's Dagger component hierarchy and base entry-point bridges. */
data class FeatureBridgeModel(
    val packageName: String,
    val bridgeName: String,
    val contributorInterface: ClassName,
    val contextClass: ClassName,
    val viewModelContextClass: ClassName,
    val modulesByTier: Map<HiltTier, List<ClassName>>,
    val injectorsByTier: Map<HiltTier, List<InjectorSpec>>,
    val entryPointsByTier: Map<HiltTier, List<ClassName>>,
    val baseEntryPointsByTier: Map<HiltTier, List<BaseEntryPointSpec>>,
    val hasViewModels: Boolean,
) {
    data class BindingKey(val qualifiers: Set<String>, val typeCanonical: String)

    data class EntryPointMethodSpec(
        val name: String,
        val returnType: TypeName,
        val qualifiers: List<JvmSignatureParser.AnnotationData>,
        val bindingKey: BindingKey,
    )

    data class BaseEntryPointSpec(
        val className: ClassName,
        val tiers: List<HiltTier>,
        val methods: List<EntryPointMethodSpec>,
    )

    data class InjectorSpec(
        val tier: HiltTier,
        val injectorClassName: ClassName,
        val methodName: String,
        val targetClassName: ClassName,
        val superclassDepth: Int,
    )

    val needService: Boolean = hasTierContent(HiltTier.SERVICE)
    val needViewWithFragment: Boolean = hasTierContent(HiltTier.VIEW_WITH_FRAGMENT)
    val needView: Boolean = hasTierContent(HiltTier.VIEW)
    val needFragment: Boolean = needViewWithFragment || hasTierContent(HiltTier.FRAGMENT)
    val needActivity: Boolean = needFragment || needView || hasTierContent(HiltTier.ACTIVITY)
    val needViewModel: Boolean = hasViewModels
    val needActivityRetained: Boolean =
        needActivity || needViewModel || hasTierContent(HiltTier.ACTIVITY_RETAINED)

    fun isTierActive(tier: HiltTier): Boolean = when (tier) {
        HiltTier.SINGLETON -> true
        HiltTier.ACTIVITY_RETAINED -> needActivityRetained
        HiltTier.ACTIVITY -> needActivity
        HiltTier.VIEW_MODEL -> needViewModel
        HiltTier.FRAGMENT -> needFragment
        HiltTier.VIEW -> needView
        HiltTier.VIEW_WITH_FRAGMENT -> needViewWithFragment
        HiltTier.SERVICE -> needService
    }

    fun exposedBaseKeys(vararg tiers: HiltTier): Set<BindingKey> = buildSet {
        for (tier in tiers) {
            for (ep in baseEntryPointsByTier[tier].orEmpty()) {
                for (method in ep.methods) {
                    add(method.bindingKey)
                }
            }
        }
    }

    private fun hasTierContent(tier: HiltTier): Boolean =
        modulesByTier[tier].orEmpty().isNotEmpty() ||
            injectorsByTier[tier].orEmpty().isNotEmpty() ||
            entryPointsByTier[tier].orEmpty().isNotEmpty() ||
            baseEntryPointsByTier[tier].orEmpty().isNotEmpty()
}
