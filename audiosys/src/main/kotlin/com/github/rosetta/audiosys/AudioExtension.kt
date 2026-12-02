package com.github.rosetta.audiosys

import android.content.Context
import android.media.AudioManager
import android.util.Log
import com.github.rosetta.arch.SentryExtension
import com.google.auto.service.AutoService
import java.io.File
import java.security.MessageDigest

@AutoService(SentryExtension::class)
class AudioExtension : SentryExtension {
    override fun open(context: Context, sentryId: String): AutoCloseable {
        val directory = socketDirectory(context, sentryId)
        val manager = context.getSystemService(AudioManager::class.java)
        if (manager == null) {
            Log.w(TAG, "AudioManager unavailable for Sentry $sentryId")
            return inactive
        }
        return try {
            AudioSession.open(manager, File(directory, "native"))
        } catch (error: AudioException) {
            Log.w(TAG, "Audio unavailable for Sentry $sentryId at $directory", error)
            inactive
        } catch (error: UnsatisfiedLinkError) {
            Log.e(TAG, "Cannot load native audio for Sentry $sentryId", error)
            inactive
        }
    }

    companion object {
        internal const val TAG = "RosettaAudio"
        private val inactive = AutoCloseable {}

        /** The host source of an OCI bind exposing this Sentry's PulseAudio endpoint. */
        @JvmStatic
        fun socketDirectory(context: Context, sentryId: String): File {
            require(sentryId.isNotEmpty())
            val digest = MessageDigest.getInstance("SHA-256").digest(sentryId.encodeToByteArray())
            return File(context.filesDir, "audio/${digest.toHexString(0, 12)}")
        }
    }
}
