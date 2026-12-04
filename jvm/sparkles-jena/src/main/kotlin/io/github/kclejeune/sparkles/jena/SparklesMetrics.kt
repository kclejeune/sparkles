package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.internal.Handle
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiDatasetMetrics
import java.lang.management.ManagementFactory
import java.util.Hashtable
import java.util.Objects
import javax.management.MBeanServer
import javax.management.ObjectName

/**
 * Lightweight point-in-time metrics for a [DatasetGraphSparkles]: store size, cache
 * efficiency, and JVM-side query/update counters (P04 item 76).
 */
public class DatasetMetrics internal constructor(
    public val commit: Long,
    public val quads: Long,
    public val generationQuads: Long,
    public val deltaInserts: Long,
    public val deltaDeletes: Long,
    public val diskBytes: Long,
    public val walBytes: Long,
    public val blockCacheEntries: Long,
    public val blockCacheBytes: Long,
    public val blockCacheHits: Long,
    public val blockCacheMisses: Long,
    private val resultCacheEnabled: Boolean,
    public val resultCacheEntries: Long,
    public val resultCacheBytes: Long,
    public val resultCacheHits: Long,
    public val resultCacheMisses: Long,
    private val serviceCacheEnabled: Boolean,
    public val serviceCacheEntries: Long,
    public val serviceCacheBytes: Long,
    public val serviceCacheHits: Long,
    public val serviceCacheMisses: Long,
    public val nativeQueries: Long,
    public val preparedQueries: Long,
    public val fallbackQueries: Long,
    public val smallQueries: Long,
    public val nativeUpdates: Long,
    public val fallbackUpdates: Long,
    public val queryFailures: Long,
    public val totalQueryTimeNanos: Long,
) {
    public fun isResultCacheEnabled(): Boolean = resultCacheEnabled

    public fun isServiceCacheEnabled(): Boolean = serviceCacheEnabled

    override fun equals(other: Any?): Boolean = other is DatasetMetrics &&
        commit == other.commit && quads == other.quads &&
        generationQuads == other.generationQuads && deltaInserts == other.deltaInserts &&
        deltaDeletes == other.deltaDeletes && diskBytes == other.diskBytes && walBytes == other.walBytes &&
        blockCacheEntries == other.blockCacheEntries && blockCacheBytes == other.blockCacheBytes &&
        blockCacheHits == other.blockCacheHits && blockCacheMisses == other.blockCacheMisses &&
        resultCacheEnabled == other.resultCacheEnabled && resultCacheEntries == other.resultCacheEntries &&
        resultCacheBytes == other.resultCacheBytes && resultCacheHits == other.resultCacheHits &&
        resultCacheMisses == other.resultCacheMisses && serviceCacheEnabled == other.serviceCacheEnabled &&
        serviceCacheEntries == other.serviceCacheEntries && serviceCacheBytes == other.serviceCacheBytes &&
        serviceCacheHits == other.serviceCacheHits && serviceCacheMisses == other.serviceCacheMisses &&
        nativeQueries == other.nativeQueries && preparedQueries == other.preparedQueries &&
        fallbackQueries == other.fallbackQueries && smallQueries == other.smallQueries &&
        nativeUpdates == other.nativeUpdates && fallbackUpdates == other.fallbackUpdates &&
        queryFailures == other.queryFailures && totalQueryTimeNanos == other.totalQueryTimeNanos

    override fun hashCode(): Int = Objects.hash(
        commit, quads, generationQuads, deltaInserts, deltaDeletes, diskBytes, walBytes,
        blockCacheEntries, blockCacheBytes, blockCacheHits, blockCacheMisses,
        resultCacheEnabled, resultCacheEntries, resultCacheBytes, resultCacheHits, resultCacheMisses,
        serviceCacheEnabled, serviceCacheEntries, serviceCacheBytes, serviceCacheHits, serviceCacheMisses,
        nativeQueries, preparedQueries, fallbackQueries, smallQueries,
        nativeUpdates, fallbackUpdates, queryFailures, totalQueryTimeNanos,
    )

    override fun toString(): String =
        "DatasetMetrics(commit=$commit, quads=$quads, diskBytes=$diskBytes, walBytes=$walBytes, " +
            "nativeQueries=$nativeQueries, preparedQueries=$preparedQueries, fallbackQueries=$fallbackQueries, " +
            "queryFailures=$queryFailures)"

    internal companion object {
        fun from(native: FfiDatasetMetrics, handle: Handle): DatasetMetrics = DatasetMetrics(
            commit = native.commit.toLong(),
            quads = native.quads.toLong(),
            generationQuads = native.generationQuads.toLong(),
            deltaInserts = native.deltaInserts.toLong(),
            deltaDeletes = native.deltaDeletes.toLong(),
            diskBytes = native.diskBytes.toLong(),
            walBytes = native.walBytes.toLong(),
            blockCacheEntries = native.blockCacheEntries.toLong(),
            blockCacheBytes = native.blockCacheBytes.toLong(),
            blockCacheHits = native.blockCacheHits.toLong(),
            blockCacheMisses = native.blockCacheMisses.toLong(),
            resultCacheEnabled = native.resultCacheEnabled,
            resultCacheEntries = native.resultCacheEntries.toLong(),
            resultCacheBytes = native.resultCacheBytes.toLong(),
            resultCacheHits = native.resultCacheHits.toLong(),
            resultCacheMisses = native.resultCacheMisses.toLong(),
            serviceCacheEnabled = native.serviceCacheEnabled,
            serviceCacheEntries = native.serviceCacheEntries.toLong(),
            serviceCacheBytes = native.serviceCacheBytes.toLong(),
            serviceCacheHits = native.serviceCacheHits.toLong(),
            serviceCacheMisses = native.serviceCacheMisses.toLong(),
            nativeQueries = handle.nativeQueries.get(),
            preparedQueries = handle.preparedQueries.get(),
            fallbackQueries = handle.fallbackQueries.get(),
            smallQueries = handle.smallQueries.get(),
            nativeUpdates = handle.nativeUpdates.get(),
            fallbackUpdates = handle.fallbackUpdates.get(),
            queryFailures = handle.queryFailures.get(),
            totalQueryTimeNanos = handle.queryTimeNanos.get(),
        )
    }
}

