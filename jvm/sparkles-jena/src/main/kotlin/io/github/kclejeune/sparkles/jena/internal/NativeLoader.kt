package io.github.kclejeune.sparkles.jena.internal

import io.github.kclejeune.sparkles.jena.internal.ffi.SparklesJni
import io.github.kclejeune.sparkles.jena.internal.ffi.ffiVersion
import io.github.kclejeune.sparkles.jena.internal.ffi.jniAbiVersion
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.nio.channels.Channels
import java.nio.channels.FileChannel
import java.nio.channels.FileLock
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.Path
import java.nio.file.StandardCopyOption.ATOMIC_MOVE
import java.nio.file.StandardOpenOption
import java.nio.file.attribute.BasicFileAttributes
import java.nio.file.attribute.PosixFileAttributeView
import java.nio.file.attribute.PosixFilePermissions
import java.security.DigestInputStream
import java.security.MessageDigest
import java.util.Locale
import java.util.Properties

/**
 * Finds the native library and makes the generated bindings load it (P04 §6.3).
 *
 * The system property `sparkles.native.path` names a library file to use as is.
 * Otherwise the library for this platform is extracted from the jar into a new
 * directory under `sparkles.native.dir` or `java.io.tmpdir` that only the current user
 * can write. Its SHA-256 is checked while it is written. The JVM removes the copy at
 * exit on POSIX systems. On Windows a later extraction removes it after the JVM exits.
 */
internal object NativeLoader {
    /** The UniFFI component's name, the namespace of the generated bindings. */
    private const val COMPONENT = "sparkles_ffi"
    private const val RESOURCE_ROOT = "io/github/kclejeune/sparkles/native"

    /** The library's version, from the jar. */
    val version: String by lazy {
        val p = Properties()
        NativeLoader::class.java.getResourceAsStream("/io/github/kclejeune/sparkles/jena/sparkles-jena.properties")
            ?.use { p.load(it) }
        p.getProperty("version", "0.0.0")
    }

    @Volatile
    private var loaded = false

    @Synchronized
    fun load() {
        if (loaded) return
        val path = System.getProperty("sparkles.native.path")?.takeIf { it.isNotBlank() }?.let { File(it) }
            ?: extract()
        if (!path.isFile) {
            throw UnsatisfiedLinkError("sparkles.native.path names $path, which is not a file")
        }
        System.setProperty("uniffi.component.$COMPONENT.libraryOverride", path.absolutePath)
        val v = try {
            ffiVersion()
        } catch (e: UnsatisfiedLinkError) {
            throw UnsatisfiedLinkError("cannot load the Sparkles native library $path: ${e.message}")
        }
        if (v.encodingVersion.toInt() != ENCODING_VERSION || v.crateVersion != version) {
            throw UnsatisfiedLinkError(
                "the Sparkles native library $path is version ${v.crateVersion} (encoding " +
                    "${v.encodingVersion}), and this jar is version $version (encoding $ENCODING_VERSION)",
            )
        }
        // The hand-written JNI calls load the same library file, unless sparkles.jni=false.
        SparklesJni.checkAbi(jniAbiVersion())
        jni = SparklesJni.ENABLED
        loaded = true
    }

    /** Whether the hottest reads go through the hand-written JNI calls (SparklesJni). */
    @Volatile
    var jni = false
        private set

    /** The platform directory for an `os.name` and `os.arch`, or `null` when none is built. */
    fun platform(osName: String, osArch: String): String? {
        val os = osName.lowercase(Locale.ROOT)
        val arch = when (osArch.lowercase(Locale.ROOT)) {
            "amd64", "x86_64", "x86-64" -> "x86_64"
            "aarch64", "arm64" -> "aarch64"
            else -> return null
        }
        val name = when {
            os.startsWith("linux") -> "linux"
            (os.startsWith("mac") || os.startsWith("darwin")) && arch == "aarch64" -> "macos"
            os.startsWith("windows") -> "windows"
            else -> return null
        }
        return "$name-$arch"
    }

    fun libraryName(platform: String): String = when {
        platform.startsWith("windows") -> WINDOWS_DLL
        platform.startsWith("macos") -> "libsparkles_ffi.dylib"
        else -> "libsparkles_ffi.so"
    }

