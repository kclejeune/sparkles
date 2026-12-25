package io.github.kclejeune.sparkles.jena.engine

import io.github.kclejeune.sparkles.jena.AggregateErrors
import io.github.kclejeune.sparkles.jena.DatasetGraphSparkles
import io.github.kclejeune.sparkles.jena.InferenceOverrides
import io.github.kclejeune.sparkles.jena.InferenceMode
import io.github.kclejeune.sparkles.jena.Sparkles
import io.github.kclejeune.sparkles.jena.SparklesFallback
import io.github.kclejeune.sparkles.jena.SparklesFunctions
import io.github.kclejeune.sparkles.jena.SparklesInvalidException
import io.github.kclejeune.sparkles.jena.SparklesOutbound
import io.github.kclejeune.sparkles.jena.internal.encodeTerms
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiExtensions
import io.github.kclejeune.sparkles.jena.internal.ffi.QueryOpts
import org.apache.jena.graph.Node
import org.apache.jena.query.ARQ
import org.apache.jena.query.Query
import org.apache.jena.sparql.algebra.Algebra
import org.apache.jena.sparql.algebra.OpVisitorBase
import org.apache.jena.sparql.algebra.Op
import org.apache.jena.sparql.algebra.OpWalker
import org.apache.jena.sparql.algebra.op.OpAssign
import org.apache.jena.sparql.algebra.op.OpExtend
import org.apache.jena.sparql.algebra.op.OpFilter
import org.apache.jena.sparql.algebra.op.OpGroup
import org.apache.jena.sparql.algebra.op.OpLeftJoin
import org.apache.jena.sparql.algebra.op.OpOrder
import org.apache.jena.sparql.algebra.op.OpProcedure
import org.apache.jena.sparql.algebra.op.OpTopN
import org.apache.jena.sparql.algebra.op.OpUnfold
import org.apache.jena.sparql.engine.binding.Binding
import org.apache.jena.sparql.expr.Expr
import org.apache.jena.sparql.expr.ExprAggregator
import org.apache.jena.sparql.expr.ExprFunctionOp
import org.apache.jena.sparql.expr.ExprFunction
import org.apache.jena.sparql.expr.aggregate.Aggregator
import org.apache.jena.sparql.function.FunctionFactory
import org.apache.jena.sparql.util.Context
import org.apache.jena.sparql.util.Symbol

/** TDB2's and TDB1's `unionDefaultGraph` symbols, matched by IRI so that jena-tdb2 is not needed. */
private val TDB_UNION = listOf(
    Symbol.create("http://jena.apache.org/TDB#unionDefaultGraph"),
    Symbol.create("http://jena.hpl.hp.com/TDB#unionDefaultGraph"),
)

internal fun knownOf(dsg: DatasetGraphSparkles, context: Context?): Known =
    Known(dsg.handle.knownFunctions, dsg.handle.knownAggregates, dsg.handle.knownPropertyFunctions, functionsOf(dsg, context))

/** The Java functions of a request: the context's, else the dataset's. */
internal fun functionsOf(dsg: DatasetGraphSparkles, context: Context?): SparklesFunctions? =
    when (val v = context?.get<Any>(Sparkles.FUNCTIONS)) {
        null -> dsg.options.functions
        is SparklesFunctions -> v
        else -> throw IllegalArgumentException("${Sparkles.FUNCTIONS.symbol} must be a SparklesFunctions, not a ${v.javaClass.name}")
    }

/** What the engine may call in Java: the request's functions, and `pure` ones of Jena's registry. */
internal fun extensionsOf(
    dsg: DatasetGraphSparkles,
    context: Context,
    pure: Map<String, FunctionFactory>,
): FfiExtensions? {
    val functions = functionsOf(dsg, context)
    return if (pure.isEmpty()) functions?.native else dsg.handle.extensions(functions, pure)
}

/**
 * The reason that `check` finds for running a request in ARQ, or `null`. The engine can
 * refuse to register a function of Jena's, such as one whose IRI is relative, which is a
 * reason too.
 */
internal fun reasonForArq(
    dsg: DatasetGraphSparkles,
    context: Context,
    pure: MutableMap<String, FunctionFactory>,
    check: () -> String?,
): String? {
    check()?.let { return it }
    if (pure.isEmpty()) return null
    return try {
        extensionsOf(dsg, context, pure)
        null
    } catch (e: SparklesInvalidException) {
        "Sparkles cannot call a function of Jena's registry: ${e.message}"
    }
}

