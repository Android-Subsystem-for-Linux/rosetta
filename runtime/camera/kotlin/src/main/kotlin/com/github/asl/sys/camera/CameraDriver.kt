package com.github.asl.sys.camera

import com.github.asl.sys.core.ContainerDriver
import com.github.asl.sys.core.SingletonContainerDriver
import com.google.auto.service.AutoService

@AutoService(ContainerDriver::class)
class CameraDriver : SingletonContainerDriver(id = "camera")
