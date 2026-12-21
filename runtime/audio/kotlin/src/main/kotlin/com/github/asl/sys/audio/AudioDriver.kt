package com.github.asl.sys.audio

import com.github.asl.sys.core.ContainerDriver
import com.github.asl.sys.core.SingletonContainerDriver
import com.google.auto.service.AutoService

@AutoService(ContainerDriver::class)
class AudioDriver : SingletonContainerDriver(id = "audio", allowSubcontainer = true)
