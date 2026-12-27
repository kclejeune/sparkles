package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.internal.ffi
import io.github.kclejeune.sparkles.jena.internal.ffi.GuardSettings
import org.apache.jena.graph.Graph
import org.apache.jena.graph.Node
import org.apache.jena.rdf.model.ModelFactory
import org.apache.jena.riot.Lang
import org.apache.jena.riot.RDFDataMgr
import org.apache.jena.sparql.util.NodeFactoryExtra
import java.io.ByteArrayInputStream

public data class ShaclResult(public val focus: Node, public val path: Node?, public val value: Node?, public val sourceShape: Node, public val severity: String, public val messages: List<String>)
public data class ShaclReport(public val conforms: Boolean, public val results: List<ShaclResult>, public val turtle: String) {
    public fun graph(): Graph = ModelFactory.createDefaultModel().also { RDFDataMgr.read(it, ByteArrayInputStream(turtle.toByteArray(Charsets.UTF_8)), Lang.TURTLE) }.graph
}
public data class ShexResult(public val node: Node, public val shape: String, public val conformant: Boolean, public val reason: String?)
public data class ShexReport(public val conforms: Boolean, public val results: List<ShexResult>, public val warnings: List<String>, public val millis: Long)
public enum class ValidationMode { REJECT, WARN, OFF }
public data class ValidationGuardOptions @JvmOverloads public constructor(
    public val shapes: String, public val format: String = "text/turtle", public val mode: ValidationMode = ValidationMode.REJECT,
    public val includeInferred: Boolean = false, public val reportLimit: Int = 1000, public val timeoutSeconds: Double = 30.0,
)
public data class ValidationGuardStatus(public val state: String, public val conforms: Boolean?, public val blocking: Long)
public class SparklesValidation internal constructor(private val owner: DatasetGraphSparkles) {
    public fun guard(): SparklesValidationGuard = SparklesValidationGuard(owner)
    @JvmOverloads public fun shacl(shapes: String, format: String = "text/turtle"): ShaclReport = SparklesOperation().use { shacl(shapes, format, it) }
    public fun shacl(shapes: String, format: String, operation: SparklesOperation): ShaclReport {
        owner.checkOpen(); require(!owner.isPinned()) { "validation operates on the live dataset" }
        return ffi { owner.handle.ffi.validateShacl(shapes, format, operation.native) }.let { r -> ShaclReport(r.conforms, r.results.map { ShaclResult(NodeFactoryExtra.parseNode(it.focusNode), it.path?.let(NodeFactoryExtra::parseNode), it.value?.let(NodeFactoryExtra::parseNode), NodeFactoryExtra.parseNode(it.sourceShape), it.severity, it.messages) }, r.turtle) }
    }
    public fun shex(schema: String, shapeMap: String): ShexReport = SparklesOperation().use { shex(schema, shapeMap, it) }
    public fun shex(schema: String, shapeMap: String, operation: SparklesOperation): ShexReport {
        owner.checkOpen(); require(!owner.isPinned()) { "validation operates on the live dataset" }
        return ffi { owner.handle.ffi.validateShex(schema, shapeMap, operation.native) }.let { r -> ShexReport(r.conforms, r.results.map { ShexResult(NodeFactoryExtra.parseNode(it.node), it.shape, it.conformant, it.reason) }, r.warnings, r.millis.toLong()) }
    }
}
public class SparklesValidationGuard internal constructor(private val owner: DatasetGraphSparkles) {
    public fun status(): ValidationGuardStatus? { owner.checkOpen(); return ffi { owner.handle.ffi.guardStatus() }?.let { ValidationGuardStatus(it.status, it.conforms, it.blocking.toLong()) } }
    public fun set(options: ValidationGuardOptions): ValidationGuardStatus {
        owner.checkNoTxn("validation.guard.set"); require(options.reportLimit >= 0); require(options.timeoutSeconds.isFinite() && options.timeoutSeconds > 0)
        return ffi { owner.handle.ffi.guardSetShacl(GuardSettings(options.mode.name.lowercase(), options.shapes, options.format, options.includeInferred, options.reportLimit.toUInt(), options.timeoutSeconds)) }.let { ValidationGuardStatus(it.status, it.conforms, it.blocking.toLong()) }
    }
    public fun reset() { owner.checkNoTxn("validation.guard.reset"); ffi { owner.handle.ffi.guardReset() } }
}
