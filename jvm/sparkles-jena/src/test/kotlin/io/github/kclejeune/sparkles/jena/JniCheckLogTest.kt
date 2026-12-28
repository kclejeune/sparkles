package io.github.kclejeune.sparkles.jena

import java.io.File
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.io.TempDir

/** The reports are as HotSpot 17 writes them, with shorter stacks. */
class JniCheckLogTest {
    private val ffi = "io.github.kclejeune.sparkles.jena.internal.ffi"
    private val unchecked =
        "WARNING in native method: JNI call made without checking exceptions when required to from CallVoidMethod"
    private val jna = "\tat $ffi.UniffiLib.ffi_sparkles_ffi_rustbuffer_free(Native Method)\n" +
        "\tat $ffi.RustBuffer\$Companion.free(sparkles_ffi.kt:78)"
    private val sparkles = "\tat $ffi.SparklesJni.contains(Native Method)\n" +
        "\tat $ffi.UniffiLib.notTheInnermostFrame(Native Method)"

    private fun read(vararg log: String) = JniCheckLog.read(log.joinToString("\n").lineSequence())

    private fun assertFinding(vararg log: String) {
        val result = read(*log)
        assertEquals(1, result.found, log.joinToString("\n"))
        assertEquals(0, result.expected)
    }

    @Test
    fun `the same warning is expected of JNA and a finding of Sparkles`() {
        val fromJna = read(unchecked, jna)
        assertEquals(1, fromJna.expected)
        assertEquals(0, fromJna.found)
        assertFinding(unchecked, sparkles)
        val both = read(unchecked, jna, unchecked, sparkles, unchecked, jna)
        assertEquals(2, both.expected)
        assertEquals(1, both.found)
        assertTrue(both.findings.single().frames.first().contains("SparklesJni.contains"))
    }

    @Test
    fun `a warning without a stack or in another native method is a finding`() {
        assertFinding(unchecked)
        assertFinding(unchecked, "\tat java.lang.Object.wait(java.base@17.0.20/Native Method)")
        // Java code of JNA, or a class whose name only starts like UniFFI's
        assertFinding(unchecked, "\tat com.sun.jna.Native.invoke(Native.java:12)")
        assertFinding(unchecked, "\tat $ffi.UniffiLibrary.call(Native Method)")
        assertFinding(unchecked, "\tat com.sun.jnatest.Native.call(Native Method)")
    }

    @Test
    fun `JNA's natives may only make unchecked calls`() {
        for (message in listOf(
            "WARNING in native method: JNI call made with exception pending",
            "WARNING: JNI local refs: 66, exceeds capacity: 65",
            "FATAL ERROR in native method: Bad global or local ref passed to JNI",
            "$unchecked and more",
        )) {
            assertFinding(message, jna)
        }
    }

    @Test
    fun `a call inside a critical region is a finding wherever it comes from`() {
        val critical = "Warning: Calling other JNI functions in the scope of " +
            "Get/ReleasePrimitiveArrayCritical or Get/ReleaseStringCritical"
        assertFinding(critical)
        // its own line does not take the stack of the next report, nor hide it
        val result = read(critical, unchecked, jna)
        assertEquals(1, result.found)
        assertEquals(1, result.expected)
        assertEquals(critical, result.findings.single().message)
    }

    @Test
    fun `the libraries that JNA and Sparkles load are told apart`() {
        val load = "\tat jdk.internal.loader.NativeLibraries.load(java.base@17.0.20/Native Method)\n" +
            "\tat java.lang.System.load(java.base@17.0.20/System.java:1970)\n"
        val byJna = read(unchecked, load + "\tat com.sun.jna.Native.loadNativeDispatchLibraryFromClasspath(Native.java:1112)")
        assertEquals(1, byJna.expected)
        assertFinding(unchecked, load + "\tat io.github.kclejeune.sparkles.jena.internal.NativeLoader.load(NativeLoader.kt:55)")
        assertFinding(unchecked, load.trimEnd())
    }

    @Test
    fun `the reports of threads that write at the same time are put together`() {
        val (jnaTop, jnaNext) = jna.lines()
        val (ownTop, ownNext) = sparkles.lines()
        val result = read(
            "<writer thread='1'/>", unchecked,
            "<writer thread='2'/>", unchecked, jnaTop, "\t- locked <0x000000071a2b3c48> ",
            "<writer thread='1'/>", ownTop,
            "<writer thread='2'/>", "(a java.lang.Object)", jnaNext,
            "<writer thread='1'/>", ownNext,
        )
        assertEquals(1, result.expected)
        assertEquals(1, result.found)
        assertEquals(2, result.findings.single().frames.size)
    }

    @Test
    fun `other output is no report and the findings are bounded`() {
        assertEquals(0, read("<dependency_failed type='leaf_type'/>", jna, "a line").run { found + expected })
        val many = JniCheckLog.read(generateSequence { unchecked }.take(1000))
        assertEquals(1000, many.found)
        assertEquals(JniCheckLog.MAX_FINDINGS, many.findings.size)
        val deep = JniCheckLog.read(sequenceOf(unchecked) + generateSequence { sparkles.lines()[0] }.take(5000))
        assertTrue(deep.findings.single().toString().length < 10_000)
    }

    @Test
    fun `the tail of a log is bounded`(@TempDir dir: File) {
        val log = dir.resolve("vm.log").apply { writeText("a".repeat(100) + "end") }
        assertEquals("aend", JniCheckLog.tail(log, 4))
        assertEquals(103, JniCheckLog.tail(log).length)
        assertFalse(JniCheckLog.tail(log, 3).contains('a'))
    }
}