/** JMX MXBean exposing live [DatasetMetrics] for JConsole, VisualVM, and JMX exporters. */
public interface SparklesDatasetMXBean {
    public fun getCommit(): Long
    public fun getQuads(): Long
    public fun getDiskBytes(): Long
    public fun refreshDiskBytes(): Long
    public fun getWalBytes(): Long
    public fun getBlockCacheEntries(): Long
    public fun getBlockCacheBytes(): Long
    public fun getBlockCacheHits(): Long
    public fun getBlockCacheMisses(): Long
    public fun getResultCacheEntries(): Long
    public fun getResultCacheBytes(): Long
    public fun getResultCacheHits(): Long
    public fun getResultCacheMisses(): Long
    public fun getNativeQueries(): Long
    public fun getPreparedQueries(): Long
    public fun getFallbackQueries(): Long
    public fun getSmallQueries(): Long
    public fun getNativeUpdates(): Long
    public fun getFallbackUpdates(): Long
    public fun getQueryFailures(): Long
    public fun getTotalQueryTimeNanos(): Long
    public fun isClosed(): Boolean
}

private class SparklesDatasetMBeanImpl(private val dataset: DatasetGraphSparkles) : SparklesDatasetMXBean {
    @Volatile
    private var cachedDiskBytes: Long = 0L

    @Volatile
    private var diskBytesUpdatedAtNanos: Long = Long.MIN_VALUE

    /** Read store/cache atomics without triggering a recursive directory walk. */
    private fun readStoreCounters(): DatasetMetrics? {
        if (dataset.isClosed()) return null
        return try {
            dataset.metrics(includeDiskBytes = false)
        } catch (_: SparklesInvalidException) {
            null
        }
    }

    override fun getCommit(): Long = readStoreCounters()?.commit ?: -1L
    override fun getQuads(): Long = readStoreCounters()?.quads ?: 0L

