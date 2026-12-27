package buildtools.lint.unused

import com.intellij.psi.PsiElement
import org.jetbrains.kotlin.analysis.api.KaExperimentalApi
import org.jetbrains.kotlin.analysis.api.KaSession
import org.jetbrains.kotlin.analysis.api.analyze
import org.jetbrains.kotlin.analysis.api.symbols.KaNamedClassSymbol
import org.jetbrains.kotlin.analysis.api.symbols.KaNamedFunctionSymbol
import org.jetbrains.kotlin.analysis.api.symbols.KaPropertySymbol
import org.jetbrains.kotlin.analysis.api.symbols.KaSymbolVisibility
import org.jetbrains.kotlin.analysis.api.symbols.KaValueParameterSymbol
import org.jetbrains.kotlin.analysis.api.types.KaClassType
import org.jetbrains.kotlin.lexer.KtTokens
import org.jetbrains.kotlin.name.ClassId
import org.jetbrains.kotlin.psi.KtClass
import org.jetbrains.kotlin.psi.KtClassOrObject
import org.jetbrains.kotlin.psi.KtDeclaration
import org.jetbrains.kotlin.psi.KtElement
import org.jetbrains.kotlin.psi.KtEnumEntry
import org.jetbrains.kotlin.psi.KtFile
import org.jetbrains.kotlin.psi.KtModifierListOwner
import org.jetbrains.kotlin.psi.KtNamedFunction
import org.jetbrains.kotlin.psi.KtObjectDeclaration
import org.jetbrains.kotlin.psi.KtPrimaryConstructor
import org.jetbrains.kotlin.psi.KtProperty
import org.jetbrains.kotlin.psi.KtSecondaryConstructor
import org.jetbrains.kotlin.psi.KtTreeVisitorVoid
import org.jetbrains.kotlin.psi.KtTypeAlias
import org.jetbrains.kotlin.psi.psiUtil.containingClassOrObject
import org.jetbrains.kotlin.psi.psiUtil.isPrivate

/**
 * Extracts all Kotlin declarations (across `private`, effective-private, `internal`, `protected`,
 * and `public` visibilities) and delegates reference extraction to [KotlinReferenceCollector].
 */
