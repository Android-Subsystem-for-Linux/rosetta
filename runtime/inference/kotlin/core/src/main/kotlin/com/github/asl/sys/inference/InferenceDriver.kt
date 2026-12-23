package com.github.asl.sys.inference

import android.content.Context
import android.os.IBinder
import android.util.Log
import com.github.asl.sys.core.ContainerDriver
import com.github.asl.sys.core.SingletonContainerDriver
import com.github.asl.sys.core.SingletonDispatcher
import com.github.asl.sys.core.SingletonPeeker
import com.google.auto.service.AutoService

/**
 * Container driver for KServe v2 inference (`dev.asl.inference=true`): synchronously binds
 * per-container gRPC (`0666`) and host P2P D-Bus (`0600`) listeners before Sentry boots, unbinds
 * sessions on `docker stop` while preserving the container's model repository, and removes both
 * socket and model directories on `docker rm`.
 */
@AutoService(ContainerDriver::class)
class InferenceDriver :
    SingletonContainerDriver(
        id = "inference",
        allowSubcontainer = false,
        roleKey = InferenceRole.KEY,
    ) {
    override suspend fun onSingletonReady(endpoint: IBinder, containerId: String) {
        InferenceControlBinder.asClient(endpoint).bindContainer(containerId)
        if (Log.isLoggable(TAG, Log.INFO)) {
            Log.i(TAG, "Bound inference container $containerId")
        }
    }

    override suspend fun onContainerStopped(
        context: Context,
        containerId: String,
        peeker: SingletonPeeker,
    ) {
        if (containerId.isEmpty()) return
        if (!InferencePaths.socketDirectory(context.dataDir, containerId).exists()) return
        val endpoint = peeker.peek(InferenceRole.KEY) ?: return
        InferenceControlBinder.asClient(endpoint).unbindContainer(containerId)
    }

    override fun onContainerRemoved(
        context: Context,
        containerId: String,
        dispatcher: SingletonDispatcher,
    ) {
        if (containerId.isEmpty()) return
        val dataDir = context.dataDir
        if (!InferencePaths.hasContainerState(dataDir, containerId)) return
        dispatcher.ifRunning(InferenceRole.KEY) { endpoint ->
            InferenceControlBinder.asClient(endpoint).unbindContainer(containerId)
        }
        val socketDir = InferencePaths.socketDirectory(dataDir, containerId)
        if (socketDir.exists()) {
            socketDir.deleteRecursively()
        }
        val modelsDir = InferencePaths.modelsDirectory(dataDir, containerId)
        if (modelsDir.exists()) {
            modelsDir.deleteRecursively()
        }
        val stagingDir = InferencePaths.stagingDirectory(context.codeCacheDir, containerId)
        if (stagingDir.exists()) {
            stagingDir.deleteRecursively()
        }
    }

    private companion object {
        const val TAG = "AslInference"
    }
}
