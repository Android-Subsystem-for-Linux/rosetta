package com.github.asl.sys.audio

import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.TradeKey
import com.github.asl.process.TradeLaunchPolicy
import org.junit.Assert.assertEquals
import org.junit.Test

class AudioTradePolicyTest {
    @Test
    fun declaresOnDemandSharedSingletonPolicy() {
        val factory = AudioTrade.Factory()
        assertEquals(TradeKey("audio"), factory.key)
        assertEquals(
            TradeLaunchPolicy.SharedSingleton(EmptyArgument),
            factory.launchPolicy,
        )
    }
}
