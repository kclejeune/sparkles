package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.internal.ffi
import io.github.kclejeune.sparkles.jena.internal.ffi.GeoSettings
import io.github.kclejeune.sparkles.jena.internal.ffi.VectorSettings

public data class TextOptions @JvmOverloads public constructor(
    public val predicates: List<String>? = null, public val maxTextBytes: Long = 1048576, public val maxHits: Long = 10000,
)
public data class TextStatus(public val enabled: Boolean, public val state: String, public val documents: Long,
    public val commit: Long, public val storeCommit: Long, public val diskBytes: Long)
private fun io.github.kclejeune.sparkles.jena.internal.ffi.TextInfo.toStatus(): TextStatus =
    TextStatus(enabled, state, docs.toLong(), seq.toLong(), storeSeq.toLong(), diskBytes.toLong())
public class SparklesIndexes internal constructor(private val owner: DatasetGraphSparkles) {
    public fun text(): SparklesTextIndex = SparklesTextIndex(owner)
    public fun vector(): SparklesVectorIndexes = SparklesVectorIndexes(owner)
    public fun geo(): SparklesGeoIndex = SparklesGeoIndex(owner)
}
public class SparklesTextIndex internal constructor(private val owner: DatasetGraphSparkles) {
    @JvmOverloads public fun search(query: String, options: TextSearchOptions = TextSearchOptions()): org.apache.jena.atlas.json.JsonObject = SparklesOperation().use { search(query, options, it) }
    public fun search(query: String, options: TextSearchOptions, operation: SparklesOperation): org.apache.jena.atlas.json.JsonObject {
        owner.checkCapture("indexes.text.search"); require(options.limit >= 0)
        return document(ffi { owner.handle.ffi.textSearch(io.github.kclejeune.sparkles.jena.internal.ffi.TextSearchRequest(query, options.predicates, options.language, options.graph, options.limit.toUInt(), options.highlight), operation.native) }).asObject
    }
    public fun status(): TextStatus? { owner.checkOpen(); return ffi { owner.handle.ffi.textStatus() }?.toStatus() }
    @JvmOverloads
    public fun enable(options: TextOptions = TextOptions()): TextStatus {
        owner.checkNoTxn("indexes.text.enable"); require(options.maxTextBytes > 0); require(options.maxHits > 0)
        return ffi { owner.handle.ffi.textEnable(io.github.kclejeune.sparkles.jena.internal.ffi.TextSettings(
            options.predicates, options.maxTextBytes.toULong(), options.maxHits.toULong())) }.toStatus()
    }
    public fun disable() { owner.checkNoTxn("indexes.text.disable"); ffi { owner.handle.ffi.textDisable() } }
    public fun rebuild(): TextStatus { owner.checkNoTxn("indexes.text.rebuild"); return ffi { owner.handle.ffi.textRebuild() }.toStatus() }
}

