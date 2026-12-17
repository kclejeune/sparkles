package io.github.kclejeune.sparkles.jena.internal

import io.github.kclejeune.sparkles.jena.SparklesOperation
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiQuery
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Passes Jena's cancel signal to queries running in Sparkles. Jena's timeouts set an
 * `AtomicBoolean` in the query's context, which the native query cannot see, so one daemon
 * thread checks the signals of the running queries every 10 ms and cancels the native query
 * whose signal is set.
 */
internal object CancelWatcher {
    private class Watch(val thread: Thread, val signal: AtomicBoolean?)
    private val running = ConcurrentHashMap<FfiQuery, Watch>()

    private val loads = ConcurrentHashMap<Watch, SparklesOperation>()

    private val timer: ScheduledExecutorService by lazy {
        Executors.newSingleThreadScheduledExecutor { r ->
            Thread(r, "sparkles-cancel").apply { isDaemon = true }
        }.also {
            it.scheduleWithFixedDelay(::poll, 10, 10, TimeUnit.MILLISECONDS)
        }
    }

    private fun poll() {
        for ((watch, operation) in loads) {
            if (watch.thread.isInterrupted && loads.remove(watch, operation)) {
                try {
                    operation.cancel()
                } catch (_: IllegalStateException) {
                    // The caller closed the operation as the load finished.
                }
            }
        }
        for ((q, watch) in running) {
            if (watch.thread.isInterrupted || watch.signal?.get() == true) {
                try {
                    q.cancel()
                } catch (_: RuntimeException) {
                    // the query finished and was freed meanwhile
                }
                running.remove(q, watch)
            }
        }
    }

    /** Observe interruption while the native parser is running without Java input callbacks. */
    fun <T> duringLoad(operation: SparklesOperation, work: () -> T): T {
        timer
        val watch = Watch(Thread.currentThread(), null)
        loads[watch] = operation
        try {
            if (watch.thread.isInterrupted) throw org.apache.jena.query.QueryCancelledException()
            return work()
        } finally {
            loads.remove(watch)
        }
    }

    fun watch(q: FfiQuery, signal: AtomicBoolean? = null) {
        timer
        running[q] = Watch(Thread.currentThread(), signal)
    }

    fun unwatch(q: FfiQuery) {
        running.remove(q)
    }
}