    /** Whether this Linux uses musl rather than glibc. */
    private fun isMusl(): Boolean {
        val maps = File("/proc/self/maps")
        return try {
            maps.isFile && maps.readLines().any { it.contains("musl") }
        } catch (_: IOException) {
            false
        }
    }

    private fun extract(): File {
        val osName = System.getProperty("os.name")
        val osArch = System.getProperty("os.arch")
        val platform = platform(osName, osArch)
            ?: throw UnsatisfiedLinkError(
                "Sparkles has no native library for $osName on $osArch; build one from " +
                    "crates/sparkles-ffi and name it with the system property sparkles.native.path",
            )
        if (platform.startsWith("linux") && isMusl()) {
            throw UnsatisfiedLinkError(
                "Sparkles ships native libraries for glibc only, and this Linux uses musl; " +
                    "build one from crates/sparkles-ffi and name it with the system property sparkles.native.path",
            )
        }
        val name = libraryName(platform)
        val resource = "$RESOURCE_ROOT/$platform/$name"
        val loader = NativeLoader::class.java.classLoader
        val expected = loader.getResourceAsStream("$resource.sha256")?.use { String(it.readBytes()).trim() }
        val stream = loader.getResourceAsStream(resource)
        if (stream == null || expected == null) {
            stream?.close()
            throw UnsatisfiedLinkError(
                "this jar has no Sparkles native library for $platform ($resource); add the jar " +
                    "for that platform, or name a library with the system property sparkles.native.path",
            )
        }
        val base = System.getProperty("sparkles.native.dir")?.takeIf { it.isNotBlank() }
            ?: System.getProperty("java.io.tmpdir")
        return stream.use { extractTo(Path.of(base), name, it, expected) }.toFile()
    }

    /** Whether the file system supports POSIX permissions (not Windows). */
    private fun isPosix(dir: Path): Boolean =
        Files.getFileStore(dir).supportsFileAttributeView(PosixFileAttributeView::class.java)

    /**
     * Copy `input` into a new directory under `base` that only this user can write, and
     * return the copy. The SHA-256 is computed from the bytes as they are written, and no
     * other user can replace the file afterwards, so the file that is loaded is the file
     * that was checked. The directory is never shared with another JVM or reused, which
     * closes the window a predictable shared path would leave for a local attacker.
     */
    internal fun extractTo(base: Path, name: String, input: InputStream, expected: String): Path {
        Files.createDirectories(base)
        val posix = isPosix(base)
        val dir = if (posix) {
            Files.createTempDirectory(base, EXTRACT_PREFIX, PosixFilePermissions.asFileAttribute(PRIVATE))
        } else {
            createWindowsDirectory(base)
        }
        val target = dir.resolve(name)
        try {
            val md = MessageDigest.getInstance("SHA-256")
            val attrs = if (posix) arrayOf(PosixFilePermissions.asFileAttribute(PRIVATE)) else emptyArray()
            Files.newByteChannel(target, setOf(StandardOpenOption.CREATE_NEW, StandardOpenOption.WRITE), *attrs).use { ch ->
                val out = Channels.newOutputStream(ch)
                DigestInputStream(input, md).copyTo(out, 1 shl 16)
                out.flush()
            }
            if (hex(md.digest()) != expected) {
                throw UnsatisfiedLinkError("the Sparkles native library in the jar does not match its SHA-256")
            }
        } catch (e: Throwable) {
            if (!posix) releaseWindowsDirectory(dir)
            Files.deleteIfExists(target)
            Files.deleteIfExists(dir)
            throw e
        }
        if (posix) {
            dir.toFile().deleteOnExit()
            target.toFile().deleteOnExit()
        }
        return target
    }

    // Keep each successful extraction locked until JVM exit, including the gap before
    // JNA loads the DLL. A FileLock also keeps its channel reachable.
    private val windowsLocks = mutableMapOf<Path, FileLock>()

    @Synchronized
    internal fun createWindowsDirectory(base: Path): Path {
        cleanStale(base)
        // Keep the existing name for older loaders. The PID is not evidence of liveness.
        val dir = Files.createTempDirectory(base, "$WINDOWS_PREFIX${ProcessHandle.current().pid()}-")
        val pending = dir.resolve(".pending")
        try {
            val channel = FileChannel.open(pending, StandardOpenOption.CREATE_NEW, StandardOpenOption.WRITE)
            try {
                val lock = channel.tryLock() ?: throw IOException("cannot lock $pending")
                // Publish only a held lock. A concurrent sweep skips directories without .lock.
                Files.move(pending, dir.resolve(LOCK_FILE), ATOMIC_MOVE)
                windowsLocks[dir] = lock
                return dir
            } catch (e: Throwable) {
                channel.close()
                throw e
            }
        } catch (e: Throwable) {
            Files.deleteIfExists(pending)
            Files.deleteIfExists(dir)
            throw e
        }
    }

