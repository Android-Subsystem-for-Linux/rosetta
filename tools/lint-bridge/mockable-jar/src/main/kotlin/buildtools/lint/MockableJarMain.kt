package buildtools.lint

import com.android.builder.testing.MockableJarGenerator
import java.nio.file.Files
import java.nio.file.Path

/** Generates a returnDefaultValues=true mockable android.jar for hermetic JVM unit tests. */
object MockableJarMain {
    @JvmStatic
    fun main(args: Array<String>) {
        require(args.size == 2) {
            "Usage: MockableJarMain <android.jar> <out_mockable.jar>"
        }
        val input = Path.of(args[0])
        val output = Path.of(args[1])
        Files.createDirectories(output.toAbsolutePath().parent)
        MockableJarGenerator(true).createMockableJar(input.toFile(), output.toFile())
    }
}
