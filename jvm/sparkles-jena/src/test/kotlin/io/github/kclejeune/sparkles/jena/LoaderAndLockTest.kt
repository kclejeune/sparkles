package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.internal.NativeLoader
import org.junit.jupiter.api.Assertions.assertArrayEquals
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertNotEquals
import org.junit.jupiter.api.Assertions.assertThrows
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.condition.DisabledOnOs
import org.junit.jupiter.api.condition.EnabledOnOs
import org.junit.jupiter.api.condition.OS
import org.junit.jupiter.api.io.TempDir
import java.io.File
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.StandardOpenOption.WRITE
import java.util.concurrent.TimeUnit

/** Opens a database directory and prints the simple name of what happened (for A3). */
object LockProbe {
    @JvmStatic
    fun main(args: Array<String>) {
        try {
            SparklesDatasets.open(Path.of(args[0])).close()
            println("opened")
        } catch (e: Exception) {
            println(e.javaClass.simpleName)
        }
    }
}

/** Run cleanup in another JVM and check the kernel lock on the first JVM's unloaded DLL. */
object ExtractionProbe {
    @JvmStatic
    fun main(args: Array<String>) {
        val live = Path.of(args[0])
        NativeLoader.createWindowsDirectory(live.parent)
        FileChannel.open(live.resolve(".lock"), WRITE).use { channel ->
            check(channel.tryLock() == null) { "the extracting JVM lost its lock" }
        }
        println("locked")
    }
}

class LoaderAndLockTest {
    @Test
    fun platform_names() {
        assertEquals("linux-x86_64", NativeLoader.platform("Linux", "amd64"))
        assertEquals("linux-aarch64", NativeLoader.platform("Linux", "aarch64"))
        assertEquals("macos-aarch64", NativeLoader.platform("Mac OS X", "aarch64"))
        assertEquals("macos-aarch64", NativeLoader.platform("Darwin", "arm64"))
        assertNull(NativeLoader.platform("Mac OS X", "x86_64"))
        assertNull(NativeLoader.platform("Darwin", "amd64"))
        assertEquals("windows-x86_64", NativeLoader.platform("Windows 11", "amd64"))
        assertNull(NativeLoader.platform("SunOS", "sparcv9"))
        assertNull(NativeLoader.platform("FreeBSD", "amd64"))
        assertEquals("sparkles_ffi.dll", NativeLoader.libraryName("windows-x86_64"))
        assertEquals("libsparkles_ffi.dylib", NativeLoader.libraryName("macos-aarch64"))
        assertEquals("libsparkles_ffi.so", NativeLoader.libraryName("linux-x86_64"))
    }