    /** Only an extraction that failed before loading may release its lock early. */
    @Synchronized
    internal fun releaseWindowsDirectory(dir: Path) {
        val lock = windowsLocks.remove(dir) ?: return
        lock.channel().close()
        Files.deleteIfExists(dir.resolve(LOCK_FILE))
    }

    private fun attributes(path: Path): BasicFileAttributes =
        Files.readAttributes(path, BasicFileAttributes::class.java, NOFOLLOW_LINKS)

    private fun ordinaryFile(path: Path): Boolean =
        attributes(path).run { isRegularFile && !isSymbolicLink && !isOther }

    private fun removeStale(dir: Path, user: String) {
        // Closing even a second channel can release this process's locks on POSIX.
        val name = dir.fileName.toString()
        if (!WINDOWS_DIRECTORY.matches(name.removeSuffix(RETIRED_SUFFIX))) return
        val retired = name.endsWith(RETIRED_SUFFIX)
        if (windowsLocks.keys.any { it.fileName == dir.fileName }) return
        val attrs = attributes(dir)
        if (!attrs.isDirectory || attrs.isSymbolicLink || attrs.isOther) return
        if (!Files.getOwner(dir, NOFOLLOW_LINKS).name.substringAfterLast('\\').equals(user, ignoreCase = true)) return

        val marker = dir.resolve(LOCK_FILE)
        // An empty extraction may still be waiting to create .pending. Only a directory
        // renamed by a sweeper can be removed without first acquiring its marker.
        if (retired && Files.notExists(marker, NOFOLLOW_LINKS)) {
            Files.delete(dir)
            return
        }
        if (!ordinaryFile(marker)) return
        FileChannel.open(marker, StandardOpenOption.WRITE, NOFOLLOW_LINKS).use { channel ->
            val lock = channel.tryLock() ?: return
            lock.use {
                // Never rename a directory containing unrelated entries.
                val dll = dir.resolve(WINDOWS_DLL)
                var hasDll = false
                Files.newDirectoryStream(dir).use { entries ->
                    for (entry in entries) {
                        if (entry == marker) continue
                        if (retired || entry != dll || !ordinaryFile(entry)) return
                        hasDll = true
                    }
                }
                if (hasDll) Files.delete(dll)
            }
        }
        // Another sweeper may still have .lock open on Windows. If that prevents
        // the rename, the marker stays in place. If it delays deletion, the next
        // sweep can finish removing the retired directory even after .lock is gone.
        val cleanup = if (retired) dir else Files.move(dir, dir.resolveSibling(name + RETIRED_SUFFIX))
        Files.delete(cleanup.resolve(LOCK_FILE))
        Files.delete(cleanup)
    }

    @Synchronized
    internal fun cleanStale(base: Path) {
        val user = System.getProperty("user.name") ?: return
        try {
            Files.newDirectoryStream(base, "$WINDOWS_PREFIX*").use { dirs ->
                for (dir in dirs) {
                    try {
                        removeStale(dir, user)
                    } catch (_: Exception) {
                        // Missing or inaccessible entries and overlapping locks are inconclusive.
                    }
                }
            }
        } catch (_: Exception) {
            // Enumeration is best effort and must not prevent a new extraction.
        }
    }

    private const val EXTRACT_PREFIX = "sparkles-native-"
    private const val WINDOWS_PREFIX = "sparkles-ffi-"
    private const val RETIRED_SUFFIX = ".stale"
    private const val LOCK_FILE = ".lock"
    private const val WINDOWS_DLL = "sparkles_ffi.dll"
    private val WINDOWS_DIRECTORY = Regex("${WINDOWS_PREFIX}[1-9][0-9]*-[0-9]+")
    private val PRIVATE = PosixFilePermissions.fromString("rwx------")

    private fun hex(bytes: ByteArray): String = bytes.joinToString("") { "%02x".format(it) }
}