internal object KotlinSymbolExtractor {
    @OptIn(KaExperimentalApi::class)
    fun extract(
        ktFile: KtFile,
        logicalPath: String,
        decls: MutableList<SymbolIndexFormat.Decl>,
        refs: MutableSet<SymbolIndexFormat.Ref>,
        extraEntryAnnotations: Set<String> = emptySet(),
    ) {
        val entryAnnotations = if (extraEntryAnnotations.isEmpty()) {
            ENTRY_ANNOTATIONS
        } else {
            ENTRY_ANNOTATIONS + extraEntryAnnotations
        }
        val doc = ktFile.viewProvider.document
        val lineOf: (PsiElement) -> Int = { el ->
            if (doc != null) doc.getLineNumber(el.textRange.startOffset) + 1 else 1
        }
        val declIdByPsi = HashMap<PsiElement, String>()
        val fileFacadeJvmName = computeFileFacadeJvmName(ktFile)

        fun scopeId(rawId: String, effectivePrivate: Boolean): String =
            if (effectivePrivate) "@$logicalPath|$rawId" else rawId

        analyzeWith(ktFile) {
            val session = this
            ktFile.accept(object : KtTreeVisitorVoid() {
                override fun visitClassOrObject(classOrObject: KtClassOrObject) {
                    val isCompanion =
                        classOrObject is KtObjectDeclaration && classOrObject.isCompanion()
                    if (classOrObject !is KtEnumEntry && !isCompanion) {
                        val symbol = classOrObject.symbol as? KaNamedClassSymbol
                        val rawId = symbol?.let {
                            KotlinReferenceCollector.canonicalSymbolId(session, it)
                        }
                        val name = classOrObject.name
                        if (symbol != null && rawId != null && name != null) {
                            val effPrivate = isEffectivePrivate(classOrObject)
                            val id = scopeId(rawId, effPrivate)
                            val classId = symbol.classId
                            declIdByPsi[classOrObject] = id
                            decls += SymbolIndexFormat.Decl(
                                id = id,
                                file = logicalPath,
                                line = lineOf(classOrObject.nameIdentifier ?: classOrObject),
                                kind = classKind(classOrObject),
                                name = name,
                                visibility = visibilityLabel(symbol.visibility, effPrivate),
                                ownerClassId = ownerKey(
                                    classOrObject.containingClassOrObject,
                                    declIdByPsi,
                                    classId?.outerClassId,
                                ),
                                jvmOwner = classId?.toJvmInternalName().orEmpty(),
                                jvmName = name,
                                isEntryPoint = isClassEntryPoint(
                                    classOrObject,
                                    symbol,
                                    entryAnnotations,
                                ),
                                isOverride = false,
                                isWriteOnlyCandidate = false,
                                isDataClassCtorProp = false,
                                overrides = emptyList(),
                            )
                        }
                    }
                    super.visitClassOrObject(classOrObject)
                }

                override fun visitEnumEntry(enumEntry: KtEnumEntry) {
                    val owner = enumEntry.containingClassOrObject as? KtClass
                    val symbol = enumEntry.symbol
                    val rawId = KotlinReferenceCollector.canonicalSymbolId(session, symbol)
                    val name = enumEntry.name
                    if (owner != null && rawId != null && name != null) {
                        val effPrivate = isEffectivePrivate(owner)
                        val id = scopeId(rawId, effPrivate)
                        val ownerClassId = symbol.callableId?.classId
                        declIdByPsi[enumEntry] = id
                        decls += SymbolIndexFormat.Decl(
                            id = id,
                            file = logicalPath,
                            line = lineOf(enumEntry.nameIdentifier ?: enumEntry),
                            kind = "ENUM_ENTRY",
                            name = name,
                            visibility = if (effPrivate) "PRIVATE" else "PUBLIC",
                            ownerClassId = ownerKey(owner, declIdByPsi, ownerClassId),
                            jvmOwner = ownerClassId?.toJvmInternalName().orEmpty(),
                            jvmName = name,
                            isEntryPoint = isEntryPointDecl(enumEntry, entryAnnotations),
                            isOverride = false,
                            isWriteOnlyCandidate = false,
                            isDataClassCtorProp = false,
                            overrides = emptyList(),
                        )
                    }
                    super.visitEnumEntry(enumEntry)
                }

                override fun visitTypeAlias(typeAlias: KtTypeAlias) {
                    val symbol = typeAlias.symbol
                    val rawId = KotlinReferenceCollector.canonicalSymbolId(session, symbol)
                    val name = typeAlias.name
                    if (rawId != null && name != null) {
                        val effPrivate = isEffectivePrivate(typeAlias)
                        val id = scopeId(rawId, effPrivate)
                        val classId = symbol.classId
                        declIdByPsi[typeAlias] = id
                        decls += SymbolIndexFormat.Decl(
                            id = id,
                            file = logicalPath,
                            line = lineOf(typeAlias.nameIdentifier ?: typeAlias),
                            kind = "TYPEALIAS",
                            name = name,
                            visibility = visibilityLabel(symbol.visibility, effPrivate),
                            ownerClassId = ownerKey(
                                typeAlias.containingClassOrObject,
                                declIdByPsi,
                                classId?.outerClassId,
                            ),
                            jvmOwner = "",
                            jvmName = name,
                            isEntryPoint = isEntryPointDecl(typeAlias, entryAnnotations),
                            isOverride = false,
                            isWriteOnlyCandidate = false,
                            isDataClassCtorProp = false,
                            overrides = emptyList(),
                        )
                    }
                    super.visitTypeAlias(typeAlias)
                }

                override fun visitProperty(property: KtProperty) {
                    if (!property.isLocal) {
                        val symbol = property.symbol as? KaPropertySymbol
                        val rawId = symbol?.let {
                            KotlinReferenceCollector.canonicalSymbolId(session, it)
                        }
                        val name = property.name
                        if (symbol != null && rawId != null && name != null) {
                            val effPrivate = isEffectivePrivate(property)
                            val id = scopeId(rawId, effPrivate)
                            val ownerClass = property.containingClassOrObject
                            val ownerClassId = symbol.callableId?.classId
                            val isOverride = property.hasModifier(KtTokens.OVERRIDE_KEYWORD)
                            val isEntry = isEntryPointDecl(property, entryAnnotations) ||
                                name in IGNORED_PROPERTY_NAMES ||
                                hasAnyAnnotation(property, TEST_RULE_ANNOTATIONS) ||
                                (ownerClass != null && isSpecialOwner(ownerClass))
                            val writeOnly = property.isVar &&
                                !property.hasDelegate() &&
                                property.setter?.hasBody() != true &&
                                !isOverride &&
                                !property.hasModifier(KtTokens.ABSTRACT_KEYWORD) &&
                                !property.hasModifier(KtTokens.OPEN_KEYWORD) &&
                                !isEntry
                            declIdByPsi[property] = id
                            decls += SymbolIndexFormat.Decl(
                                id = id,
                                file = logicalPath,
                                line = lineOf(property.nameIdentifier ?: property),
                                kind = "PROPERTY",
                                name = name,
                                visibility = visibilityLabel(symbol.visibility, effPrivate),
                                ownerClassId = ownerKey(ownerClass, declIdByPsi, ownerClassId),
                                jvmOwner = ownerClassId?.toJvmInternalName() ?: fileFacadeJvmName,
                                jvmName = name,
                                isEntryPoint = isEntry,
                                isOverride = isOverride,
                                isWriteOnlyCandidate = writeOnly,
                                isDataClassCtorProp = false,
                                overrides =
                                    KotlinReferenceCollector.collectOverriddenIds(session, symbol),
                            )
                        }
                    }
                    super.visitProperty(property)
                }

                override fun visitPrimaryConstructor(constructor: KtPrimaryConstructor) {
                    val owner = constructor.containingClassOrObject as? KtClass
                    if (owner != null && !owner.hasModifier(KtTokens.EXPECT_KEYWORD)) {
                        val isDataOrValue = owner.isData() ||
                            owner.isValue() ||
                            owner.isInline() ||
                            owner.isAnnotation()
                        val ownerSpecial = isSpecialOwner(owner)
                        val ownerPrivate = isEffectivePrivate(owner)
                        for (param in constructor.valueParameters) {
                            if (!param.hasValOrVar()) continue
                            val valParamSym = param.symbol as? KaValueParameterSymbol ?: continue
                            val propSym = valParamSym.generatedPrimaryConstructorProperty
                                ?: continue
                            val rawId = KotlinReferenceCollector.canonicalSymbolId(
                                session,
                                propSym,
                            ) ?: continue
                            val name = param.name ?: continue
                            val effPrivate = param.isPrivate() || ownerPrivate
                            val id = scopeId(rawId, effPrivate)
                            val ownerClassId = propSym.callableId?.classId
                            val isOverride = param.hasModifier(KtTokens.OVERRIDE_KEYWORD)
                            val isEntry = isEntryPointDecl(param, entryAnnotations) ||
                                ownerSpecial ||
                                isDataOrValue ||
                                name in IGNORED_PROPERTY_NAMES
                            val writeOnly = param.isMutable &&
                                !isDataOrValue &&
                                !isOverride &&
                                !param.hasModifier(KtTokens.OPEN_KEYWORD) &&
                                !isEntry
                            declIdByPsi[param] = id
                            decls += SymbolIndexFormat.Decl(
                                id = id,
                                file = logicalPath,
                                line = lineOf(param.nameIdentifier ?: param),
                                kind = "PROPERTY",
                                name = name,
                                visibility = visibilityLabel(propSym.visibility, effPrivate),
                                ownerClassId = ownerKey(owner, declIdByPsi, ownerClassId),
                                jvmOwner = ownerClassId?.toJvmInternalName().orEmpty(),
                                jvmName = name,
                                isEntryPoint = isEntry,
                                isOverride = isOverride,
                                isWriteOnlyCandidate = writeOnly,
                                isDataClassCtorProp = isDataOrValue,
                                overrides =
                                    KotlinReferenceCollector.collectOverriddenIds(session, propSym),
                            )
                        }
                    }
                    super.visitPrimaryConstructor(constructor)
                }

                override fun visitNamedFunction(function: KtNamedFunction) {
                    if (!function.isLocal) {
                        val symbol = function.symbol as? KaNamedFunctionSymbol
                        val rawId = symbol?.let {
                            KotlinReferenceCollector.canonicalSymbolId(session, it)
                        }
                        val name = function.name
                        if (symbol != null && rawId != null && name != null) {
                            val effPrivate = isEffectivePrivate(function)
                            val id = scopeId(rawId, effPrivate)
                            val ownerClass = function.containingClassOrObject
                            val ownerClassId = symbol.callableId?.classId
                            val isOverride = function.hasModifier(KtTokens.OVERRIDE_KEYWORD)
                            val isEntry = isEntryPointDecl(function, entryAnnotations) ||
                                isMainFunction(function) ||
                                name in IGNORED_FUNCTION_NAMES ||
                                (ownerClass != null && isSpecialOwner(ownerClass))
                            declIdByPsi[function] = id
                            decls += SymbolIndexFormat.Decl(
                                id = id,
                                file = logicalPath,
                                line = lineOf(function.nameIdentifier ?: function),
                                kind = "FUNCTION",
                                name = name,
                                visibility = visibilityLabel(symbol.visibility, effPrivate),
                                ownerClassId = ownerKey(ownerClass, declIdByPsi, ownerClassId),
                                jvmOwner = ownerClassId?.toJvmInternalName() ?: fileFacadeJvmName,
                                jvmName = jvmMethodName(function, name),
                                isEntryPoint = isEntry,
                                isOverride = isOverride,
                                isWriteOnlyCandidate = false,
                                isDataClassCtorProp = false,
                                overrides =
                                    KotlinReferenceCollector.collectOverriddenIds(session, symbol),
                            )
                        }
                    }
                    super.visitNamedFunction(function)
                }

                override fun visitSecondaryConstructor(constructor: KtSecondaryConstructor) {
                    val owner = constructor.containingClassOrObject
                    val symbol = constructor.symbol
                    val rawId = KotlinReferenceCollector.canonicalSymbolId(session, symbol)
                    val ownerName = owner?.name
                    if (owner != null && rawId != null && ownerName != null) {
                        val effPrivate = isEffectivePrivate(constructor)
                        val id = scopeId(rawId, effPrivate)
                        val ownerClassId = symbol.containingClassId
                        val isEntry = isEntryPointDecl(constructor, entryAnnotations) ||
                            isAndroidViewOrComponent(owner) ||
                            (
                                constructor.valueParameters.isEmpty() &&
                                    hasAnyAnnotation(owner, AUTO_SERVICE_ANNOTATIONS)
                                )
                        declIdByPsi[constructor] = id
                        decls += SymbolIndexFormat.Decl(
                            id = id,
                            file = logicalPath,
                            line = lineOf(constructor.getConstructorKeyword()),
                            kind = "CONSTRUCTOR",
                            name = ownerName,
                            visibility = visibilityLabel(symbol.visibility, effPrivate),
                            ownerClassId = ownerKey(owner, declIdByPsi, ownerClassId),
                            jvmOwner = ownerClassId?.toJvmInternalName().orEmpty(),
                            jvmName = "<init>",
                            isEntryPoint = isEntry,
                            isOverride = false,
                            isWriteOnlyCandidate = false,
                            isDataClassCtorProp = false,
                            overrides = emptyList(),
                        )
                    }
                    super.visitSecondaryConstructor(constructor)
                }
            })

            KotlinReferenceCollector.collect(this, ktFile, declIdByPsi, refs)
        }
    }

