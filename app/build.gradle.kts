import com.android.build.api.artifact.SingleArtifact
import java.awt.AlphaComposite
import java.awt.Color
import java.awt.Graphics2D
import java.awt.RenderingHints
import java.awt.geom.AffineTransform
import java.awt.geom.Ellipse2D
import java.awt.image.BufferedImage
import javax.imageio.ImageIO

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose.compiler)
    alias(libs.plugins.kotlin.serialization)
}

android {
    ndkVersion = providers.gradleProperty("ndkVersion").get()
    namespace = "com.github.rosetta.app"
    compileSdk = providers.gradleProperty("androidCompileSdk").get().toInt()

    defaultConfig {
        applicationId = "com.github.rosetta.app"
        minSdk = providers.gradleProperty("androidMinSdk").get().toInt()
        ndk { abiFilters += "arm64-v8a" }
        targetSdk = providers.gradleProperty("androidTargetSdk").get().toInt()
        versionCode = 1
        versionName = "1.0"

        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_11
        targetCompatibility = JavaVersion.VERSION_11
    }
    buildFeatures {
        compose = true
    }
    // 每个 Worker 都是独立的 AMS 进程。dex 以不压缩、页对齐方式打包,ART
    // 直接映射 APK 内的 dex,每次进程出生不再解压数十 MB 的类文件。
    packaging {
        dex { useLegacyPackaging = false }
    }
}

androidComponents.onVariants { variant ->
    variant.androidResources.noCompress.addAll(
        variant.artifacts.get(SingleArtifact.ASSETS).map { merged ->
            val root = merged.asFile
            root.resolve("uncompressed").walkTopDown().filter { it.isFile }
                .map { "assets/" + it.relativeTo(root).invariantSeparatorsPath }.sorted().toList()
        },
    )
}

dependencies {
    implementation(project(":workers"))
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.core.splashscreen)
    implementation(libs.material)
    /* Compose 控制台。 */
    implementation(platform(libs.androidx.compose.bom))
    implementation(libs.androidx.compose.ui)
    implementation(libs.androidx.compose.ui.tooling.preview)
    implementation(libs.androidx.compose.material3)
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.lifecycle.viewmodel.compose)
    implementation(libs.kotlinx.serialization.json)
    testImplementation(libs.junit)
    androidTestImplementation(libs.androidx.junit)
    androidTestImplementation(libs.androidx.espresso.core)
    androidTestImplementation(libs.androidx.room.runtime)
    androidTestImplementation(libs.androidx.lifecycle.runtime.ktx)
    androidTestImplementation(variantOf(libs.jna) { artifactType("aar") })
}

kotlin {
    compilerOptions { allWarningsAsErrors.set(true) }
}

@CacheableTask
abstract class GenerateSplashPortraits : DefaultTask() {
    @get:InputFile
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val portrait: RegularFileProperty

    @get:OutputDirectory
    abstract val resourceDirectory: DirectoryProperty

    @TaskAction
    fun generate() {
        var level = compose(ImageIO.read(portrait.get().asFile))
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
            val file = resourceDirectory.file("drawable-$density/mascot_splash.png").get().asFile
            file.parentFile.mkdirs()
            ImageIO.write(resize(level, size), "png", file)
        }
    }

    private fun compose(source: BufferedImage): BufferedImage {
        val size = 2048
        val diameter = size * 676.0 / 1024
        val margin = (size - diameter) / 2
        // 给头饰和两侧发髻留白，让胸前衣料越过圆底，由同一圆弧收边。
        val side = diameter * 0.92
        val placement = AffineTransform.getTranslateInstance(
            (size - side) / 2,
            margin + diameter * 0.09,
        )
        placement.scale(side / source.width, side / source.width)
        val art = draw(size) { drawImage(source, placement, null) }
        return draw(size) {
            setRenderingHint(RenderingHints.KEY_ANTIALIASING, RenderingHints.VALUE_ANTIALIAS_ON)
            color = Color.WHITE
            fill(Ellipse2D.Double(margin, margin, diameter, diameter))
            composite = AlphaComposite.SrcIn
            drawImage(art, 0, 0, null)
        }
    }

    private fun resize(source: BufferedImage, size: Int): BufferedImage =
        draw(size) { drawImage(source, 0, 0, size, size, null) }

    private fun draw(size: Int, paint: Graphics2D.() -> Unit): BufferedImage {
        val image = BufferedImage(size, size, BufferedImage.TYPE_INT_ARGB_PRE)
        val graphics = image.createGraphics()
        try {
            graphics.setRenderingHint(
                RenderingHints.KEY_INTERPOLATION,
                RenderingHints.VALUE_INTERPOLATION_BICUBIC,
            )
            graphics.paint()
        } finally {
            graphics.dispose()
        }
        return image
    }
}

androidComponents.onVariants { variant ->
    val name = variant.name.replaceFirstChar { it.uppercaseChar() }
    val generate = tasks.register<GenerateSplashPortraits>("generate${name}SplashPortraits") {
        portrait.set(layout.projectDirectory.file("src/main/artwork/mascot_splash_still.png"))
    }
    variant.sources.res?.addGeneratedSourceDirectory(
        generate,
        GenerateSplashPortraits::resourceDirectory,
    )
}