    override fun getDiskBytes(): Long {
        if (dataset.isClosed()) return 0L
        val now = System.nanoTime()
        val last = diskBytesUpdatedAtNanos
        if (last != Long.MIN_VALUE && now - last < DISK_BYTES_TTL_NANOS) {
            return cachedDiskBytes
        }
        return refreshDiskBytes()
    }

    override fun refreshDiskBytes(): Long {
        if (dataset.isClosed()) return 0L
        return try {
            val bytes = dataset.diskBytes()
            cachedDiskBytes = bytes
            diskBytesUpdatedAtNanos = System.nanoTime()
            bytes
        } catch (_: SparklesInvalidException) {
            0L
        }
    }

    override fun getWalBytes(): Long = readStoreCounters()?.walBytes ?: 0L
    override fun getBlockCacheEntries(): Long = readStoreCounters()?.blockCacheEntries ?: 0L
    override fun getBlockCacheBytes(): Long = readStoreCounters()?.blockCacheBytes ?: 0L
    override fun getBlockCacheHits(): Long = readStoreCounters()?.blockCacheHits ?: 0L
    override fun getBlockCacheMisses(): Long = readStoreCounters()?.blockCacheMisses ?: 0L
    override fun getResultCacheEntries(): Long = readStoreCounters()?.resultCacheEntries ?: 0L
    override fun getResultCacheBytes(): Long = readStoreCounters()?.resultCacheBytes ?: 0L
    override fun getResultCacheHits(): Long = readStoreCounters()?.resultCacheHits ?: 0L
    override fun getResultCacheMisses(): Long = readStoreCounters()?.resultCacheMisses ?: 0L

    // JVM execution counters read directly from atomics with zero FFI overhead.
    override fun getNativeQueries(): Long = if (dataset.isClosed()) 0L else dataset.handle.nativeQueries.get()
    override fun getPreparedQueries(): Long = if (dataset.isClosed()) 0L else dataset.handle.preparedQueries.get()
    override fun getFallbackQueries(): Long = if (dataset.isClosed()) 0L else dataset.handle.fallbackQueries.get()
    override fun getSmallQueries(): Long = if (dataset.isClosed()) 0L else dataset.handle.smallQueries.get()
    override fun getNativeUpdates(): Long = if (dataset.isClosed()) 0L else dataset.handle.nativeUpdates.get()
    override fun getFallbackUpdates(): Long = if (dataset.isClosed()) 0L else dataset.handle.fallbackUpdates.get()
    override fun getQueryFailures(): Long = if (dataset.isClosed()) 0L else dataset.handle.queryFailures.get()
    override fun getTotalQueryTimeNanos(): Long = if (dataset.isClosed()) 0L else dataset.handle.queryTimeNanos.get()
    override fun isClosed(): Boolean = dataset.isClosed()

    private companion object {
        const val DISK_BYTES_TTL_NANOS = 5_000_000_000L
    }
}

/** Registers and unregisters [DatasetGraphSparkles] instances as JMX MXBeans (P04 item 76). */
public object SparklesJmx {
    public const val DOMAIN: String = "io.github.kclejeune.sparkles"

    @JvmStatic
    public fun objectName(name: String): ObjectName {
        val props = Hashtable<String, String>()
        props["type"] = "Dataset"
        props["name"] = ObjectName.quote(name)
        return ObjectName(DOMAIN, props)
    }

    @JvmStatic
    @JvmOverloads
    public fun register(
        dataset: DatasetGraphSparkles,
        name: String,
        server: MBeanServer = ManagementFactory.getPlatformMBeanServer(),
    ): ObjectName {
        val objectName = objectName(name)
        server.registerMBean(SparklesDatasetMBeanImpl(dataset), objectName)
        return objectName
    }

    @JvmStatic
    @JvmOverloads
    public fun unregister(
        objectName: ObjectName,
        server: MBeanServer = ManagementFactory.getPlatformMBeanServer(),
    ) {
        if (server.isRegistered(objectName)) {
            server.unregisterMBean(objectName)
        }
    }
}
