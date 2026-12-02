package com.github.rosetta.audiosys

import android.content.Context
import android.media.AudioManager
import android.util.Log
import com.github.rosetta.arch.Extension
import com.github.rosetta.arch.ExtensionEnvironment
import com.github.rosetta.arch.ExtensionFactory
import com.github.rosetta.arch.ExtensionKey
import com.google.auto.service.AutoService
import java.io.File
import java.security.MessageDigest

class AudioExtension(arguments: String, environment: ExtensionEnvironment) :
    Extension<String>(arguments, environment) {
    @AutoService(ExtensionFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : ExtensionFactory<String> {
        override val key = KEY
        override val argumentsType = String::class.java
        override fun create(arguments: String, environment: ExtensionEnvironment) =
            AudioExtension(arguments, environment)
    }

    private var session: AudioSession? = null

    override suspend fun bound() {
        val directory = socketDirectory(applicationContext, arguments)
        val manager = applicationContext.getSystemService(AudioManager::class.java)
        if (manager == null) {
            Log.w(TAG, "AudioManager unavailable for $arguments")
            return
        }
        session = try {
            AudioSession.open(manager, File(directory, "native"), scope)
        } catch (error: AudioException) {
            Log.w(TAG, "Audio unavailable for $arguments at $directory", error)
            null
        } catch (error: UnsatisfiedLinkError) {
            Log.e(TAG, "Cannot load native audio for $arguments", error)
            null
        }
    }

    override suspend fun close() {
        val current = session ?: return
        session = null
        current.close()
    }

    companion object {
        internal const val TAG = "RosettaAudio"
        val KEY = ExtensionKey("audio")

        /** The host source of an OCI bind exposing this container's PulseAudio endpoint. */
        @JvmStatic
        fun socketDirectory(context: Context, id: String): File {
            require(id.isNotEmpty())
            val digest = MessageDigest.getInstance("SHA-256").digest(id.encodeToByteArray())
            return File(context.filesDir, "audio/${digest.toHexString(0, 12)}")
        }
    }
}
