package com.github.rosetta.startup.ksp

import com.github.rosetta.startup.FailurePolicy
import com.squareup.kotlinpoet.AnnotationSpec
import com.squareup.kotlinpoet.ClassName
import com.squareup.kotlinpoet.TypeName

/** Parsed metadata for a `@Task`-annotated function ready for Hilt module emission. */
internal data class TaskModel(
    val packageName: String,
    val callTarget: CallTarget,
    val taskName: String,
    val triggers: List<String>,
    val processes: List<String>,
    val failurePolicy: FailurePolicy,
    val timeoutMs: Long,
    val retryOnFailure: Boolean,
    val returnType: TypeName,
    val parameters: List<Parameter>,
    val dependencyNames: List<String>,
) {
    sealed interface CallTarget {
        fun describe(): String

        data class TopLevel(val packageName: String, val functionName: String) : CallTarget {
            override fun describe(): String =
                if (packageName.isEmpty()) functionName else "$packageName.$functionName"
        }

        data class ObjectMember(val objectClassName: ClassName, val functionName: String) :
            CallTarget {
            override fun describe(): String = "${objectClassName.canonicalName}.$functionName"
        }
    }

    data class Parameter(
        val name: String,
        val type: TypeName,
        val isTaskDependency: Boolean,
        val dependencyTaskName: String?,
        val annotations: List<AnnotationSpec>,
    )
}
