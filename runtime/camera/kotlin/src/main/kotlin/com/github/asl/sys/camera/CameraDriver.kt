package com.github.asl.sys.camera

import com.github.asl.container.ContainerDriver
import com.github.asl.container.SingletonContainerDriver
import com.google.auto.service.AutoService

@AutoService(ContainerDriver::class)
class CameraDriver : SingletonContainerDriver(id = "camera")
