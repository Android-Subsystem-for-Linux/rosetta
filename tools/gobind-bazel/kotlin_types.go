package main

import (
	"fmt"
	"go/types"
	"strings"
	"unicode"
	"unicode/utf8"

	"golang.org/x/mobile/bind"
)

func (g *kotlinAsyncGen) isSupportedType(t types.Type) bool {
	switch u := types.Unalias(t).(type) {
	case *types.Basic:
		switch u.Kind() {
		case types.Bool, types.Int, types.Int8, types.Int16, types.Int32, types.Int64,
			types.Uint8, types.Float32, types.Float64, types.String:
			return true
		}
		return false
	case *types.Slice:
		return isByteSlice(u)
	case *types.Pointer:
		named, ok := types.Unalias(u.Elem()).(*types.Named)
		if !ok || !g.boundPkgs[named.Obj().Pkg()] {
			return false
		}
		_, isStruct := named.Underlying().(*types.Struct)
		return isStruct
	case *types.Named:
		if !g.boundPkgs[u.Obj().Pkg()] {
			return false
		}
		switch u.Underlying().(type) {
		case *types.Interface, *types.Struct:
			return true
		}
		return false
	default:
		return false
	}
}

func (g *kotlinAsyncGen) kotlinType(t types.Type, curJavaPkg string) string {
	switch u := types.Unalias(t).(type) {
	case *types.Basic:
		switch u.Kind() {
		case types.Bool:
			return "Boolean"
		case types.Int, types.Int64:
			return "Long"
		case types.Int8, types.Uint8:
			return "Byte"
		case types.Int16:
			return "Short"
		case types.Int32:
			return "Int"
		case types.Float32:
			return "Float"
		case types.Float64:
			return "Double"
		case types.String:
			return "String"
		}
	case *types.Slice:
		if isByteSlice(u) {
			return "ByteArray"
		}
	case *types.Pointer:
		if named, ok := types.Unalias(u.Elem()).(*types.Named); ok {
			return g.namedType(named, curJavaPkg)
		}
	case *types.Named:
		return g.namedType(u, curJavaPkg)
	}
	panic(fmt.Sprintf("unsupported gobind type: %s", t))
}

func (g *kotlinAsyncGen) kotlinOverrideParamType(t types.Type, curJavaPkg string) string {
	kt := g.kotlinType(t, curJavaPkg)
	if isKotlinPrimitive(t) {
		return kt
	}
	return kt + "?"
}

func (g *kotlinAsyncGen) namedType(named *types.Named, curJavaPkg string) string {
	pkg := named.Obj().Pkg()
	name := g.localTypeName(pkg, named.Obj().Name())
	targetPkg := bind.JavaPkgName(g.javaPkg, pkg)
	if targetPkg == curJavaPkg {
		return name
	}
	return targetPkg + "." + name
}

func (g *kotlinAsyncGen) localTypeName(pkg *types.Package, name string) string {
	if name == bind.JavaClassName(pkg) {
		return name + "_"
	}
	return name
}

func isByteSlice(t types.Type) bool {
	sl, ok := types.Unalias(t).(*types.Slice)
	return ok && isBasicKind(sl.Elem(), types.Uint8)
}

func isBasicKind(t types.Type, kind types.BasicKind) bool {
	b, ok := types.Unalias(t).(*types.Basic)
	return ok && b.Kind() == kind
}

func isKotlinPrimitive(t types.Type) bool {
	b, ok := types.Unalias(t).(*types.Basic)
	if !ok {
		return false
	}
	switch b.Kind() {
	case types.Bool, types.Int, types.Int8, types.Int16, types.Int32, types.Int64,
		types.Uint8, types.Float32, types.Float64:
		return true
	}
	return false
}

func isErrorType(t types.Type) bool {
	return types.Identical(t, types.Universe.Lookup("error").Type())
}

func paramNameFor(name string, pos int) string {
	if name == "" || name[0] == '_' {
		return fmt.Sprintf("p%d", pos)
	}
	return javaNameSanitize(name)
}

// lowerFirst mirrors golang.org/x/mobile/bind.lowerFirst so generated Kotlin
// bridges match gobind's Java method names exactly (e.g. ID -> id, OpenAssetFD -> openAssetFD).
func lowerFirst(s string) string {
	if s == "" {
		return ""
	}
	var conv []rune
	for len(s) > 0 {
		r, n := utf8.DecodeRuneInString(s)
		if !unicode.IsUpper(r) {
			if l := len(conv); l > 1 {
				conv[l-1] = unicode.ToUpper(conv[l-1])
			}
			return string(conv) + s
		}
		conv = append(conv, unicode.ToLower(r))
		s = s[n:]
	}
	return string(conv)
}

