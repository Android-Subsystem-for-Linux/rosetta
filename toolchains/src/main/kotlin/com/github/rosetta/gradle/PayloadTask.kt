package com.github.rosetta.gradle

import java.io.File
import java.security.MessageDigest
import org.gradle.api.DefaultTask

/**
 * A task that assembles one payload tree and publishes the SHA256SUMS manifest next to it.
 * Paths in the manifest are relative to the component root, and the manifest never lists itself.
 */
abstract class PayloadTask : DefaultTask() {
    protected fun writeManifest(root: File) {
        val manifest = root.walkTopDown().filter { it.isFile }
            .map { it.relativeTo(root).invariantSeparatorsPath }.sorted()
            .joinToString("") { "${digest(File(root, it))}  $it\n" }
        File(root, "SHA256SUMS").writeText(manifest)
    }

    protected fun digest(file: File): String =
        MessageDigest.getInstance("SHA-256").digest(file.readBytes()).joinToString("") {
            "%02x".format(it)
        }
}