    private fun ownerKey(
        ownerPsi: KtClassOrObject?,
        declIdByPsi: Map<PsiElement, String>,
        ownerClassId: ClassId?,
    ): String {
        var cursor: KtClassOrObject? = ownerPsi
        if (cursor is KtObjectDeclaration && cursor.isCompanion()) {
            cursor = cursor.containingClassOrObject
        }
        if (cursor != null) {
            declIdByPsi[cursor]?.let { return it }
        }
        return ownerClassId?.asString()?.let { "CLASS:$it" }.orEmpty()
    }

    private fun isEffectivePrivate(decl: KtDeclaration): Boolean {
        if (decl.isPrivate()) return true
        var cursor: PsiElement? = decl.parent
        while (cursor != null) {
            if (cursor is KtClassOrObject && cursor.isPrivate()) return true
            cursor = cursor.parent
        }
        return false
    }

    private fun KaSession.isClassEntryPoint(
        cls: KtClassOrObject,
        symbol: KaNamedClassSymbol,
        entryAnnotations: Set<String>,
    ): Boolean {
        if (isEntryPointDecl(cls, entryAnnotations) ||
            isAndroidViewOrComponent(cls) ||
            isSpecialOwner(cls)
        ) {
            return true
        }
        if (cls.declarations.any { hasAnyAnnotation(it, TEST_ANNOTATIONS) }) return true
        return symbol.superTypes.any { superType ->
            val name = (superType.fullyExpandedType as? KaClassType)?.classId?.asString()
            name in ENTRY_SUPER_CLASSES
        }
    }

