package com.github.asl.startup.ksp

import com.tschuchort.compiletesting.JvmCompilationResult
import com.tschuchort.compiletesting.KotlinCompilation
import com.tschuchort.compiletesting.SourceFile
import com.tschuchort.compiletesting.configureKsp
import com.tschuchort.compiletesting.kspSourcesDir
import java.io.File
import org.jetbrains.kotlin.compiler.plugin.ExperimentalCompilerApi
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

@OptIn(ExperimentalCompilerApi::class)
class StartupTaskProcessorTest {
    private val runtimeStubs = SourceFile.kotlin(
        "RuntimeStubs.kt",
        """
        package dagger
        annotation class Module
        annotation class Provides
        interface Lazy<T> { fun get(): T }
        """.trimIndent(),
    )

    private val daggerExtraStubs = SourceFile.kotlin(
        "DaggerExtraStubs.kt",
        """
        package dagger.multibindings
        annotation class IntoMap
        annotation class StringKey(val value: String)
        """.trimIndent(),
    )

    private val hiltStubs = SourceFile.kotlin(
        "HiltStubs.kt",
        """
        package dagger.hilt
        import kotlin.reflect.KClass
        annotation class InstallIn(vararg val value: KClass<*>)
        """.trimIndent(),
    )

    private val hiltComponentStubs = SourceFile.kotlin(
        "HiltComponentStubs.kt",
        """
        package dagger.hilt.components
        interface SingletonComponent
        """.trimIndent(),
    )

    private val javaxStubs = SourceFile.kotlin(
        "JavaxStubs.kt",
        """
        package javax.inject
        annotation class Singleton
        annotation class Qualifier
        @Qualifier
        annotation class Named(val value: String = "")
        """.trimIndent(),
    )

    private val startupRuntimeStubs = SourceFile.kotlin(
        "StartupRuntimeStubs.kt",
        """
        package com.github.asl.startup.hilt
        @javax.inject.Qualifier
        annotation class TaskName(val value: String)
        """.trimIndent(),
    )

    private val taskRuntimeStubs = SourceFile.kotlin(
        "TaskRuntimeStubs.kt",
        """
        package com.github.asl.startup.task
        import com.github.asl.startup.FailurePolicy
        data class TaskOutcome<T>(val result: T)
        class TaskExecutionScope {
            suspend fun <R> execute(body: suspend () -> R): R = body()
        }
        class TaskCompute<T>(
            val name: String,
            val dependencies: List<String> = emptyList(),
            val failurePolicy: FailurePolicy = FailurePolicy.FAIL_FAST,
            val timeoutMs: Long = 0L,
            val retryOnFailure: Boolean = false,
            private val block: suspend TaskExecutionScope.() -> T,
        ) {
            suspend operator fun invoke(): TaskOutcome<T> = TaskOutcome(TaskExecutionScope().block())
        }
        class TaskRegistration(
            val name: String,
            val triggers: Set<String>,
            val processes: Set<String>,
            val dependencies: List<String>,
            val failurePolicy: FailurePolicy,
            val provider: () -> TaskCompute<*>,
        )
        """.trimIndent(),
    )

    private fun compile(vararg userSources: SourceFile): Pair<JvmCompilationResult, List<File>> {
        val compilation = KotlinCompilation().apply {
            sources = listOf(
                runtimeStubs,
                daggerExtraStubs,
                hiltStubs,
                hiltComponentStubs,
                javaxStubs,
                startupRuntimeStubs,
                taskRuntimeStubs,
            ) + userSources
            inheritClassPath = true
            configureKsp {
                symbolProcessorProviders += StartupTaskProcessorProvider()
            }
        }
        val result = compilation.compile()
        val generatedFiles = compilation.kspSourcesDir
            .walkTopDown()
            .filter { it.isFile && it.extension == "kt" }
            .toList()
        return result to generatedFiles
    }

    @Test
    fun generatesCompilableHiltModulesForTopLevelObjectCompanionMultiDepQualifiersAndNullable() {
        val source = SourceFile.kotlin(
            "Tasks.kt",
            """
            package com.example.demo

            import com.github.asl.startup.FailurePolicy
            import com.github.asl.startup.Processes
            import com.github.asl.startup.Task
            import com.github.asl.startup.Trigger
            import com.github.asl.startup.Triggers
            import javax.inject.Named
            import javax.inject.Qualifier
            import kotlin.reflect.KClass

            enum class Env { DEV, PROD }

            @Qualifier
            annotation class CustomQual(
                val env: Env,
                val target: KClass<*>,
            )

            @Task("logging")
            @Trigger(Triggers.STARTUP, processes = [Processes.ALL])
            fun initLogging(@Named("tag") tag: String) {}

            object ConfigTasks {
                @Task("config")
                @Trigger(Triggers.NONE)
                suspend fun loadConfig(
                    @CustomQual(env = Env.PROD, target = String::class) raw: String,
                    @Task("logging") logging: Unit,
                ): List<String>? = listOf(raw)
            }

            class ServerHolder {
                companion object {
                    @Task(
                        "servers",
                        failurePolicy = FailurePolicy.ISOLATE,
                        timeoutMs = 1500,
                        retryOnFailure = true,
                    )
                    @Trigger("boot", "lazy", processes = [Processes.MAIN, ":daemon"])
                    fun startServers(
                        plugins: Set<@JvmSuppressWildcards String>,
                        @Task("logging") logging: Unit,
                        @Task("config") config: List<String>?,
                    ): Int = plugins.size + (config?.size ?: 0)
                }
            }
            """.trimIndent(),
        )

        val (result, generated) = compile(source)
        assertEquals(
            "Expected OK compilation, got:\n${result.messages}",
            KotlinCompilation.ExitCode.OK,
            result.exitCode,
        )
        assertEquals(3, generated.size)

        val serversModule = generated.single { it.name.contains("Servers") }.readText()
        assertTrue(serversModule, serversModule.contains("coroutineScope"))
        assertTrue(serversModule, serversModule.contains("async {"))
        assertTrue(serversModule, serversModule.contains("FailurePolicy.ISOLATE"))
        assertTrue(serversModule, serversModule.contains("timeoutMs = 1_500L"))
        assertTrue(serversModule, serversModule.contains("retryOnFailure = true"))
        assertTrue(serversModule, serversModule.contains("ServerHolder.Companion.startServers("))
        assertTrue(serversModule, serversModule.contains("setOf(\"boot\", \"lazy\")"))
        assertTrue(serversModule, serversModule.contains("setOf(\"\", \":daemon\")"))
        assertTrue(serversModule, serversModule.contains("@StringKey(\"servers\")"))

        val configModule = generated.single { it.name.contains("Config") }.readText()
        assertTrue(configModule, configModule.contains("triggers = emptySet()"))
        assertTrue(configModule, configModule.contains("ConfigTasks.loadConfig("))
        assertTrue(configModule, configModule.contains("Env.PROD"))
        assertTrue(configModule, configModule.contains("String::class"))
        assertTrue(configModule, configModule.contains("List<String>?"))
    }

