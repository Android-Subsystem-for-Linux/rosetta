package buildtools.gobind.codegen

import buildtools.gobind.ir.Field
import buildtools.gobind.ir.Function
import buildtools.gobind.ir.Handle
import buildtools.gobind.ir.Interface
import buildtools.gobind.ir.Module
import buildtools.gobind.ir.Package
import buildtools.gobind.ir.Param
import buildtools.gobind.ir.Primitive
import buildtools.gobind.ir.Record
import buildtools.gobind.ir.TypeName
import buildtools.gobind.ir.TypeRef

/** Shared IR fixture builders for `KotlinPoetEmitterTest`. */
internal object IrTestFixtures {
    fun buildCallbackKindsModule(): Module {
        val itemRef = recRef("example.com/cb", "Item")
        return Module.newBuilder()
            .setLibName("cb")
            .setKotlinPackage("org.example.bind")
            .setRuntimePackage("org.example.rt")
            .addPackages(
                Package.newBuilder()
                    .setGoName("cb")
                    .setGoImportPath("example.com/cb")
                    .setKotlinPackage("org.example.bind.cb")
                    .addRecords(
                        Record.newBuilder()
                            .setGoName("Item")
                            .addFields(field("Tag", "tag", prim(Primitive.STRING))),
                    )
                    .addInterfaces(
                        Interface.newBuilder()
                            .setGoName("Host")
                            .setUsedKotlinToGo(true)
                            .addMethods(
                                fn("SyncScalar", "syncScalar", 1, ret = prim(Primitive.STRING))
                                    .addParams(param("n", "n", prim(Primitive.INT32))),
                            )
                            .addMethods(
                                fn("SyncString", "syncString", 2, ret = prim(Primitive.BYTES))
                                    .addParams(param("s", "s", prim(Primitive.STRING))),
                            )
                            .addMethods(
                                fn("SyncBytes", "syncBytes", 3, ret = itemRef)
                                    .addParams(param("b", "b", prim(Primitive.BYTES))),
                            )
                            .addMethods(
                                fn("AsyncUnit", "asyncUnit", 4, async = true)
                                    .addParams(param("flag", "flag", prim(Primitive.BOOL))),
                            )
                            .addMethods(
                                fn(
                                    "AsyncString",
                                    "asyncString",
                                    5,
                                    async = true,
                                    ret = prim(Primitive.STRING),
                                )
                                    .addParams(param("s", "s", prim(Primitive.STRING))),
                            )
                            .addMethods(
                                fn(
                                    "AsyncBytes",
                                    "asyncBytes",
                                    6,
                                    async = true,
                                    ret = prim(Primitive.BYTES),
                                )
                                    .addParams(param("a", "a", prim(Primitive.INT32)))
                                    .addParams(param("b", "b", prim(Primitive.STRING))),
                            )
                            .addMethods(
                                fn("AsyncRecord", "asyncRecord", 7, async = true, ret = itemRef)
                                    .addParams(param("item", "item", itemRef)),
                            ),
                    ),
            )
            .build()
    }

    fun buildHandlesAndInterfacesModule(): Module {
        val baseName = typeName("example.com/base", "Base")
        val childRef = ifaceRef("example.com/app", "Child")
        val hostRef = ifaceRef("example.com/app", "Host")
        val sessRef = handleRef("example.com/app", "Session")
        return Module.newBuilder()
            .setLibName("demo")
            .setKotlinPackage("org.example.bind")
            .setRuntimePackage("org.example.rt")
            .addPackages(
                Package.newBuilder()
                    .setGoName("base")
                    .setGoImportPath("example.com/base")
                    .setKotlinPackage("org.example.bind.base")
                    .addInterfaces(
                        Interface.newBuilder()
                            .setGoName("Base")
                            .setUsedGoToKotlin(true)
                            .addMethods(
                                fn("Ping", "ping", 1, async = true, ret = prim(Primitive.STRING))
                                    .setReturnsError(true),
                            ),
                    ),
            )
            .addPackages(
                Package.newBuilder()
                    .setGoName("app")
                    .setGoImportPath("example.com/app")
                    .setKotlinPackage("org.example.bind.app")
                    .addHandles(
                        Handle.newBuilder()
                            .setGoName("Session")
                            .addMethods(
                                fn("Send", "send", 2, ret = prim(Primitive.STRING))
                                    .addParams(param("other", "other", sessRef)),
                            )
                            .addMethods(
                                fn("OpenChild", "openChild", 3, async = true, ret = childRef)
                                    .setReturnsError(true),
                            ),
                    )
                    .addInterfaces(
                        Interface.newBuilder()
                            .setGoName("Child")
                            .setUsedGoToKotlin(true)
                            .addEmbedded(baseName)
                            .addMethods(fn("Name", "name", 4, ret = prim(Primitive.STRING))),
                    )
                    .addInterfaces(
                        Interface.newBuilder()
                            .setGoName("Host")
                            .setUsedKotlinToGo(true)
                            .addMethods(fn("GetSession", "getSession", 5, ret = sessRef))
                            .addMethods(
                                fn("Attach", "attach", 6, async = true, ret = sessRef)
                                    .setReturnsError(true)
                                    .addParams(param("c", "c", childRef)),
                            ),
                    )
                    .addFunctions(
                        fn("Start", "start", 7, async = true, ret = sessRef)
                            .setReturnsError(true)
                            .addParams(param("h", "h", hostRef)),
                    ),
            )
            .build()
    }

