package com.github.asl.sys.audio

import com.github.asl.container.ContainerDriver
import com.github.asl.container.SingletonContainerDriver
import com.google.auto.service.AutoService

@AutoService(ContainerDriver::class)
class AudioDriver : SingletonContainerDriver(id = "audio", allowSubcontainer = true)
