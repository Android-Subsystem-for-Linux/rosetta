package com.github.asl.sys.bluetooth

import com.github.asl.container.ContainerDriver
import com.github.asl.container.SingletonContainerDriver
import com.google.auto.service.AutoService

@AutoService(ContainerDriver::class)
class BluetoothDriver : SingletonContainerDriver(id = "bluetooth")