/** The fallback mode of a request: the context's, else the dataset's. */
internal fun fallbackMode(dsg: DatasetGraphSparkles, context: Context?): SparklesFallback {
    val v = context?.get<Any>(Sparkles.FALLBACK) ?: return dsg.options.fallback
    return when (v) {
        is SparklesFallback -> v
        else -> runCatching { SparklesFallback.valueOf(v.toString().trim().uppercase()) }.getOrDefault(dsg.options.fallback)
    }
}

/** Whether the request's default graph is the union of the named graphs (P04 §3.7). */
internal fun unionDefaultGraph(dsg: DatasetGraphSparkles, context: Context?): Boolean {
    if (context != null) {
        if (context.isDefined(Sparkles.UNION_DEFAULT_GRAPH)) return context.isTrue(Sparkles.UNION_DEFAULT_GRAPH)
        for (s in TDB_UNION) if (context.isDefined(s)) return context.isTrue(s)
    }
    return dsg.options.unionDefaultGraph
}

private fun Context.long(s: Symbol): Long? = when (val v = get<Any>(s)) {
    null -> null
    is Number -> v.toLong()
    else -> v.toString().trim().toLongOrNull()
}

private const val TIMEOUT_BACKSTOP_SLACK_MS = 1000L

private fun Context.positiveLimit(s: Symbol): ULong? {
    val value = long(s) ?: return null
    require(value > 0) { "${s.symbol} must be positive, not $value" }
    return value.toULong()
}

/**
 * The overall timeout of `ARQ.queryTimeout` in milliseconds, as a backstop to Jena's own.
 * Adding [TIMEOUT_BACKSTOP_SLACK_MS] lets Jena's cancel timer fire first before the native
 * deadline cuts off the request (clamped to avoid `Long` overflow).
 */
private fun timeoutMs(context: Context): Long? = when (val v = context.get<Any>(ARQ.queryTimeout)) {
    null -> null
    is Number -> v.toLong()
    else -> v.toString().split(',').lastOrNull()?.trim()?.toLongOrNull()
}?.takeIf { it > 0 }?.let { minOf(it, Long.MAX_VALUE - TIMEOUT_BACKSTOP_SLACK_MS) + TIMEOUT_BACKSTOP_SLACK_MS }

/** The engine's options for a query or update on `dsg` in `context`. */
internal fun requestOptions(
    dsg: DatasetGraphSparkles,
    context: Context,
    input: Binding?,
    pure: Map<String, FunctionFactory> = emptyMap(),
): QueryOpts {
    val names = ArrayList<String>()
    val values = ArrayList<Node?>()
    input?.forEach { v, n ->
        names.add(v.varName)
        values.add(n)
    }
    return QueryOpts(
        baseIri = null,
        unionDefaultGraph = unionDefaultGraph(dsg, context),
        includeInferred = if (context.isDefined(Sparkles.INCLUDE_INFERRED)) context.isTrue(Sparkles.INCLUDE_INFERRED) else null,
        inference = context.get<InferenceOverrides>(Sparkles.INFERENCE)?.bytes(),
        timeoutMs = timeoutMs(context)?.toULong(),
        maxRows = context.positiveLimit(Sparkles.MAX_ROWS),
        maxMemoryBytes = context.positiveLimit(Sparkles.MAX_MEMORY_BYTES),
        maxRowsProduced = context.positiveLimit(Sparkles.MAX_ROWS_PRODUCED),
        allowService = !context.isFalse(ARQ.httpServiceAllowed),
        allowPrivateNetwork = dsg.options.outboundPolicy == SparklesOutbound.OPEN,
        bindingNames = names,
        bindingValues = if (names.isEmpty()) ByteArray(0) else encodeTerms(values),
        noCache = context.isTrue(Sparkles.NO_CACHE),
        aggregateErrors = aggregateErrors(context)?.name?.lowercase(),
        extensions = extensionsOf(dsg, context, pure),
    )
}

/** The reading of errors in aggregates that `context` names, if any. */
internal fun aggregateErrors(context: Context): AggregateErrors? = when (val v = context.get<Any>(Sparkles.AGGREGATE_ERRORS)) {
    null -> null
    is AggregateErrors -> v
    else -> AggregateErrors.entries.firstOrNull { it.name.equals(v.toString().trim(), ignoreCase = true) }
        ?: throw IllegalArgumentException("aggregateErrors is jena, sparkles or spec, not $v")
}

