package buildtools.lint.unused

import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path

/**
 * Compact line-oriented TSV interchange format between the per-target Analysis API indexer
 * ([SymbolIndexerMain]) and the whole-repo aggregator ([UnusedSymbolsAnalyzerMain]).
 */
object SymbolIndexFormat {
    data class Decl(
        val id: String,
        val file: String,
        val line: Int,
        val kind: String,
        val name: String,
        val visibility: String,
        val ownerClassId: String,
        val jvmOwner: String,
        val jvmName: String,
        val isEntryPoint: Boolean,
        val isOverride: Boolean,
        val isWriteOnlyCandidate: Boolean,
        val isDataClassCtorProp: Boolean,
        val overrides: List<String>,
    )

    data class Ref(val callerId: String, val targetId: String, val kind: String)

    data class Index(
        val decls: List<Decl>,
        val refs: List<Ref>,
        val bytecodeClasses: Set<String>,
        val bytecodeMembers: Set<String>,
        val serviceProviders: Set<String>,
    )

    fun write(path: Path, index: Index) {
        Files.createDirectories(path.parent)
        val lines = ArrayList<String>(
            index.decls.size + index.refs.size + index.bytecodeClasses.size +
                index.bytecodeMembers.size + index.serviceProviders.size,
        )
        for (d in index.decls) {
            val flags = buildString {
                if (d.isEntryPoint) append('E')
                if (d.isOverride) append('O')
                if (d.isWriteOnlyCandidate) append('W')
                if (d.isDataClassCtorProp) append('D')
            }
            lines += listOf(
                "D",
                escape(d.id),
                escape(d.file),
                d.line.toString(),
                d.kind,
                escape(d.name),
                d.visibility,
                escape(d.ownerClassId),
                escape(d.jvmOwner),
                escape(d.jvmName),
                flags,
                d.overrides.joinToString("|", transform = ::escape),
            ).joinToString("\t")
        }
        for (r in index.refs) {
            lines += "R\t${escape(r.callerId)}\t${escape(r.targetId)}\t${r.kind}"
        }
        for (c in index.bytecodeClasses.sorted()) {
            lines += "BC\t${escape(c)}"
        }
        for (m in index.bytecodeMembers.sorted()) {
            lines += "BM\t${escape(m)}"
        }
        for (s in index.serviceProviders.sorted()) {
            lines += "SP\t${escape(s)}"
        }
        Files.write(path, lines, StandardCharsets.UTF_8)
    }

    fun read(path: Path): Index {
        val decls = ArrayList<Decl>()
        val refs = ArrayList<Ref>()
        val bytecodeClasses = HashSet<String>()
        val bytecodeMembers = HashSet<String>()
        val serviceProviders = HashSet<String>()

        for (rawLine in Files.readAllLines(path, StandardCharsets.UTF_8)) {
            if (rawLine.isEmpty()) continue
            val parts = rawLine.split('\t')
            when (parts[0]) {
                "D" -> {
                    val flags = parts[10]
                    val overrides = if (parts.size > 11 && parts[11].isNotEmpty()) {
                        parts[11].split('|').map(::unescape)
                    } else {
                        emptyList()
                    }
                    decls += Decl(
                        id = unescape(parts[1]),
                        file = unescape(parts[2]),
                        line = parts[3].toInt(),
                        kind = parts[4],
                        name = unescape(parts[5]),
                        visibility = parts[6],
                        ownerClassId = unescape(parts[7]),
                        jvmOwner = unescape(parts[8]),
                        jvmName = unescape(parts[9]),
                        isEntryPoint = 'E' in flags,
                        isOverride = 'O' in flags,
                        isWriteOnlyCandidate = 'W' in flags,
                        isDataClassCtorProp = 'D' in flags,
                        overrides = overrides,
                    )
                }

                "R" -> refs += Ref(
                    callerId = unescape(parts[1]),
                    targetId = unescape(parts[2]),
                    kind = parts[3],
                )

                "BC" -> bytecodeClasses += unescape(parts[1])

                "BM" -> bytecodeMembers += unescape(parts[1])

                "SP" -> serviceProviders += unescape(parts[1])
            }
        }
        return Index(decls, refs, bytecodeClasses, bytecodeMembers, serviceProviders)
    }

    private fun escape(s: String): String =
        s.replace("\\", "\\\\").replace("\t", "\\t").replace("\n", "\\n").replace("|", "\\p")

    private fun unescape(s: String): String {
        if ('\\' !in s) return s
        val out = StringBuilder(s.length)
        var i = 0
        while (i < s.length) {
            val ch = s[i]
            if (ch == '\\' && i + 1 < s.length) {
                when (s[i + 1]) {
                    '\\' -> out.append('\\')
                    't' -> out.append('\t')
                    'n' -> out.append('\n')
                    'p' -> out.append('|')
                    else -> out.append(s[i + 1])
                }
                i += 2
            } else {
                out.append(ch)
                i++
            }
        }
        return out.toString()
    }
}
