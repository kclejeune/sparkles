package io.github.kclejeune.sparkles.jena.internal

import io.github.kclejeune.sparkles.jena.SparklesOperation
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiQuery
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

/**
 * Passes Jena's cancel signal to queries running in Sparkles. Jena's timeouts set an
 * `AtomicBoolean` in the query's context, which the native query cannot see, so one daemon
 * thread checks the signals of the running queries every 10 ms while active and parks on
 * [changed] when no watches are registered.
 */
internal object CancelWatcher {
    private const val POLL_INTERVAL_MS = 10L

    private class Watch(val thread: Thread, val signal: AtomicBoolean?)

    private val running = ConcurrentHashMap<FfiQuery, Watch>()
    private val loads = ConcurrentHashMap<Watch, SparklesOperation>()
    private val lock = ReentrantLock()
    private val changed = lock.newCondition()
    private var started = false

    private fun ensureStartedAndWake() {
        lock.withLock {
            if (!started) {
                started = true
                Thread(::loop, "sparkles-cancel").apply {
                    isDaemon = true
                    start()
                }
            } else {
                changed.signalAll()
            }
        }
    }

    private fun loop() {
        while (true) {
            lock.withLock {
                while (running.isEmpty() && loads.isEmpty()) {
                    try {
                        changed.await()
                    } catch (_: InterruptedException) {
                        // Daemon watcher has no shutdown target; resume waiting.
                    }
                }
            }
            poll()
            lock.withLock {
                if (running.isNotEmpty() || loads.isNotEmpty()) {
                    try {
                        changed.await(POLL_INTERVAL_MS, TimeUnit.MILLISECONDS)
                    } catch (_: InterruptedException) {
                        // Re-check active watches on wake.
                    }
                }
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
