package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.internal.ffi.FfiOperation
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiProgressListener
import org.slf4j.LoggerFactory
import java.util.function.Consumer

/** Cancellation, deadline and progress (polled or push callback) for one native operation. */
public class SparklesOperation private constructor(
    internal val native: FfiOperation,
) : AutoCloseable {
    @JvmOverloads
    public constructor(timeoutMillis: Long? = null) : this(createNative(timeoutMillis, null))

    public constructor(
        timeoutMillis: Long?,
        onProgress: Consumer<OperationProgress>?,
    ) : this(createNative(timeoutMillis, onProgress))

    public fun cancel(): Unit = native.cancel()
    public fun progress(): OperationProgress = native.progress().let { OperationProgress(it.fraction, it.message) }
    override fun close(): Unit = native.close()

    public companion object {
        private val log = LoggerFactory.getLogger(SparklesOperation::class.java)

        private fun createNative(
            timeoutMillis: Long?,
            onProgress: Consumer<OperationProgress>?,
        ): FfiOperation {
            io.github.kclejeune.sparkles.jena.internal.NativeLoader.load()
            val timeout = timeoutMillis?.also { require(it >= 0) }?.toULong()
            if (onProgress == null) {
                return FfiOperation(timeout)
            }
            return FfiOperation.withListener(
                timeout,
                object : FfiProgressListener {
                    override fun onProgress(fraction: Float, message: String) {
                        try {
                            onProgress.accept(OperationProgress(fraction, message))
                        } catch (t: Throwable) {
                            log.warn("SparklesOperation progress listener threw an exception", t)
                        }
                    }
                },
            )
        }

        @JvmStatic
        public fun withProgress(onProgress: Consumer<OperationProgress>): SparklesOperation =
            SparklesOperation(null, onProgress)
    }
}

public data class OperationProgress(public val fraction: Float, public val message: String)
