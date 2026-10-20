pluginManagement {
    repositories {
        google {
            content {
                includeGroupByRegex("com\\.android.*")
                includeGroupByRegex("com\\.google.*")
                includeGroupByRegex("androidx.*")
            }
        }
        mavenCentral()
        gradlePluginPortal()
    }
}
dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google {
            content {
                includeGroupByRegex("com\\.android.*")
                includeGroupByRegex("com\\.google.*")
                includeGroupByRegex("androidx.*")
            }
        }
        mavenCentral()
    }
}

rootProject.name = "rosetta"
include(":app")
include(":core")
include(":proto")
include(":workers")
include(":ksp")
include(":annotations")
include(":a64shim")
include(":shim")
include(":tests:dbt_fgs_probe")
include(":lint-rules")
project(":lint-rules").projectDir = file("ci/lint-rules")