    @Test
    fun rejectsPrivateTaskFunction() {
        val source = SourceFile.kotlin(
            "Invalid.kt",
            """
            package com.example.demo
            import com.github.asl.startup.Task
            @Task("secret")
            private fun secretTask() {}
            """.trimIndent(),
        )
        val (result, _) = compile(source)
        assertEquals(KotlinCompilation.ExitCode.COMPILATION_ERROR, result.exitCode)
        assertTrue(result.messages.contains("must not be private"))
    }

    @Test
    fun rejectsRegularClassMemberFunction() {
        val source = SourceFile.kotlin(
            "InvalidClass.kt",
            """
            package com.example.demo
            import com.github.asl.startup.Task
            class NotAnObject {
                @Task("bad")
                fun badTask() {}
            }
            """.trimIndent(),
        )
        val (result, _) = compile(source)
        assertEquals(KotlinCompilation.ExitCode.COMPILATION_ERROR, result.exitCode)
        assertTrue(result.messages.contains("top-level functions or functions inside an object"))
    }

    @Test
    fun rejectsSelfDependency() {
        val source = SourceFile.kotlin(
            "SelfDep.kt",
            """
            package com.example.demo
            import com.github.asl.startup.Task
            @Task("loop")
            fun selfLoop(@Task("loop") self: Unit) {}
            """.trimIndent(),
        )
        val (result, _) = compile(source)
        assertEquals(KotlinCompilation.ExitCode.COMPILATION_ERROR, result.exitCode)
        assertTrue(result.messages.contains("cannot depend on itself"))
    }

    @Test
    fun rejectsDuplicateTaskNamesInSameModule() {
        val source = SourceFile.kotlin(
            "Dup.kt",
            """
            package com.example.demo
            import com.github.asl.startup.Task
            @Task("dup")
            fun first() {}
            @Task("dup")
            fun second(): Int = 1
            """.trimIndent(),
        )
        val (result, _) = compile(source)
        assertEquals(KotlinCompilation.ExitCode.COMPILATION_ERROR, result.exitCode)
        assertTrue(result.messages.contains("Duplicate @Task name 'dup'"))
    }

    @Test
    fun rejectsTriggerWithoutTask() {
        val source = SourceFile.kotlin(
            "TriggerOnly.kt",
            """
            package com.example.demo
            import com.github.asl.startup.Trigger
            @Trigger("boot")
            fun orphan() {}
            """.trimIndent(),
        )
        val (result, _) = compile(source)
        assertEquals(KotlinCompilation.ExitCode.COMPILATION_ERROR, result.exitCode)
        assertTrue(result.messages.contains("@Trigger can only be applied"))
    }

    @Test
    fun rejectsEmptyTaskNameAndNegativeTimeout() {
        val source = SourceFile.kotlin(
            "BadArgs.kt",
            """
            package com.example.demo
            import com.github.asl.startup.Task
            @Task("  ")
            fun blankName() {}
            @Task("neg", timeoutMs = -5)
            fun negTimeout() {}
            """.trimIndent(),
        )
        val (result, _) = compile(source)
        assertEquals(KotlinCompilation.ExitCode.COMPILATION_ERROR, result.exitCode)
        assertTrue(result.messages.contains("non-blank 'name'"))
        assertTrue(result.messages.contains("invalid timeoutMs=-5"))
    }

    @Test
    fun rejectsBlankProcessPatternAndOverloadedDuplicateTaskNames() {
        val source = SourceFile.kotlin(
            "BadProcessAndOverload.kt",
            """
            package com.example.demo
            import com.github.asl.startup.Task
            import com.github.asl.startup.Trigger
            @Task("blank_proc")
            @Trigger("boot", processes = ["   "])
            fun blankProc() {}
            @Task("overload_a")
            fun overloaded(x: Int) {}
            @Task("overload_a")
            fun overloaded(x: String) {}
            """.trimIndent(),
        )
        val (result, _) = compile(source)
        assertEquals(KotlinCompilation.ExitCode.COMPILATION_ERROR, result.exitCode)
        assertTrue(result.messages.contains("non-blank process patterns"))
        assertTrue(result.messages.contains("Duplicate @Task name 'overload_a'"))
    }
}
