package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.internal.ffi
import io.github.kclejeune.sparkles.jena.internal.ffi.ReasonSettings

public enum class ReasonProfile { RDFS, RDFS_SIMPLE, OWL_RL, RULES }
/** [maxInferred] is the derived triples a run may produce before it fails: `null` for the default of 50 million, 0 for no limit. */
public data class ReasonOptions @JvmOverloads public constructor(public val profile: ReasonProfile = ReasonProfile.RDFS, public val rules: String? = null, public val incremental: Boolean = false, public val maxInferred: Long? = null)
public data class ReasonReport(public val profile: String, public val inferred: Long, public val iterations: Long, public val millis: Long, public val warnings: List<String>)
public class SparklesReasoning internal constructor(private val owner: DatasetGraphSparkles) {
    /** The dataset's query-time setting, or null when none has been saved. */
    public fun querySetting(): InferencePolicy? {
        owner.checkOpen()
        return ffi { owner.handle.ffi.querySetting() }?.let { InferencePolicy.from(document(it).asObject) }
    }

    /** Replace the policy or pass null to restore the binding defaults. */
    public fun setQuerySetting(setting: InferencePolicy?) {
        owner.checkNoTxn("reasoning.setQuerySetting")
        ffi { owner.handle.ffi.setQuerySetting(setting?.bytes()) }
    }

    @JvmOverloads
    public fun effective(inference: InferenceOverrides? = null, includeInferred: Boolean? = null): EffectiveInference {
        owner.checkOpen()
        val bytes = ffi { owner.handle.ffi.effectiveInference(includeInferred, inference?.bytes()) }
        return EffectiveInference.from(document(bytes).asObject)
    }

    public fun status(): org.apache.jena.atlas.json.JsonObject? { owner.checkOpen(); return ffi { owner.handle.ffi.reasonStatus() }?.let { document(it).asObject } }
    @JvmOverloads public fun diagnostics(options: DiagnosticsOptions = DiagnosticsOptions()): org.apache.jena.atlas.json.JsonObject = SparklesOperation().use { diagnostics(options, it) }
    public fun diagnostics(options: DiagnosticsOptions, operation: SparklesOperation): org.apache.jena.atlas.json.JsonObject {
        owner.checkCapture("reasoning.diagnostics"); require(options.limit in 0..10000); require(options.maxChecks in 0..100000); require(options.maxMemory == null || options.maxMemory > 0)
        return document(ffi { owner.handle.ffi.reasonDiagnostics(io.github.kclejeune.sparkles.jena.internal.ffi.DiagnosticsRequest(options.checks, options.limit.toUInt(), options.includeInferences, options.graphs, options.closure, options.justify, options.maxChecks.toUInt(), options.maxMemory?.toULong()), operation.native) }).asObject
    }
    @JvmOverloads public fun diff(from: String, to: String = "head", options: org.apache.jena.atlas.json.JsonObject = org.apache.jena.atlas.json.JsonObject()): org.apache.jena.atlas.json.JsonObject = SparklesOperation().use { diff(from, to, options, it) }
    public fun diff(from: String, to: String, options: org.apache.jena.atlas.json.JsonObject, operation: SparklesOperation): org.apache.jena.atlas.json.JsonObject {
        owner.checkCapture("reasoning.diff")
        val request = document(options.bytes()).asObject
        request.put("from", from); request.put("to", to)
        return document(ffi { owner.handle.ffi.reasonDiff(request.bytes(), operation.native) }).asObject
    }
    public fun justify(request: org.apache.jena.atlas.json.JsonObject): org.apache.jena.atlas.json.JsonObject = SparklesOperation().use { justify(request, it) }
    public fun justify(request: org.apache.jena.atlas.json.JsonObject, operation: SparklesOperation): org.apache.jena.atlas.json.JsonObject {
        owner.checkCapture("reasoning.justify")
        return document(ffi { owner.handle.ffi.reasonJustify(request.bytes(), operation.native) }).asObject
    }
    public fun rdfs(): SparklesRdfs = SparklesRdfs(owner)
    @JvmOverloads public fun run(options: ReasonOptions = ReasonOptions()): ReasonReport = SparklesOperation().use { run(options, it) }
    public fun run(options: ReasonOptions, operation: SparklesOperation): ReasonReport {
        owner.checkNoTxn("reasoning.run")
        val profile = when (options.profile) { ReasonProfile.RDFS -> "rdfs"; ReasonProfile.RDFS_SIMPLE -> "rdfs-simple"; ReasonProfile.OWL_RL -> "owl-rl"; ReasonProfile.RULES -> "rules" }
        require(options.maxInferred == null || options.maxInferred >= 0) { "maxInferred must not be negative" }
        return ffi { owner.handle.ffi.reasonRun(ReasonSettings(profile, options.rules, options.incremental, options.maxInferred?.toULong()), operation.native) }.let { ReasonReport(it.profile, it.inferred.toLong(), it.iterations.toLong(), it.millis.toLong(), it.warnings) }
    }
    public fun clear(): Long { owner.checkNoTxn("reasoning.clear"); return ffi { owner.handle.ffi.reasonClear() }.toLong() }
}
public class SparklesRdfs internal constructor(private val owner: DatasetGraphSparkles) {
    public fun enabled(): Boolean { owner.checkOpen(); return ffi { owner.handle.ffi.rdfsEnabled() } }
    public fun set(graph: String) { owner.checkNoTxn("reasoning.rdfs.set"); ffi { owner.handle.ffi.rdfsSetGraph(graph) } }
    public fun reset() { owner.checkNoTxn("reasoning.rdfs.reset"); ffi { owner.handle.ffi.rdfsReset() } }
}