    private fun isAndroidViewOrComponent(cls: KtClassOrObject): Boolean =
        cls.superTypeListEntries.any { entry ->
            val text = entry.typeReference?.text ?: return@any false
            ANDROID_COMPONENT_SUFFIXES.any { text.endsWith(it) || text.contains("$it<") }
        }

    private fun isSpecialOwner(cls: KtClassOrObject): Boolean {
        if (hasAnyAnnotation(cls, SPECIAL_OWNER_ANNOTATIONS)) return true
        return cls.superTypeListEntries.any { entry ->
            val text = entry.typeReference?.text ?: return@any false
            (text.contains("Library") && text.contains("jna")) ||
                text == "Structure" ||
                text == "Callback" ||
                text.endsWith(".Structure") ||
                text.endsWith(".Callback") ||
                text.endsWith(".Library") ||
                text.endsWith("FieldOrder")
        }
    }

    private fun isMainFunction(fn: KtNamedFunction): Boolean =
        fn.name == "main" && fn.valueParameters.size <= 1

    private fun isEntryPointDecl(
        decl: KtModifierListOwner,
        entryAnnotations: Set<String>,
    ): Boolean = decl.hasModifier(KtTokens.ACTUAL_KEYWORD) ||
        decl.hasModifier(KtTokens.EXTERNAL_KEYWORD) ||
        hasAnyAnnotation(decl, entryAnnotations) ||
        isSuppressed(decl)

