package com.github.rosetta.lint

import dev.detekt.api.Config
import dev.detekt.api.Entity
import dev.detekt.api.Finding
import dev.detekt.api.Rule
import org.jetbrains.kotlin.psi.KtClassOrObject
import org.jetbrains.kotlin.psi.KtFile
import org.jetbrains.kotlin.psi.KtTypeAlias

/** Apply the repository's one-type-per-file convention to Kotlin's actual syntax tree. */
class SingleTopLevelType(config: Config) :
    Rule(config, "Each Kotlin file declares one named top-level type.") {
    override fun visitKtFile(file: KtFile) {
        super.visitKtFile(file)
        val types = file.declarations.filter { it is KtClassOrObject || it is KtTypeAlias }
        val filename = file.name.removeSuffix(".kt")
        if (types.size != 1 || types.single().name != filename) {
            report(
                Finding(
                    Entity.from(file),
                    "Declare one top-level type named $filename; nest private implementation types.",
                ),
            )
        }
    }
}
