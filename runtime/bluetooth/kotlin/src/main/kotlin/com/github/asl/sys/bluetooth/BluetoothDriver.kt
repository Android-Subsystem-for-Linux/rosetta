package com.github.asl.sys.bluetooth

import com.github.asl.sys.core.ContainerDriver
import com.github.asl.sys.core.SingletonContainerDriver
import com.google.auto.service.AutoService

@AutoService(ContainerDriver::class)
class BluetoothDriver : SingletonContainerDriver(id = "bluetooth")
