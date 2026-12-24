package com.github.asl.rosetta

import com.github.asl.container.HostFontImage
import com.google.auto.service.AutoService

@AutoService(HostFontImage::class)
class RosettaFontImage : HostFontImage {
    override val id: String = "bundled"
    override val imageName: String = "fonts.erofs"
}