    private fun hasAnyAnnotation(element: KtModifierListOwner, names: Set<String>): Boolean =
        element.annotationEntries.any { it.shortName?.asString() in names }

    private fun isSuppressed(element: PsiElement): Boolean {
        var cursor: PsiElement? = element
        while (cursor != null) {
            val annotations = when (cursor) {
                is KtModifierListOwner -> cursor.annotationEntries
                is KtFile -> cursor.annotationEntries
                else -> emptyList()
            }
            for (ann in annotations) {
                val name = ann.shortName?.asString()
                if (name != "Suppress" && name != "SuppressWarnings") continue
                for (arg in ann.valueArguments) {
                    val text = arg.getArgumentExpression()?.text?.trim('"') ?: continue
                    if (text in SUPPRESS_KEYS) return true
                }
            }
            cursor = cursor.parent
        }
        return false
    }

    private fun classKind(cls: KtClassOrObject): String = when {
        cls is KtObjectDeclaration -> "OBJECT"
        cls is KtClass && cls.isInterface() -> "INTERFACE"
        cls is KtClass && cls.isEnum() -> "ENUM"
        else -> "CLASS"
    }

    private fun visibilityLabel(v: KaSymbolVisibility, effectivePrivate: Boolean): String =
        if (effectivePrivate) {
            "PRIVATE"
        } else {
            when (v) {
                KaSymbolVisibility.INTERNAL -> "INTERNAL"

                KaSymbolVisibility.PROTECTED -> "PROTECTED"

                KaSymbolVisibility.PUBLIC,
                KaSymbolVisibility.PRIVATE,
                KaSymbolVisibility.LOCAL,
                KaSymbolVisibility.PACKAGE_PRIVATE,
                KaSymbolVisibility.PACKAGE_PROTECTED,
                KaSymbolVisibility.UNKNOWN,
                -> "PUBLIC"
            }
        }

