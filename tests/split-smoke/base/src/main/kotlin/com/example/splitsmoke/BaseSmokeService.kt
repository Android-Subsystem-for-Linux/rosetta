package com.example.splitsmoke

import com.google.auto.service.AutoService

@AutoService(SmokeContract::class)
class BaseSmokeService : SmokeContract {
    override fun id(): String = "base"
}
