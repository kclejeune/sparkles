package io.github.kclejeune.sparkles.jena.internal

import io.github.kclejeune.sparkles.jena.SparklesOperation
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiQuery
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.locks.LockSupport

/**
 * Passes Jena's cancel signal to queries running in Sparkles. Jena's timeouts set an
 * `AtomicBoolean` in the query's context, which the native query cannot see, so one daemon
 * thread checks the signals of the running queries every 10 ms while active and parks on
 * a LockSupport permit when no watches are registered.
 */
internal object CancelWatcher {
    private const val POLL_INTERVAL_MS = 10L

    private class Watch(val thread: Thread, val signal: AtomicBoolean?)

    private val running = ConcurrentHashMap<FfiQuery, Watch>()
    private val loads = ConcurrentHashMap<Watch, SparklesOperation>()
    private val sleeping = AtomicBoolean(false)
    private val watcher by lazy {
        Thread(::loop, "sparkles-cancel").apply {
            isDaemon = true
            start()
        }
    }

    private fun ensureStartedAndWake() {
        val thread = watcher
        // Publish the watch first. A racing idle transition either sees it
        // on the second check or receives a permit, even before park().
        if (sleeping.get()) LockSupport.unpark(thread)
    }

    private fun loop() {
        while (true) {
            Thread.interrupted()
            if (running.isEmpty() && loads.isEmpty()) {
                sleeping.set(true)
                if (running.isEmpty() && loads.isEmpty()) LockSupport.park()
                sleeping.set(false)
                continue
            }
            poll()
            if (running.isNotEmpty() || loads.isNotEmpty()) {
                LockSupport.parkNanos(TimeUnit.MILLISECONDS.toNanos(POLL_INTERVAL_MS))
            }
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
            if ((watch.thread.isInterrupted || watch.signal?.get() == true) && running.remove(q, watch)) {
                try {
                    q.cancel()
                } catch (_: RuntimeException) {
                    // the query finished and was freed meanwhile
                }
            }
        }
    }

    /** Observe interruption while the native parser is running without Java input callbacks. */
    fun <T> duringLoad(operation: SparklesOperation, work: () -> T): T {
        val watch = Watch(Thread.currentThread(), null)
        loads[watch] = operation
        ensureStartedAndWake()
        try {
            if (watch.thread.isInterrupted) throw org.apache.jena.query.QueryCancelledException()
            return work()
        } finally {
            loads.remove(watch)
        }
    }

    fun watch(q: FfiQuery, signal: AtomicBoolean? = null) {
        running[q] = Watch(Thread.currentThread(), signal)
        ensureStartedAndWake()
    }

    fun unwatch(q: FfiQuery) {
        running.remove(q)
    }
}
