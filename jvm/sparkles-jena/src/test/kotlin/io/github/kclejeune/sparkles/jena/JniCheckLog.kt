package io.github.kclejeune.sparkles.jena

import java.io.File
import kotlin.system.exitProcess

/**
 * Reads what the JVM writes under `-Xcheck:jni` and `-XX:+LogVMOutput`, and tells the reports
 * about JNA from all others.
 *
 * JNA calls Java methods without looking for an exception afterwards, so nearly every UniFFI
 * call is reported. Such a report is expected only if its innermost Java frame is a native
 * method that JNA implements. Every other report is a finding, as is a report without a
 * stack. The JVM prints none for a JNI call inside a critical region.
 */
internal object JniCheckLog {
    /** One report: its first line and the Java frames below it, innermost first. */
    class Report(val message: String, val frames: List<String>) {
        override fun toString() = (listOf(message) + frames.map { "\tat $it" }).joinToString("\n")
    }

    /** [findings] holds the first [MAX_FINDINGS] of [found]. */
    class Result(val expected: Int, val found: Int, val findings: List<Report>)

    const val MAX_FINDINGS = 20
    private const val MAX_FRAMES = 40
    private const val MAX_LINE = 500

    private val HEADER = Regex("^\\s*(warning|fatal error)\\b", RegexOption.IGNORE_CASE)
    private val WRITER = Regex("^<writer thread='(\\d+)'/>$")
    private val UNCHECKED_CALL = Regex(
        "^WARNING in native method: JNI call made without checking exceptions " +
            "when required to from Call\\w*Method$",
    )
    private const val FRAME = "\tat "

    // JNA registers the native methods of UniFFI's class (`Native.register`), and its stub
    // makes the JNI calls below them. The hand-written calls are methods of SparklesJni.
    private val JNA_NATIVE = Regex(
        "^(com\\.sun\\.jna\\.[\\w.$]+|io\\.github\\.kclejeune\\.sparkles\\.jena\\.internal\\.ffi\\.UniffiLib\\.\\w+)" +
            "\\(Native Method\\)$",
    )
    private val LOAD_NATIVE = Regex("^jdk\\.internal\\.loader\\.NativeLibraries\\.load\\(.*Native Method\\)$")
    private val JDK = Regex("^(java|jdk)\\.")
    private const val JNA_LOADER = "com.sun.jna.Native.loadNativeDispatchLibrary"

    fun isFromJna(report: Report): Boolean {
        val innermost = report.frames.firstOrNull() ?: return false
        if (!UNCHECKED_CALL.matches(report.message)) return false
        if (JNA_NATIVE.matches(innermost)) return true
        // the initializer of JNA's own library, which JNA has the JDK load
        return LOAD_NATIVE.matches(innermost) &&
            report.frames.firstOrNull { !JDK.containsMatchIn(it) }?.startsWith(JNA_LOADER) == true
    }

    fun read(lines: Sequence<String>): Result {
        class Open(val message: String, val frames: MutableList<String> = mutableListOf())

        // The threads write at the same time. The JVM names the thread before the first line
        // that follows a line of another one, and writes messages and frames as whole lines.
        val open = HashMap<String, Open>()
        var thread = ""
        var expected = 0
        var found = 0
        val findings = mutableListOf<Report>()
        fun close(o: Open) {
            val report = Report(o.message, o.frames)
            if (isFromJna(report)) {
                expected++
            } else {
                found++
                if (findings.size < MAX_FINDINGS) findings += report
            }
        }
        for (line in lines) {
            val writer = if (line.startsWith("<writer")) WRITER.find(line) else null
            when {
                writer != null -> thread = writer.groupValues[1]
                line.startsWith(FRAME) -> open[thread]?.frames?.let {
                    if (it.size < MAX_FRAMES) it += line.removePrefix(FRAME).take(MAX_LINE)
                }
                HEADER.containsMatchIn(line) -> {
                    open.put(thread, Open(line.take(MAX_LINE)))?.let(::close)
                }
            }
        }
        open.values.forEach(::close)
        return Result(expected, found, findings)
    }

    /** The end of [log], at most [bytes] long. */
    fun tail(log: File, bytes: Int = 16 shl 10): String = log.inputStream().use {
        it.skipNBytes(maxOf(0, log.length() - bytes))
        it.readNBytes(bytes).decodeToString()
    }
}

/**
 * `LOG REPORT [--tail]`: writes the findings in LOG to REPORT and exits with 1 if there are
 * any. With `--tail`, after a failed run, REPORT is always written and ends with the last
 * lines of LOG.
 */
fun main(args: Array<String>) {
    val log = File(args[0])
    val report = File(args[1])
    val tail = args.getOrNull(2) == "--tail"
    val result = log.useLines(Charsets.UTF_8) { JniCheckLog.read(it) }
    val summary = "-Xcheck:jni: ${result.found} reports that are not JNA's, ${result.expected} of JNA"
    if (result.found > 0 || tail) {
        val parts = listOf(summary) + result.findings.map { it.toString() } +
            if (tail) listOf("The end of the JVM's output:\n" + JniCheckLog.tail(log)) else emptyList()
        report.writeText(parts.joinToString("\n\n", postfix = "\n"))
    }
    if (result.found > 0) {
        System.err.println(summary)
        result.findings.take(5).forEach { System.err.println(it.toString().lines().take(12).joinToString("\n")) }
        exitProcess(1)
    }
    println(summary)
}