    private fun sha256(bytes: ByteArray): String =
        java.security.MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }

    @Test
    fun windows_cleanup_preserves_another_live_jvms_unloaded_dll(@TempDir base: Path) {
        val live = NativeLoader.createWindowsDirectory(base)
        try {
            val dll = Files.createFile(live.resolve("sparkles_ffi.dll"))
            // Even a sweep through another spelling of the same base must leave our lock held.
            NativeLoader.cleanStale(base.resolve("."))
            assertEquals("locked", probe(ExtractionProbe::class.java, live))
            assertTrue(Files.isRegularFile(dll), "child removed the DLL before the parent could load it")
        } finally {
            NativeLoader.releaseWindowsDirectory(live)
        }
    }

    private fun extraction(base: Path, suffix: Int, withDll: Boolean = true): Path {
        // A live PID in the name must not prevent reclaiming an unlocked directory.
        val dir = Files.createDirectory(base.resolve("sparkles-ffi-${ProcessHandle.current().pid()}-$suffix"))
        if (withDll) Files.createFile(dir.resolve("sparkles_ffi.dll"))
        return dir
    }

    @Test
    fun windows_cleanup_reclaims_only_unlocked_extractions(@TempDir base: Path) {
        val stale = extraction(base, 1)
        Files.createFile(stale.resolve(".lock"))
        val active = extraction(base, 2)
        val missing = extraction(base, 3)
        val invalid = extraction(base, 4)
        Files.createDirectory(invalid.resolve(".lock"))
        val invalidDll = extraction(base, 5, withDll = false)
        Files.createFile(invalidDll.resolve(".lock"))
        Files.createDirectory(invalidDll.resolve("sparkles_ffi.dll"))

        FileChannel.open(Files.createFile(active.resolve(".lock")), WRITE).use { channel ->
            channel.lock().use {
                NativeLoader.cleanStale(base)
                for (dir in listOf(active, missing, invalid)) {
                    assertTrue(Files.isRegularFile(dir.resolve("sparkles_ffi.dll")), dir.toString())
                }
            }
        }
        assertTrue(Files.isDirectory(invalidDll.resolve("sparkles_ffi.dll")))
        assertTrue(Files.isRegularFile(invalidDll.resolve(".lock")))
        assertTrue(Files.notExists(stale))
    }

    @Test
    fun windows_cleanup_retries_retired_directories_without_racing_extraction(@TempDir base: Path) {
        val fresh = extraction(base, 1, withDll = false)
        val pending = extraction(base, 2, withDll = false)
        Files.createFile(pending.resolve(".pending"))
        val stale = extraction(base, 3)
        // Another sweeper has opened the marker but has not tried to lock it yet.
        FileChannel.open(Files.createFile(stale.resolve(".lock")), WRITE).use {
            NativeLoader.cleanStale(base)
        }

        // Reproduce both interrupted cleanup states even when unlink is immediate.
        val empty = Files.createDirectory(base.resolve("sparkles-ffi-1-4.stale"))
        val marked = Files.createDirectory(base.resolve("sparkles-ffi-1-5.stale"))
        Files.createFile(marked.resolve(".lock"))
        NativeLoader.cleanStale(base)

        assertTrue(Files.isDirectory(fresh))
        assertTrue(Files.isRegularFile(pending.resolve(".pending")))
        assertTrue(Files.notExists(stale))
        assertTrue(Files.notExists(stale.resolveSibling("${stale.fileName}.stale")))
        assertTrue(Files.notExists(empty))
        assertTrue(Files.notExists(marked))
    }

    @Test
    fun windows_cleanup_keeps_the_marker_until_the_directory_is_retired(@TempDir base: Path) {
        val stale = extraction(base, 1)
        val marker = Files.createFile(stale.resolve(".lock"))
        // Block the rename on every platform. Cleanup must leave a retryable marker.
        val occupied = Files.createDirectory(stale.resolveSibling("${stale.fileName}.stale"))
        val other = Files.createFile(occupied.resolve("unrelated"))
        NativeLoader.cleanStale(base)
        assertTrue(Files.isRegularFile(marker))
        assertTrue(Files.isRegularFile(other))

        Files.delete(other)
        Files.delete(occupied)
        NativeLoader.cleanStale(base)
        assertTrue(Files.notExists(stale))
        assertTrue(Files.notExists(occupied))
    }

    @Test
    @DisabledOnOs(OS.WINDOWS)
    fun windows_cleanup_skips_linked_directories_locks_and_libraries(@TempDir base: Path) {
        val outside = Files.createDirectory(base.resolve("outside"))
        val dll = Files.createFile(outside.resolve("sparkles_ffi.dll"))
        val lock = Files.createFile(outside.resolve(".lock"))
        Files.createSymbolicLink(base.resolve("sparkles-ffi-1-1"), outside)
        val linkedLock = extraction(base, 2)
        Files.createSymbolicLink(linkedLock.resolve(".lock"), lock)
        val linkedDll = extraction(base, 3, withDll = false)
        Files.createFile(linkedDll.resolve(".lock"))
        Files.createSymbolicLink(linkedDll.resolve("sparkles_ffi.dll"), dll)

        NativeLoader.cleanStale(base)
        assertTrue(Files.isRegularFile(dll))
        assertTrue(Files.isRegularFile(lock))
        assertTrue(Files.isRegularFile(linkedLock.resolve("sparkles_ffi.dll")))
        assertTrue(Files.isSymbolicLink(linkedDll.resolve("sparkles_ffi.dll")))
        assertTrue(Files.isRegularFile(linkedDll.resolve(".lock")))
    }

    @Test
    @EnabledOnOs(OS.WINDOWS)
    fun windows_cleanup_skips_directory_junctions(@TempDir base: Path) {
        val outside = Files.createDirectory(base.resolve("outside"))
        val dll = Files.createFile(outside.resolve("sparkles_ffi.dll"))
        val lock = Files.createFile(outside.resolve(".lock"))
        val junction = base.resolve("sparkles-ffi-1-1")
        val mklink = ProcessBuilder("cmd.exe", "/d", "/c", "mklink", "/J", "sparkles-ffi-1-1", "outside")
            .directory(base.toFile()).redirectErrorStream(true).start()
        assertEquals(0, mklink.waitFor(), mklink.inputStream.bufferedReader().readText())
        try {
            NativeLoader.cleanStale(base)
            assertTrue(Files.isRegularFile(dll))
            assertTrue(Files.isRegularFile(lock))
        } finally {
            Files.deleteIfExists(junction)
        }
    }

    @Test
    fun extraction_uses_a_fresh_private_directory_and_checks_the_written_bytes(@TempDir base: Path) {
        val bytes = "not really a library".toByteArray()
        val expected = sha256(bytes)
        // A directory planted at a predictable name is never reused.
        val planted = java.nio.file.Files.createDirectories(base.resolve("sparkles-native-planted"))
        java.nio.file.Files.write(planted.resolve("libsparkles_ffi.so"), "evil".toByteArray())

        val first = NativeLoader.extractTo(base, "libsparkles_ffi.so", bytes.inputStream(), expected)
        val second = NativeLoader.extractTo(base, "libsparkles_ffi.so", bytes.inputStream(), expected)
        assertNotEquals(first.parent, second.parent)
        assertNotEquals(planted, first.parent)
        assertArrayEquals(bytes, java.nio.file.Files.readAllBytes(first))
        if (java.nio.file.Files.getFileStore(base).supportsFileAttributeView("posix")) {
            val perms = java.nio.file.attribute.PosixFilePermissions.toString(java.nio.file.Files.getPosixFilePermissions(first.parent))
            assertEquals("rwx------", perms)
            val filePerms = java.nio.file.attribute.PosixFilePermissions.toString(java.nio.file.Files.getPosixFilePermissions(first))
            assertEquals("rwx------", filePerms)
        }

        val before = java.nio.file.Files.list(base).use { it.count() }
        assertThrows(UnsatisfiedLinkError::class.java) {
            NativeLoader.extractTo(base, "libsparkles_ffi.so", "tampered".toByteArray().inputStream(), expected)
        }
        assertEquals(before, java.nio.file.Files.list(base).use { it.count() })
        // These test copies will never be loaded. Let JUnit remove the temporary directory.
        NativeLoader.releaseWindowsDirectory(first.parent)
        NativeLoader.releaseWindowsDirectory(second.parent)
    }

    private fun probe(main: Class<*>, dir: Path): String {
        val java = File(System.getProperty("java.home"), "bin/java").path
        // A failed native load can print the entire classpath and fill a pipe before waitFor returns.
        val log = Files.createTempFile("sparkles-probe-", ".log").toFile().apply { deleteOnExit() }
        val p = ProcessBuilder(
            java,
            "-cp",
            System.getProperty("java.class.path"),
            "-Dorg.slf4j.simpleLogger.defaultLogLevel=error",
            main.name,
            dir.toString(),
        ).redirectErrorStream(true).redirectOutput(log).start()
        try {
            assertTrue(p.waitFor(120, TimeUnit.SECONDS))
            val output = log.readText().trim()
            assertEquals(0, p.exitValue(), output)
            return output.lineSequence().last()
        } finally {
            if (p.isAlive) p.destroyForcibly()
            assertTrue(p.waitFor(10, TimeUnit.SECONDS))
        }
    }

    /** A3: a directory open in one JVM is locked against another. */
    @Test
    fun a3_a_second_jvm_cannot_open_the_directory(@TempDir dir: Path) {
        val db = dir.resolve("db")
        SparklesDatasets.open(db).use {
            assertEquals(SparklesDatasetLockedException::class.java.simpleName, probe(LockProbe::class.java, db))
        }
        assertEquals("opened", probe(LockProbe::class.java, db))
    }
}