public enum class VectorMetric { COSINE, EUCLIDEAN, DOT }
public data class VectorOptions @JvmOverloads public constructor(
    public val predicate: String, public val dimension: Int, public val metric: VectorMetric = VectorMetric.COSINE,
    public val model: String? = null, public val approximate: Boolean = true,
)
public data class VectorStatus(public val name: String, public val dimension: Int, public val metric: String, public val state: String)
private fun io.github.kclejeune.sparkles.jena.internal.ffi.VectorInfo.toStatus(): VectorStatus = VectorStatus(name, dimension.toInt(), metric, state)
public class SparklesVectorIndexes internal constructor(private val owner: DatasetGraphSparkles) {
    @JvmOverloads public fun recall(name: String, options: RecallOptions = RecallOptions()): org.apache.jena.atlas.json.JsonObject = SparklesOperation().use { recall(name, options, it) }
    public fun recall(name: String, options: RecallOptions, operation: SparklesOperation): org.apache.jena.atlas.json.JsonObject {
        owner.checkCapture("indexes.vector.recall"); require(options.samples > 0 && options.k > 0 && (options.ef == null || options.ef > 0))
        return document(ffi { owner.handle.ffi.vectorRecall(name, io.github.kclejeune.sparkles.jena.internal.ffi.RecallRequest(options.samples.toUInt(), options.k.toUInt(), options.ef?.toUInt()), operation.native) }).asObject
    }
    public fun reembed(name: String) { owner.checkNoTxn("indexes.vector.reembed"); ffi { owner.handle.ffi.vectorReembed(name) } }
    public fun embeddingStatus(name: String): org.apache.jena.atlas.json.JsonObject? { owner.checkOpen(); return ffi { owner.handle.ffi.vectorEmbeddingStatus(name) }?.let { document(it).asObject } }
    public fun setEmbeddingEnvironment(environment: EmbeddingEnvironment?) {
        owner.checkNoTxn("indexes.vector.embeddingEnvironment")
        ffi { owner.handle.ffi.vectorEmbeddingEnvironment(environment?.let { io.github.kclejeune.sparkles.jena.internal.ffi.EmbeddingEnvironment(it.enabled, it.allowPrivate, it.secrets) }) }
    }
    @JvmOverloads public fun embedUntilIdle(timeoutMillis: Long = 3600000) { SparklesOperation(timeoutMillis).use { embedUntilIdle(it) } }
    public fun embedUntilIdle(operation: SparklesOperation) { owner.checkNoTxn("indexes.vector.embedUntilIdle"); ffi { owner.handle.ffi.vectorEmbedUntilIdle(operation.native) } }
    public fun list(): List<VectorStatus> { owner.checkOpen(); return ffi { owner.handle.ffi.vectorList() }.map { it.toStatus() } }
    public fun get(name: String): VectorStatus? { owner.checkOpen(); return ffi { owner.handle.ffi.vectorGet(name) }?.toStatus() }
    public fun put(name: String, options: VectorOptions): Boolean {
        owner.checkNoTxn("indexes.vector.put"); require(options.dimension > 0)
        return ffi { owner.handle.ffi.vectorPut(name, VectorSettings(options.predicate, options.dimension.toUInt(), options.metric.name.lowercase(), options.model, options.approximate)) }
    }
    public fun delete(name: String) { owner.checkNoTxn("indexes.vector.delete"); ffi { owner.handle.ffi.vectorDelete(name) } }
    public fun rebuild(name: String) { owner.checkNoTxn("indexes.vector.rebuild"); ffi { owner.handle.ffi.vectorRebuild(name) } }
    public fun await(name: String): VectorStatus? { owner.checkOpen(); return ffi { owner.handle.ffi.vectorWait(name) }?.toStatus() }
}

public data class GeoOptions @JvmOverloads public constructor(public val wgs84: Boolean = false, public val queryRewrite: Boolean = true)
public data class GeoStatus(public val enabled: Boolean, public val state: String)
private fun io.github.kclejeune.sparkles.jena.internal.ffi.GeoInfo.toStatus(): GeoStatus = GeoStatus(enabled, state)
public class SparklesGeoIndex internal constructor(private val owner: DatasetGraphSparkles) {
    public fun features(options: GeoFeaturesOptions): org.apache.jena.atlas.json.JsonObject {
        owner.checkCapture("indexes.geo.features"); require(options.bbox.size == 4 && options.bbox.all { it.isFinite() } && options.limit in 0..50000 && (options.tolerance == null || options.tolerance.isFinite() && options.tolerance >= 0))
        return document(ffi { owner.handle.ffi.geoFeatures(io.github.kclejeune.sparkles.jena.internal.ffi.GeoFeaturesRequest(options.bbox, options.graph, options.predicate, options.limit.toUInt(), options.tolerance)) }).asObject
    }
    public fun status(): GeoStatus? { owner.checkOpen(); return ffi { owner.handle.ffi.geoStatus() }?.toStatus() }
    @JvmOverloads public fun enable(options: GeoOptions = GeoOptions()): GeoStatus { owner.checkNoTxn("indexes.geo.enable"); return ffi { owner.handle.ffi.geoEnable(GeoSettings(options.wgs84, options.queryRewrite)) }.toStatus() }
    public fun disable() { owner.checkNoTxn("indexes.geo.disable"); ffi { owner.handle.ffi.geoDisable() } }
    public fun rebuild(): GeoStatus { owner.checkNoTxn("indexes.geo.rebuild"); return ffi { owner.handle.ffi.geoRebuild() }.toStatus() }
    public fun await(): GeoStatus? { owner.checkOpen(); return ffi { owner.handle.ffi.geoWait() }?.toStatus() }
}
