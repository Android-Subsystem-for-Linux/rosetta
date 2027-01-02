package buildtools.hilt

/** Parsed static hook target `<internalOwner>#<methodName>` for bytecode rewriting. */
data class HookSpec(val ownerInternalName: String, val methodName: String) {
    companion object {
        fun parse(raw: String, flagName: String): HookSpec {
            val hash = raw.indexOf('#')
            require(hash > 0 && hash < raw.length - 1 && raw.indexOf('#', hash + 1) < 0) {
                "Invalid $flagName value '$raw' (expected <internalOwner>#<methodName>)"
            }
            val owner = raw.substring(0, hash).trim().replace('.', '/')
            val method = raw.substring(hash + 1).trim()
            require(owner.isNotEmpty() && method.isNotEmpty()) {
                "Invalid $flagName value '$raw' (owner and method must not be blank)"
            }
            return HookSpec(ownerInternalName = owner, methodName = method)
        }
    }
}
