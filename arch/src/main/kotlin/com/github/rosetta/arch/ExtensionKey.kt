package com.github.rosetta.arch

data class ExtensionKey(val value: String) {
    init {
        require(value.isNotEmpty())
    }
}
