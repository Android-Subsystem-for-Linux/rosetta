package com.github.rosetta.gradle

import java.awt.RenderingHints
import java.awt.image.BufferedImage
import javax.imageio.ImageIO
import org.gradle.api.DefaultTask
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.tasks.CacheableTask
import org.gradle.api.tasks.InputFile
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction

/**
 * Scales the splash portrait to the six standard densities as `mascot_splash_still` PNGs,
 * halving with premultiplied alpha until each size is reached.
 */
@CacheableTask
abstract class GenerateSplashPortraits : DefaultTask() {
    @get:InputFile
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val portrait: RegularFileProperty

    @get:OutputDirectory
    abstract val resourceDirectory: DirectoryProperty

    @TaskAction
    fun generate() {
        val output = resourceDirectory.get().asFile
        output.deleteRecursively()
        var level = ImageIO.read(portrait.get().asFile)
        val sizes = listOf(
            "xxxhdpi" to 1152,
            "xxhdpi" to 864,
            "xhdpi" to 576,
            "hdpi" to 432,
            "mdpi" to 288,
            "ldpi" to 216,
        )
        for ((density, size) in sizes) {
            while (level.width / 2 >= size) level = resize(level, level.width / 2)
            val file = output.resolve("drawable-$density/mascot_splash_still.png")
            file.parentFile.mkdirs()
            ImageIO.write(resize(level, size), "png", file)
        }
    }

    private fun resize(source: BufferedImage, size: Int): BufferedImage {
        val image = BufferedImage(size, size, BufferedImage.TYPE_INT_ARGB_PRE)
        val graphics = image.createGraphics()
        try {
            graphics.setRenderingHint(
                RenderingHints.KEY_INTERPOLATION,
                RenderingHints.VALUE_INTERPOLATION_BICUBIC,
            )
            graphics.drawImage(source, 0, 0, size, size, null)
        } finally {
            graphics.dispose()
        }
        return image
    }
}
