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
    private fun read(): DatasetMetrics? = if (dataset.isClosed()) null else dataset.metrics()

    override fun getCommit(): Long = read()?.commit ?: -1L
    override fun getQuads(): Long = read()?.quads ?: 0L
    override fun getDiskBytes(): Long = read()?.diskBytes ?: 0L
    override fun getWalBytes(): Long = read()?.walBytes ?: 0L
    override fun getBlockCacheEntries(): Long = read()?.blockCacheEntries ?: 0L
    override fun getBlockCacheBytes(): Long = read()?.blockCacheBytes ?: 0L
    override fun getBlockCacheHits(): Long = read()?.blockCacheHits ?: 0L
    override fun getBlockCacheMisses(): Long = read()?.blockCacheMisses ?: 0L
    override fun getResultCacheEntries(): Long = read()?.resultCacheEntries ?: 0L
    override fun getResultCacheBytes(): Long = read()?.resultCacheBytes ?: 0L
    override fun getResultCacheHits(): Long = read()?.resultCacheHits ?: 0L
    override fun getResultCacheMisses(): Long = read()?.resultCacheMisses ?: 0L
    override fun getNativeQueries(): Long = read()?.nativeQueries ?: 0L
    override fun getPreparedQueries(): Long = read()?.preparedQueries ?: 0L
    override fun getFallbackQueries(): Long = read()?.fallbackQueries ?: 0L
    override fun getSmallQueries(): Long = read()?.smallQueries ?: 0L
    override fun getNativeUpdates(): Long = read()?.nativeUpdates ?: 0L
    override fun getFallbackUpdates(): Long = read()?.fallbackUpdates ?: 0L
    override fun getQueryFailures(): Long = read()?.queryFailures ?: 0L
    override fun getTotalQueryTimeNanos(): Long = read()?.totalQueryTimeNanos ?: 0L
    override fun isClosed(): Boolean = dataset.isClosed()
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
