package buildtools.lint.unused

import buildtools.common.ArgParser
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.util.Locale
import kotlin.system.exitProcess

/**
 * Whole-repository Kotlin unused-symbol analyzer. Merges per-target [SymbolIndexFormat.Index]
 * files with AndroidManifest/XML/ServiceLoader entry points and reports unused declarations across
 * all visibilities (`private`, effective-private, `internal`, `protected`, `public`) as well as
 * write-only mutable properties.
 */
object UnusedSymbolsAnalyzerMain {
    data class Finding(val file: String, val line: Int, val message: String) : Comparable<Finding> {
        override fun compareTo(other: Finding): Int {
            val f = file.compareTo(other.file)
            if (f != 0) return f
            val l = line.compareTo(other.line)
            if (l != 0) return l
            return message.compareTo(other.message)
        }
    }

    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val parser = ArgParser.parse(expandArgs(rawArgs))
        val indexFiles = parser.paths("--index", absolute = true)
        val xmlFiles = parser.paths("--xml", absolute = true)
        val serviceFiles = parser.paths("--service-file", absolute = true)
        parser.requireAllConsumed()

        val indexes = indexFiles.map(SymbolIndexFormat::read)
        val externalJvmClasses = HashSet<String>()
        for (xml in xmlFiles) {
            if (Files.isRegularFile(xml)) collectXmlReferencedClasses(xml, externalJvmClasses)
        }
        for (sf in serviceFiles) {
            if (Files.isRegularFile(sf)) collectServiceFileClasses(sf, externalJvmClasses)
        }

