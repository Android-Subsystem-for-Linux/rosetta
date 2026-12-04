package buildlogic.cache

import java.io.File

/**
 * Resolved Bazel remote-cache settings from `.bazelrc` -> `~/.bazelrc` -> `.bazelrc.user`,
 * including recursive expansion of `build --config=<name>` / `common --config=<name>`.
 */
class BazelRemoteCacheConfig(
    val endpoint: String?,
    val instanceName: String,
    val upload: Boolean?,
    val headers: Map<String, String>,
) {
    companion object {
        fun parseWorkspace(
            workspaceDir: File,
            userHome: File = File(System.getProperty("user.home")),
        ): BazelRemoteCacheConfig = parseFiles(
            listOf(
                workspaceDir.resolve(".bazelrc"),
                userHome.resolve(".bazelrc"),
                workspaceDir.resolve(".bazelrc.user"),
            ),
        )

        fun parseFiles(files: List<File>): BazelRemoteCacheConfig {
            val baseFlags = mutableListOf<String>()
            val configFlags = linkedMapOf<String, MutableList<String>>()
            for (file in files) {
                if (!file.isFile) continue
                for (rawLine in readLogicalLines(file)) {
                    val tokens = tokenize(rawLine)
                    if (tokens.size < 2) continue
                    val command = tokens[0]
                    val flags = tokens.subList(1, tokens.size)
                    when {
                        command == "common" || command == "build" -> baseFlags.addAll(flags)

                        command.startsWith("common:") -> {
                            val name = command.substringAfter(':')
                            if (name.isNotEmpty()) {
                                configFlags.getOrPut(name) { mutableListOf() }.addAll(flags)
                            }
                        }

                        command.startsWith("build:") -> {
                            val name = command.substringAfter(':')
                            if (name.isNotEmpty()) {
                                configFlags.getOrPut(name) { mutableListOf() }.addAll(flags)
                            }
                        }
                    }
                }
            }

            val expanded = mutableListOf<String>()
            expandFlags(baseFlags, configFlags, expanded, mutableSetOf())
            return interpretFlags(expanded)
        }

        private fun readLogicalLines(file: File): List<String> {
            val result = mutableListOf<String>()
            val current = StringBuilder()
            for (raw in file.readLines(Charsets.UTF_8)) {
                val stripped = stripComment(raw).trim()
                if (stripped.isEmpty()) {
                    if (current.isNotEmpty()) {
                        result.add(current.toString())
                        current.setLength(0)
                    }
                    continue
                }
                if (stripped.endsWith("\\")) {
                    current.append(stripped.dropLast(1)).append(' ')
                } else {
                    current.append(stripped)
                    result.add(current.toString())
                    current.setLength(0)
                }
            }
            if (current.isNotEmpty()) {
                result.add(current.toString())
            }
            return result
        }

        private fun stripComment(line: String): String {
            var quote: Char? = null
            for (i in line.indices) {
                val c = line[i]
                if (quote != null) {
                    if (c == quote) quote = null
                } else if (c == '"' || c == '\'') {
                    quote = c
                } else if (c == '#') {
                    return line.substring(0, i)
                }
            }
            return line
        }

        private fun tokenize(line: String): List<String> {
            val tokens = mutableListOf<String>()
            val current = StringBuilder()
            var quote: Char? = null
            var i = 0
            while (i < line.length) {
                val c = line[i]
                when {
                    quote != null -> {
                        if (c == quote) {
                            quote = null
                        } else {
                            current.append(c)
                        }
                    }

                    c == '"' || c == '\'' -> quote = c

                    c.isWhitespace() -> {
                        if (current.isNotEmpty()) {
                            tokens.add(current.toString())
                            current.setLength(0)
                        }
                    }

                    else -> current.append(c)
                }
                i++
            }
            if (current.isNotEmpty()) {
                tokens.add(current.toString())
            }
            return tokens
        }

        private fun expandFlags(
            flags: List<String>,
            configFlags: Map<String, List<String>>,
            out: MutableList<String>,
            activeConfigs: MutableSet<String>,
        ) {
            var i = 0
            while (i < flags.size) {
                val token = flags[i]
                val configName = when {
                    token.startsWith("--config=") -> token.substringAfter('=')
                    token == "--config" && i + 1 < flags.size -> flags[++i]
                    else -> null
                }
                if (configName != null) {
                    val nested = configFlags[configName]
                    if (nested != null && activeConfigs.add(configName)) {
                        expandFlags(nested, configFlags, out, activeConfigs)
                        activeConfigs.remove(configName)
                    }
                } else {
                    out.add(token)
                }
                i++
            }
        }

        private fun interpretFlags(flags: List<String>): BazelRemoteCacheConfig {
            var endpoint: String? = null
            var instanceName = ""
            var upload: Boolean? = null
            val headers = linkedMapOf<String, String>()
            var i = 0
            while (i < flags.size) {
                val token = flags[i]
                when {
                    token.startsWith("--remote_cache=") -> {
                        endpoint = token.substringAfter('=').trim().ifEmpty { null }
                    }

                    token == "--remote_cache" && i + 1 < flags.size -> {
                        endpoint = flags[++i].trim().ifEmpty { null }
                    }

                    token == "--noremote_cache" -> endpoint = null

                    token.startsWith("--remote_instance_name=") -> {
                        instanceName = token.substringAfter('=').trim()
                    }

                    token == "--remote_instance_name" && i + 1 < flags.size -> {
                        instanceName = flags[++i].trim()
                    }

                    token == "--remote_upload_local_results" -> upload = true

                    token == "--noremote_upload_local_results" -> upload = false

                    token.startsWith("--remote_upload_local_results=") -> {
                        upload = parseFlagBool(token.substringAfter('='), upload)
                    }

                    token.startsWith("--remote_header=") -> {
                        addHeader(token.substringAfter('='), headers)
                    }

                    token == "--remote_header" && i + 1 < flags.size -> {
                        addHeader(flags[++i], headers)
                    }
                }
                i++
            }
            return BazelRemoteCacheConfig(
                endpoint = endpoint,
                instanceName = instanceName,
                upload = upload,
                headers = headers,
            )
        }

        private fun parseFlagBool(raw: String, current: Boolean?): Boolean? =
            when (raw.trim().lowercase()) {
                "true", "1", "yes" -> true
                "false", "0", "no" -> false
                else -> current
            }

        private fun addHeader(raw: String, out: MutableMap<String, String>) {
            val sep = raw.indexOf('=')
            if (sep <= 0) return
            val key = raw.substring(0, sep).trim()
            val value = raw.substring(sep + 1).trim()
            if (key.isNotEmpty()) {
                out[key] = value
            }
        }
    }
}
