package com.github.rosetta.gradle

import com.android.build.api.dsl.ApplicationExtension
import org.gradle.api.Plugin
import org.gradle.api.Project
import org.gradle.kotlin.dsl.getByType

class AndroidApplicationPlugin : Plugin<Project> {
    override fun apply(project: Project) {
        project.pluginManager.apply("com.android.application")
        val android = project.extensions.getByType<ApplicationExtension>()
        Conventions.android(project, android)
        android.defaultConfig.targetSdk =
            project.providers.gradleProperty("androidTargetSdk").get().toInt()
    }
}