        val findings = analyze(indexes, externalJvmClasses)
        if (findings.isEmpty()) exitProcess(0)
        for (f in findings) {
            System.err.println("e: ${f.file}:${f.line}: ${f.message}")
        }
        System.err.println("Found ${findings.size} unused Kotlin symbol(s) across the repository.")
        exitProcess(1)
    }

    internal fun analyze(
        indexes: List<SymbolIndexFormat.Index>,
        externalJvmClasses: Set<String> = emptySet(),
    ): List<Finding> {
        val allDecls = ArrayList<SymbolIndexFormat.Decl>()
        val declById = LinkedHashMap<String, SymbolIndexFormat.Decl>()
        val declsByOwner = HashMap<String, MutableList<SymbolIndexFormat.Decl>>()
        val readRefs = ArrayList<SymbolIndexFormat.Ref>()
        val writeIds = HashSet<String>()
        val enumAllClasses = HashSet<String>()
        val bytecodeClasses = HashSet<String>(externalJvmClasses)
        val bytecodeMembers = HashSet<String>()

        for (idx in indexes) {
            for (d in idx.decls) {
                if (declById.putIfAbsent(d.id, d) == null) {
                    allDecls += d
                    if (d.ownerClassId.isNotEmpty()) {
                        declsByOwner.getOrPut(d.ownerClassId) { ArrayList() }.add(d)
                    }
                }
            }
            for (r in idx.refs) {
                when (r.kind) {
                    "READ" -> readRefs += r
                    "WRITE" -> writeIds += r.targetId
                    "ENUM_ALL" -> enumAllClasses += r.targetId
                }
            }
            bytecodeClasses += idx.bytecodeClasses
            bytecodeClasses += idx.serviceProviders
            bytecodeMembers += idx.bytecodeMembers
        }

        val privateIds = allDecls.asSequence()
            .filter { it.visibility == "PRIVATE" }
            .map { it.id }
            .toHashSet()
        val privateGraph = HashMap<String, MutableList<String>>()
        val usedIds = HashSet<String>()
        val queue = ArrayDeque<String>()

        fun markUsed(id: String) {
            if (!usedIds.add(id)) return
            queue.addLast(id)
            val decl = declById[id] ?: return
            if (decl.ownerClassId.isNotEmpty()) {
                markUsed(decl.ownerClassId)
            }
            for (sup in decl.overrides) {
                markUsed(sup)
            }
        }

        // 1. Direct READ references: non-private callers seed reachability immediately; private
        // callers become graph edges so mutually-recursive dead private code stays unreachable.
        for (r in readRefs) {
            if (r.callerId in privateIds) {
                privateGraph.getOrPut(r.callerId) { ArrayList() }.add(r.targetId)
            } else {
                markUsed(r.targetId)
            }
        }
        // WRITE references to properties with custom setters or delegates execute side effects.
        for (id in writeIds) {
            val decl = declById[id]
            if (decl != null && !decl.isWriteOnlyCandidate) {
                markUsed(id)
            }
        }

        // 2. Entry points propagate to overrides/enclosing classes; plain overrides are exempt from
        // direct reporting without marking their uncalled supertype declarations as used.
        for (d in allDecls) {
            if (d.isEntryPoint) {
                markUsed(d.id)
            } else if (d.isOverride) {
                usedIds += d.id
                queue.addLast(d.id)
            }
        }

        // 3. Bytecode & XML/ServiceLoader references.
        for (d in allDecls) {
            if (d.id in usedIds) continue
            if (d.kind in CLASS_KINDS && d.jvmOwner in bytecodeClasses) {
                markUsed(d.id)
            } else if (matchesBytecodeMember(d, bytecodeMembers)) {
                markUsed(d.id)
            }
        }

        // 4. Propagate reachability through private-caller edges and bulk enum accesses.
        while (queue.isNotEmpty()) {
            val current = queue.removeFirst()
            if (current in enumAllClasses) {
                declsByOwner[current]?.forEach { member ->
                    if (member.kind == "ENUM_ENTRY") markUsed(member.id)
                }
            }
            privateGraph[current]?.forEach(::markUsed)
        }
        for (enumClassKey in enumAllClasses) {
            if (enumClassKey !in privateIds) {
                markUsed(enumClassKey)
                declsByOwner[enumClassKey]?.forEach { member ->
                    if (member.kind == "ENUM_ENTRY") markUsed(member.id)
                }
            }
        }
        while (queue.isNotEmpty()) {
            privateGraph[queue.removeFirst()]?.forEach(::markUsed)
        }

        // 5. Data/value/annotation primary constructor properties are used when their class is used.
        for (d in allDecls) {
            if (d.isDataClassCtorProp && d.ownerClassId in usedIds) {
                usedIds += d.id
            }
        }

        val findings = ArrayList<Finding>()
        for (d in allDecls) {
            if (d.id in usedIds) continue
            if (hasUnusedEnclosingClass(d, declById, usedIds)) continue

            if (d.isWriteOnlyCandidate && d.id in writeIds) {
                findings += Finding(
                    file = d.file,
                    line = d.line,
                    message = "Property `${d.name}` (${d.visibility.lowercase(Locale.ROOT)}) " +
                        "is assigned but never read [UnusedSymbol]",
                )
            } else {
                val kindLabel = d.kind.lowercase(Locale.ROOT).replace('_', ' ')
                findings += Finding(
                    file = d.file,
                    line = d.line,
                    message = "Unused ${d.visibility.lowercase(Locale.ROOT)} $kindLabel " +
                        "`${d.name}` [UnusedSymbol]",
                )
            }
        }
        findings.sort()
        return findings
    }

    private fun hasUnusedEnclosingClass(
        decl: SymbolIndexFormat.Decl,
        declById: Map<String, SymbolIndexFormat.Decl>,
        usedIds: Set<String>,
    ): Boolean {
        var owner = decl.ownerClassId
        while (owner.isNotEmpty()) {
            val ownerDecl = declById[owner]
            if (ownerDecl != null && owner !in usedIds) return true
            owner = ownerDecl?.ownerClassId.orEmpty()
        }
        return false
    }

    private fun matchesBytecodeMember(
        decl: SymbolIndexFormat.Decl,
        bytecodeMembers: Set<String>,
    ): Boolean {
        if (decl.jvmOwner.isEmpty()) return false
        val owner = decl.jvmOwner
        if ("$owner#${decl.jvmName}" in bytecodeMembers) return true
        if (decl.kind == "PROPERTY") {
            val cap = decl.name.replaceFirstChar { it.uppercaseChar() }
            if ("$owner#get$cap" in bytecodeMembers ||
                "$owner#set$cap" in bytecodeMembers ||
                "$owner#is$cap" in bytecodeMembers
            ) {
                return true
            }
            if (owner.endsWith("\$Companion")) {
                val outer = owner.removeSuffix("\$Companion")
                if ("$outer#${decl.jvmName}" in bytecodeMembers ||
                    "$outer#get$cap" in bytecodeMembers ||
                    "$outer#set$cap" in bytecodeMembers
                ) {
                    return true
                }
            }
        }
        if (decl.kind == "FUNCTION" && owner.endsWith("\$Companion")) {
            val outer = owner.removeSuffix("\$Companion")
            if ("$outer#${decl.jvmName}" in bytecodeMembers) return true
        }
        return false
    }

    private fun collectXmlReferencedClasses(xmlPath: Path, out: MutableSet<String>) {
        val text = Files.readString(xmlPath, StandardCharsets.UTF_8)
        val manifestPkg = MANIFEST_PACKAGE_RE.find(text)?.groupValues?.get(1).orEmpty()
        for (match in FQN_CLASS_RE.findAll(text)) {
            out += match.value.replace('.', '/')
        }
        if (manifestPkg.isNotEmpty()) {
            for (match in RELATIVE_ANDROID_NAME_RE.findAll(text)) {
                out += "$manifestPkg${match.groupValues[1]}".replace('.', '/')
            }
        }
    }

    private fun collectServiceFileClasses(serviceFile: Path, out: MutableSet<String>) {
        val serviceName = serviceFile.fileName.toString()
        if ('.' in serviceName) out += serviceName.replace('.', '/')
        for (raw in Files.readAllLines(serviceFile, StandardCharsets.UTF_8)) {
            val cleaned = raw.substringBefore('#').trim()
            if (cleaned.isNotEmpty()) out += cleaned.replace('.', '/')
        }
    }

    private fun expandArgs(rawArgs: Array<String>): Array<String> {
        if (rawArgs.none { it.startsWith("@") }) return rawArgs
        return buildList(rawArgs.size) {
            for (arg in rawArgs) {
                if (arg.startsWith("@") && arg.length > 1) {
                    addAll(
                        Files.readAllLines(Path.of(arg.substring(1)), StandardCharsets.UTF_8)
                            .filter { it.isNotEmpty() },
                    )
                } else {
                    add(arg)
                }
            }
        }.toTypedArray()
    }

    private val CLASS_KINDS = setOf("CLASS", "OBJECT", "INTERFACE", "ENUM")
    private val MANIFEST_PACKAGE_RE = Regex("""package\s*=\s*"([a-zA-Z0-9_.]+)"""")
    private val RELATIVE_ANDROID_NAME_RE = Regex("""android:name\s*=\s*"(\.[A-Za-z0-9_.$]+)"""")
    private val FQN_CLASS_RE =
        Regex("""\b(?:com|org|buildtools)\.[a-z0-9_]+(?:\.[a-z0-9_]+)*\.[A-Z][A-Za-z0-9_$]*""")
}
