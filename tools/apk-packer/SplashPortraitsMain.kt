package buildtools.apk

import java.awt.RenderingHints
import java.awt.image.BufferedImage
import java.io.File
import java.nio.file.Files
import java.nio.file.Path
import javax.imageio.ImageIO

/**
 * Scales a square portrait PNG down to the six Android density buckets using progressive
 * halving with premultiplied alpha and bicubic interpolation.
 */
object SplashPortraitsMain {
    @JvmStatic
    fun main(args: Array<String>) {
        require(args.size >= 3 && (args.size - 1) % 2 == 0) {
            "Usage: SplashPortraitsMain <portrait.png> <size> <out.png> [...]"
        }
        var level = requireNotNull(ImageIO.read(File(args[0]))) {
            "Failed to decode image: ${args[0]}"
        }
        require(level.width == level.height && level.width > 0) {
            "Portrait must be square: ${args[0]} (${level.width}x${level.height})"
        }
        val targets = (1 until args.size step 2)
            .map { i ->
                val size = args[i].toInt()
                require(size > 0) { "Target size must be positive: $size" }
                size to Path.of(args[i + 1])
            }
            .sortedByDescending { it.first }
        for ((size, out) in targets) {
            while (level.width / 2 >= size) {
                level = resize(level, level.width / 2)
            }
            Files.createDirectories(out.toAbsolutePath().parent)
            check(ImageIO.write(resize(level, size), "png", out.toFile())) {
                "No PNG ImageWriter available for $out"
            }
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
