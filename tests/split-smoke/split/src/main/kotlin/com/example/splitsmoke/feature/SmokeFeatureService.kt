package com.example.splitsmoke.feature

import com.example.splitsmoke.SmokeContract
import com.google.auto.service.AutoService

@AutoService(SmokeContract::class)
class SmokeFeatureService : SmokeContract {
    override fun id(): String = "smoke"
}