var javaReserved = map[string]bool{
	"abstract": true, "assert": true, "boolean": true, "break": true, "byte": true,
	"case": true, "catch": true, "char": true, "class": true, "const": true,
	"continue": true, "default": true, "do": true, "double": true, "else": true,
	"enum": true, "extends": true, "final": true, "finally": true, "float": true,
	"for": true, "goto": true, "if": true, "implements": true, "import": true,
	"instanceof": true, "int": true, "interface": true, "long": true, "native": true,
	"new": true, "package": true, "private": true, "protected": true, "public": true,
	"return": true, "short": true, "static": true, "strictfp": true, "super": true,
	"switch": true, "synchronized": true, "this": true, "throw": true, "throws": true,
	"transient": true, "try": true, "void": true, "volatile": true, "while": true,
	"false": true, "null": true, "true": true,
}

func javaNameSanitize(s string) string {
	if javaReserved[s] {
		return s + "_"
	}
	return strings.NewReplacer("-", "_", ".", "_").Replace(s)
}

var kotlinHardKeywords = map[string]bool{
	"as": true, "break": true, "class": true, "continue": true, "do": true,
	"else": true, "false": true, "for": true, "fun": true, "if": true,
	"in": true, "interface": true, "is": true, "null": true, "object": true,
	"package": true, "return": true, "super": true, "this": true, "throw": true,
	"true": true, "try": true, "typealias": true, "typeof": true, "val": true,
	"var": true, "when": true, "while": true,
}

func kotlinIdent(s string) string {
	if kotlinHardKeywords[s] {
		return "`" + s + "`"
	}
	return s
}

const goAsyncTemplate = `// Code generated by gobind-bazel. DO NOT EDIT.
package %s

import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CancellableContinuation
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException

/** Exception thrown when an asynchronous Go call rejects with a non-cancellation error. */
class GoException(message: String, cause: Throwable? = null) : Exception(message, cause)

internal class GobindCallback<T>(
    private val continuation: CancellableContinuation<T>,
) {
    private val done = AtomicBoolean(false)

    fun resolve(value: T) {
        if (done.compareAndSet(false, true)) {
            continuation.resume(value)
        }
    }

    fun reject(message: String?, canceled: Boolean) {
        if (done.compareAndSet(false, true)) {
            val error = if (canceled) {
                CancellationException(message ?: "Go call canceled")
            } else {
                GoException(message ?: "Go call failed")
            }
            continuation.resumeWithException(error)
        }
    }
}

internal suspend fun <T, H : Any> awaitGobind(
    cancelHandle: (H) -> Unit,
    start: (GobindCallback<T>) -> H?,
): T = suspendCancellableCoroutine { continuation ->
    val callback = GobindCallback(continuation)
    val cancelled = AtomicBoolean(false)
    val handleRef = AtomicReference<H?>(null)

    continuation.invokeOnCancellation {
        cancelled.set(true)
        handleRef.getAndSet(null)?.let { handle ->
            try {
                cancelHandle(handle)
            } catch (_: Throwable) {
            }
        }
    }

    val handle = try {
        start(callback)
    } catch (error: Throwable) {
        if (error is CancellationException) {
            callback.reject(error.message, canceled = true)
        } else {
            callback.reject(error.message ?: error.toString(), canceled = false)
        }
        return@suspendCancellableCoroutine
    }

    if (handle != null) {
        handleRef.set(handle)
        if (cancelled.get()) {
            handleRef.getAndSet(null)?.let { claimed ->
                try {
                    cancelHandle(claimed)
                } catch (_: Throwable) {
                }
            }
        }
    }
}

internal fun <T, H> launchGobindProxy(
    scope: CoroutineScope,
    createCancelHandle: (onCancel: () -> Unit) -> H,
    onResolve: (T) -> Unit,
    onReject: (message: String?, canceled: Boolean) -> Unit,
    block: suspend () -> T,
): H {
    val completed = AtomicBoolean(false)
    val jobRef = AtomicReference<Job?>(null)
    val job = scope.launch(start = CoroutineStart.UNDISPATCHED) {
        try {
            val result = block()
            if (completed.compareAndSet(false, true)) {
                onResolve(result)
            }
        } catch (cancel: CancellationException) {
            if (completed.compareAndSet(false, true)) {
                onReject(cancel.message ?: "Kotlin coroutine canceled", true)
            }
            throw cancel
        } catch (error: Throwable) {
            if (completed.compareAndSet(false, true)) {
                onReject(error.message ?: error.toString(), false)
            }
        }
    }
    if (!job.isCompleted) {
        jobRef.set(job)
        job.invokeOnCompletion { cause ->
            jobRef.set(null)
            if (completed.compareAndSet(false, true)) {
                val canceled = cause == null || cause is CancellationException
                onReject(cause?.message ?: "Kotlin coroutine canceled", canceled)
            }
        }
    } else if (completed.compareAndSet(false, true)) {
        onReject("Kotlin coroutine canceled", true)
    }
    return createCancelHandle {
        jobRef.getAndSet(null)?.cancel()
    }
}
`
