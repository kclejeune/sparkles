package io.github.kclejeune.sparkles.jena.internal

import io.github.kclejeune.sparkles.jena.SparklesBudgetExceededException
import io.github.kclejeune.sparkles.jena.SparklesOperation
import org.apache.jena.query.QueryCancelledException
import java.io.InputStream

/** Borrowed input. Limit each read, including the one-byte probe at the exact boundary. */
internal class LoadInput(
    private val input: InputStream,
    private val operation: SparklesOperation,
    private val limit: Long,
    private val checkOwner: () -> Unit,
) : InputStream() {
    init { require(limit >= 0) { "maxBytes must be nonnegative" } }

    private val single = ByteArray(1)
    var bytes = 0L
        private set

    fun checkActive() {
        if (Thread.currentThread().isInterrupted) throw QueryCancelledException()
        checkOwner()
        ffi { operation.native.check() }
    }

    override fun read(): Int = if (read(single) < 0) -1 else single[0].toInt() and 255

    override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
        if (length == 0) return 0
        checkActive()
        val remaining = limit - bytes
        val max = minOf(length, 65536)
        val allowed = if (remaining < max) remaining.toInt() + 1 else max
        val n = input.read(buffer, offset, allowed)
        checkActive()
        if (n == 0) throw java.io.IOException("input stream made no progress")
        if (n > remaining) throw SparklesBudgetExceededException(
            "BudgetExceeded", "load exceeds $limit input bytes", "input-bytes", limit, bytes + n,
        )
        if (n > 0) bytes += n
        return n
    }
}