    fun buildOwnedBufferModule(): Module = Module.newBuilder()
        .setLibName("owned")
        .setKotlinPackage("org.example.bind")
        .setRuntimePackage("org.example.rt")
        .addPackages(
            Package.newBuilder()
                .setGoName("buf")
                .setGoImportPath("example.com/buf")
                .setKotlinPackage("org.example.bind.buf")
                .addFunctions(
                    fn(
                        "SyncMerge",
                        "syncMerge",
                        1,
                        ret = prim(Primitive.BYTES),
                        returnOwned = true,
                    )
                        .addParams(param("a", "a", prim(Primitive.BYTES), owned = true))
                        .addParams(param("b", "b", prim(Primitive.BYTES), owned = true)),
                )
                .addFunctions(
                    fn(
                        "AsyncTransform",
                        "asyncTransform",
                        2,
                        async = true,
                        ret = prim(Primitive.BYTES),
                        returnOwned = true,
                    )
                        .setReturnsError(true)
                        .addParams(param("src", "src", prim(Primitive.BYTES), owned = true)),
                )
                .addFunctions(
                    fn(
                        "AsyncConsumeTwo",
                        "asyncConsumeTwo",
                        3,
                        async = true,
                        ret = prim(Primitive.INT32),
                    )
                        .setReturnsError(true)
                        .addParams(param("first", "first", prim(Primitive.BYTES), owned = true))
                        .addParams(param("second", "second", prim(Primitive.BYTES), owned = true)),
                )
                .addFunctions(
                    fn(
                        "AsyncProduce",
                        "asyncProduce",
                        4,
                        async = true,
                        ret = prim(Primitive.BYTES),
                        returnOwned = true,
                    )
                        .setReturnsError(true)
                        .addParams(param("n", "n", prim(Primitive.INT32))),
                ),
        )
        .build()

    fun fn(
        go: String,
        kt: String,
        id: Int,
        async: Boolean = false,
        ret: TypeRef? = null,
        returnOwned: Boolean = false,
    ): Function.Builder = Function.newBuilder()
        .setGoName(go)
        .setKotlinName(kt)
        .setMethodId(id)
        .setHasContext(async)
        .setReturnOwnedBuffer(returnOwned)
        .apply { if (ret != null) setReturnType(ret) }

    fun typeName(pkg: String, name: String): TypeName =
        TypeName.newBuilder().setGoImportPath(pkg).setGoName(name).build()

    fun handleRef(pkg: String, name: String): TypeRef =
        TypeRef.newBuilder().setHandle(typeName(pkg, name)).build()

    fun ifaceRef(pkg: String, name: String): TypeRef =
        TypeRef.newBuilder().setIface(typeName(pkg, name)).build()

    fun recRef(pkg: String, name: String): TypeRef =
        TypeRef.newBuilder().setRecord(typeName(pkg, name)).build()

    fun prim(p: Primitive): TypeRef = TypeRef.newBuilder().setPrimitive(p).build()

    fun sliceRef(elem: TypeRef): TypeRef = TypeRef.newBuilder().setSlice(elem).build()

    fun param(
        go: String,
        kt: String,
        ref: TypeRef,
        direct: Boolean = false,
        owned: Boolean = false,
    ): Param = Param.newBuilder()
        .setGoName(go)
        .setKotlinName(kt)
        .setType(ref)
        .setDirectBuffer(direct)
        .setOwnedBuffer(owned)
        .build()

    fun field(go: String, kt: String, ref: TypeRef): Field = Field.newBuilder()
        .setGoName(go)
        .setKotlinName(kt)
        .setType(ref)
        .build()
}
