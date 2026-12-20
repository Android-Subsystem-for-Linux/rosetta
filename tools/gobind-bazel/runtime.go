package main

import (
	"archive/zip"
	"bytes"
	"fmt"
	"go/token"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"golang.org/x/mobile/bind"
)

const (
	seqContextImportAnchor = "import android.content.Context;\n\n"
	seqStaticInitAnchor    = "\tstatic {\n\t\tSystem.loadLibrary(\"gojni\");\n\t\tinit();\n\t\tUniverse.touch();\n\t}"
	seqSetContextAnchor    = "\t// setContext sets the context in the go-library to be used in RunOnJvm.\n\tpublic static void setContext(Context context) {\n\t\tsetContext((java.lang.Object)context);\n\t}\n\n"
	seqTouchAnchor         = "\t// Empty method to run class initializer\n\tpublic static void touch() {}"
	seqNativeContextAnchor = "\t// ctx is an android.context.Context.\n\tstatic native void setContext(java.lang.Object ctx);\n\n"

	facadeTouchAnchor = "Seq.touch(); // for loading the native library"
)

const seqLoadReplacement = `	private static volatile String loadedLibrary;
	private static volatile Thread loadingThread;

	public static synchronized void load(String libraryName) {
		if (libraryName == null || libraryName.isEmpty()) {
			throw new IllegalArgumentException("libraryName must not be empty");
		}
		if (loadedLibrary != null) {
			if (!loadedLibrary.equals(libraryName)) {
				throw new IllegalStateException(
					"Go runtime already loaded library " + loadedLibrary
					+ ", cannot also load " + libraryName);
			}
			return;
		}
		loadingThread = Thread.currentThread();
		try {
			System.loadLibrary(libraryName);
			init();
			Universe.touch();
			loadedLibrary = libraryName;
		} finally {
			loadingThread = null;
		}
	}`

const seqTouchReplacement = `	public static void touch() {
		if (loadedLibrary == null && loadingThread != Thread.currentThread()) {
			throw new IllegalStateException(
				"Seq.load(libraryName) must be called before touching Go bindings");
		}
	}`

func emitRuntimeOnly(seqJavaPath, srcjarPath, proguardPath string) error {
	rawSeq, err := os.ReadFile(seqJavaPath)
	if err != nil {
		return fmt.Errorf("read %s: %w", seqJavaPath, err)
	}
	rewrittenSeq, err := rewriteSeqJava(string(rawSeq))
	if err != nil {
		return fmt.Errorf("rewrite %s: %w", seqJavaPath, err)
	}

	entries := map[string][]byte{
		"go/GoAsync.kt": []byte(renderGoAsyncRuntime()),
		"go/Seq.java":   []byte(rewrittenSeq),
	}

	var buf bytes.Buffer
	g := &bind.JavaGen{
		Generator: &bind.Generator{
			Printer: &bind.Printer{Buf: &buf, IndentEach: []byte("\t")},
			Fset:    token.NewFileSet(),
		},
	}
	g.Init(nil)
	if err := g.GenJava(); err != nil {
		return fmt.Errorf("GenJava universe: %w", err)
	}
	entries["go/Universe.java"] = append([]byte(nil), buf.Bytes()...)
	for i, name := range g.ClassNames() {
		buf.Reset()
		if err := g.GenClass(i); err != nil {
			return fmt.Errorf("GenClass universe.%s: %w", name, err)
		}
		entries["go/"+name+".java"] = append([]byte(nil), buf.Bytes()...)
	}

	if err := writeDeterministicSrcjar(srcjarPath, entries); err != nil {
		return err
	}
	return writeBytes(proguardPath, []byte("-keep class go.** { *; }\n"))
}

func rewriteSeqJava(src string) (string, error) {
	replacements := []struct {
		label       string
		anchor      string
		replacement string
	}{
		{"android.content.Context import", seqContextImportAnchor, ""},
		{"Seq static initializer", seqStaticInitAnchor, seqLoadReplacement},
		{"Seq.setContext(Context)", seqSetContextAnchor, ""},
		{"Seq.touch()", seqTouchAnchor, seqTouchReplacement},
		{"native Seq.setContext(Object)", seqNativeContextAnchor, ""},
	}
	out := src
	for _, r := range replacements {
		var err error
		out, err = replaceExactOnce(out, r.anchor, r.replacement, r.label)
		if err != nil {
			return "", err
		}
	}
	for _, forbidden := range []string{"gojni", "setContext", "android.content.Context"} {
		if strings.Contains(out, forbidden) {
			return "", fmt.Errorf("rewritten Seq.java still contains forbidden token %q", forbidden)
		}
	}
	return out, nil
}

func rewriteFacadeJava(src, libName string) (string, error) {
	if libName == "" || strings.ContainsAny(libName, "\"\\\n\r") {
		return "", fmt.Errorf("invalid library name %q", libName)
	}
	return replaceExactOnce(
		src,
		facadeTouchAnchor,
		fmt.Sprintf("Seq.load(%q);", libName),
		"facade Seq.touch()",
	)
}

func replaceExactOnce(src, anchor, replacement, label string) (string, error) {
	count := strings.Count(src, anchor)
	if count != 1 {
		return "", fmt.Errorf("expected exactly 1 occurrence of %s anchor, found %d", label, count)
	}
	return strings.Replace(src, anchor, replacement, 1), nil
}

func writeDeterministicSrcjar(dst string, entries map[string][]byte) error {
	if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
		return err
	}
	f, err := os.Create(dst)
	if err != nil {
		return err
	}
	zw := zip.NewWriter(f)

	names := make([]string, 0, len(entries))
	for name := range entries {
		names = append(names, name)
	}
	slices.Sort(names)

	for _, name := range names {
		hdr := &zip.FileHeader{
			Name:     name,
			Method:   zip.Deflate,
			Modified: time.Time{},
		}
		hdr.SetMode(0o644)
		w, err := zw.CreateHeader(hdr)
		if err != nil {
			_ = zw.Close()
			_ = f.Close()
			return fmt.Errorf("zip create %s: %w", name, err)
		}
		if _, err := w.Write(entries[name]); err != nil {
			_ = zw.Close()
			_ = f.Close()
			return fmt.Errorf("zip write %s: %w", name, err)
		}
	}
	if err := zw.Close(); err != nil {
		_ = f.Close()
		return err
	}
	return f.Close()
}

func renderGoAsyncRuntime() string {
	return goAsyncRuntimeSource
}

const goAsyncRuntimeSource = `// Code generated by gobind-bazel. DO NOT EDIT.
package go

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

class GobindCallback<T>(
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

suspend fun <T, H : Any> awaitGobind(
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

fun <T, H> launchGobindProxy(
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