/** The aggregates whose answer over an error depends on the reading. */
private val READING_AGGREGATES = setOf("MIN", "MAX", "AVG", "GROUP_CONCAT")

/**
 * Finds MIN, MAX, AVG or GROUP_CONCAT anywhere in an algebra expression. It visits every
 * operator and scans itself the expressions of each operator that carries them, since
 * Jena's walkers leave out sort conditions, aggregate arguments and UNFOLD. An EXISTS or
 * NOT EXISTS in any of those expressions is searched the same way.
 */
private class ReadingAggregates {
    var found = false

    fun op(op: Op) {
        OpWalker.walk(op, object : OpVisitorBase() {
            override fun visit(opFilter: OpFilter) = opFilter.exprs.forEach(::expr)
            override fun visit(opExtend: OpExtend) = opExtend.varExprList.exprs.values.forEach(::expr)
            override fun visit(opAssign: OpAssign) = opAssign.varExprList.exprs.values.forEach(::expr)
            override fun visit(opLeftJoin: OpLeftJoin) { opLeftJoin.exprs?.forEach(::expr) }
            override fun visit(opOrder: OpOrder) = opOrder.conditions.forEach { expr(it.expression) }
            override fun visit(opTopN: OpTopN) = opTopN.conditions.forEach { expr(it.expression) }
            override fun visit(opUnfold: OpUnfold) = expr(opUnfold.expr)
            override fun visit(opProc: OpProcedure) { opProc.args?.forEach(::expr) }
            override fun visit(opGroup: OpGroup) {
                opGroup.groupVars.exprs.values.forEach(::expr)
                opGroup.aggregators.forEach { aggregator(it.aggregator) }
            }
        })
    }

    private fun aggregator(a: Aggregator) {
        if (a.name.uppercase() in READING_AGGREGATES) found = true
        a.exprList?.forEach(::expr)
    }

    /** Every subexpression of `e`, and the algebra of each EXISTS and NOT EXISTS. */
    fun expr(e: Expr?) {
        if (e == null || found) return
        when (e) {
            is ExprFunctionOp -> {
                e.graphPattern?.let { op(it) }
                e.args.forEach(::expr)
            }
            is ExprAggregator -> aggregator(e.aggregator)
            is ExprFunction -> e.args.forEach(::expr)
            else -> {}
        }
    }
}

/** Whether `op` has MIN, MAX, AVG or GROUP_CONCAT anywhere, which ARQ reads as Jena does. */
internal fun readsErrorsIn(op: Op): Boolean = ReadingAggregates().also { it.op(op) }.found

/**
 * Why ARQ cannot answer `query` on `dsg` in `context`, or null when it can. ARQ reads
 * errors in aggregates as Jena does, so a query with MIN, MAX, AVG or GROUP_CONCAT under
 * another reading cannot fall back to it.
 */
internal fun arqCannotRead(query: Query, dsg: DatasetGraphSparkles, context: Context): String? {
    FallbackDetector.arqCannotCall(query, context, knownOf(dsg, context))?.let { return it }
    if (requiresInference(dsg, context)) return "ARQ cannot apply Sparkles query inference"
    if (!readsErrorsIn(Algebra.compile(query))) return null
    val reading = aggregateErrors(context) ?: dsg.settings().aggregateErrors().get()
    return if (reading == AggregateErrors.JENA) null else
        "ARQ reads errors in aggregates as Jena does, and the query asks for ${reading.name.lowercase()}"
}

internal fun requiresInference(dsg: DatasetGraphSparkles, context: Context): Boolean {
    val overrides = context.get<InferenceOverrides>(Sparkles.INFERENCE)
    val hasInclude = context.isDefined(Sparkles.INCLUDE_INFERRED)
    // Conflicting or incomplete requests must reach the native validator.
    if (overrides != null) {
        if (overrides.profile != null || overrides.maxDerived != null) return true
        overrides.mode?.let { return hasInclude || it != InferenceMode.OFF }
    }
    return if (hasInclude) context.isTrue(Sparkles.INCLUDE_INFERRED) else dsg.hasQueryInference()
}