    private fun jvmMethodName(fn: KtNamedFunction, defaultName: String): String {
        for (ann in fn.annotationEntries) {
            if (ann.shortName?.asString() == "JvmName") {
                val arg = ann.valueArguments.firstOrNull()?.getArgumentExpression()?.text?.trim('"')
                if (!arg.isNullOrEmpty()) return arg
            }
        }
        return defaultName
    }

    private fun computeFileFacadeJvmName(file: KtFile): String {
        val pkg = file.packageFqName.asString().replace('.', '/')
        val customName = file.annotationEntries
            .firstOrNull { it.shortName?.asString() == "JvmName" }
            ?.valueArguments?.firstOrNull()?.getArgumentExpression()?.text?.trim('"')
        val simpleName = customName ?: (file.name.removeSuffix(".kt") + "Kt")
        return if (pkg.isEmpty()) simpleName else "$pkg/$simpleName"
    }

    private fun ClassId.toJvmInternalName(): String {
        val pkg = packageFqName.asString().replace('.', '/')
        val rel = relativeClassName.asString().replace('.', '$')
        return if (pkg.isEmpty()) rel else "$pkg/$rel"
    }

    @Suppress("DEPRECATION")
    private inline fun <R> analyzeWith(
        element: KtElement,
        crossinline action: KaSession.() -> R,
    ): R = analyze(element) { action() }

    private val IGNORED_PROPERTY_NAMES = setOf("ignored", "expected", "serialVersionUID", "CREATOR")
    private val IGNORED_FUNCTION_NAMES =
        setOf("readResolve", "writeReplace", "readObject", "writeObject")
    private val AUTO_SERVICE_ANNOTATIONS = setOf("AutoService")
    private val TEST_ANNOTATIONS = setOf(
        "Test",
        "Before",
        "After",
        "BeforeClass",
        "AfterClass",
        "ParameterizedTest",
    )
    private val TEST_RULE_ANNOTATIONS = setOf("Rule", "ClassRule")
    private val SPECIAL_OWNER_ANNOTATIONS = setOf(
        "Serializable",
        "Parcelize",
        "Entity",
        "Database",
        "Dao",
        "FieldOrder",
        "EntryPoint",
        "EarlyEntryPoint",
    )
    private val ENTRY_ANNOTATIONS = setOf(
        "Test", "Before", "After", "BeforeClass", "AfterClass", "ParameterizedTest",
        "Rule", "ClassRule", "RunWith", "JavascriptInterface", "Keep", "Preview",
        "AutoService", "HiltAndroidApp", "AndroidEntryPoint", "HiltViewModel",
        "Module", "InstallIn", "Provides", "Binds", "IntoSet", "IntoMap",
        "BindsOptionalOf", "Multibinds", "EntryPoint", "EarlyEntryPoint", "Inject",
        "Entity", "Dao", "Database", "TypeConverter", "Query", "Insert", "Update",
        "Delete", "Upsert",
    )
    private val ENTRY_SUPER_CLASSES = setOf(
        "com/google/devtools/ksp/processing/SymbolProcessorProvider",
        "com/android/tools/lint/client/api/IssueRegistry",
        "org/junit/rules/TestRule",
        "org/junit/rules/TestWatcher",
        "androidx/test/runner/AndroidJUnitRunner",
    )
    private val ANDROID_COMPONENT_SUFFIXES = setOf(
        "Application", "Activity", "ComponentActivity", "FragmentActivity",
        "AppCompatActivity", "Service", "BroadcastReceiver", "ContentProvider",
        "AppComponentFactory", "ViewModel", "AndroidViewModel",
    )
    private val SUPPRESS_KEYS = setOf(
        "unused",
        "UNUSED",
        "UnusedSymbol",
        "UnusedPrivateProperty",
        "UnusedPrivateFunction",
        "UnusedPrivateClass",
    )
}
