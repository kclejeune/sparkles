package io.github.kclejeune.sparkles.jena.engine

import io.github.kclejeune.sparkles.jena.DatasetGraphSparkles
import io.github.kclejeune.sparkles.jena.SparklesFallback
import io.github.kclejeune.sparkles.jena.Sparkles
import io.github.kclejeune.sparkles.jena.internal.CancelWatcher
import io.github.kclejeune.sparkles.jena.internal.PatternBatch
import io.github.kclejeune.sparkles.jena.internal.RowBatch
import io.github.kclejeune.sparkles.jena.internal.RowDecoder
import io.github.kclejeune.sparkles.jena.internal.TxnState
import io.github.kclejeune.sparkles.jena.internal.ffi.ErrorKind
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiException
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiQuery
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiSelectCursor
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiQueryKind
import io.github.kclejeune.sparkles.jena.internal.ffi.InternalException
import io.github.kclejeune.sparkles.jena.internal.ffi.QueryOpts
import io.github.kclejeune.sparkles.jena.internal.ffi.SparklesJni
import io.github.kclejeune.sparkles.jena.internal.mapError
import io.github.kclejeune.sparkles.jena.SparklesInternalException
import org.apache.jena.atlas.io.IndentedWriter
import org.apache.jena.graph.Node
import org.apache.jena.query.Query
import org.apache.jena.query.QueryCancelledException
import org.apache.jena.query.QueryExecException
import org.apache.jena.query.Syntax
import org.apache.jena.sparql.JenaTransactionException
import org.apache.jena.sparql.algebra.Algebra
import org.apache.jena.sparql.algebra.Op
import org.apache.jena.sparql.algebra.Transformer
import org.apache.jena.sparql.algebra.op.OpLabel
import org.apache.jena.sparql.algebra.op.OpTable
import org.apache.jena.sparql.algebra.AlgebraQuad
import org.apache.jena.sparql.algebra.TransformGraphRename
import org.apache.jena.sparql.core.DatasetGraph
import org.apache.jena.sparql.core.Prologue
import org.apache.jena.sparql.core.Quad
import org.apache.jena.sparql.core.Var
import org.apache.jena.sparql.engine.Plan
import org.apache.jena.sparql.engine.PlanOp
import org.apache.jena.sparql.engine.QueryEngineFactory
import org.apache.jena.sparql.engine.QueryEngineRegistry
import org.apache.jena.sparql.engine.QueryIterator
import org.apache.jena.sparql.engine.binding.Binding
import org.apache.jena.sparql.engine.binding.BindingBase
import org.apache.jena.sparql.engine.iterator.QueryIteratorBase
import org.apache.jena.sparql.engine.iterator.QueryIteratorWrapper
import org.apache.jena.sparql.engine.iterator.QueryIterPlainWrapper
import org.apache.jena.sparql.engine.main.QueryEngineMain
import org.apache.jena.sparql.engine.main.StageBuilder
import org.apache.jena.sparql.engine.binding.BindingFactory
import org.apache.jena.sparql.syntax.ElementTriplesBlock
import io.github.kclejeune.sparkles.jena.internal.GraphViewSparkles
import org.apache.jena.sparql.serializer.SerializationContext
import org.apache.jena.sparql.serializer.SerializerRegistry
import org.apache.jena.sparql.syntax.ElementGroup
import org.apache.jena.sparql.util.Context
import org.slf4j.LoggerFactory
import java.io.Writer
import java.util.concurrent.atomic.AtomicBoolean

/**
 * The query engine (P04 §3.4): a whole query runs in Sparkles' planner and executor, and
 * its solutions come back to Jena as bindings in batches. A query that uses something only
 * Java can evaluate runs in ARQ over the dataset's `find()` (§3.5).
 */
public object QueryEngineSparkles {
    private val log = LoggerFactory.getLogger(QueryEngineSparkles::class.java)

    /** The factory registered with Jena's `QueryEngineRegistry`. */
    @JvmField
    public val factory: QueryEngineFactory = Factory

    /** Register the engine with Jena (done by Jena's initialization). */
    @JvmStatic
    @Synchronized
    public fun register() {
        if (!QueryEngineRegistry.get().contains(factory)) QueryEngineRegistry.addFactory(factory)
    }

    /** Remove the engine from Jena's registry. */
    @JvmStatic
    @Synchronized
    public fun unregister() {
        QueryEngineRegistry.removeFactory(factory)
    }

    private object Factory : QueryEngineFactory {
        override fun accept(query: Query, dataset: DatasetGraph, context: Context): Boolean = dataset is DatasetGraphSparkles

        override fun create(query: Query, dataset: DatasetGraph, inputBinding: Binding, context: Context): Plan =
            plan(query, dataset as DatasetGraphSparkles, inputBinding, context)

        /** Algebra executed directly runs in ARQ in Phase 1. */
        override fun accept(op: Op, dataset: DatasetGraph, context: Context?): Boolean =
            dataset is DatasetGraphSparkles && runCatching { org.apache.jena.sparql.algebra.OpAsQuery.asQuery(op) }.isSuccess

        override fun create(op: Op, dataset: DatasetGraph, inputBinding: Binding?, context: Context?): Plan =
            plan(org.apache.jena.sparql.algebra.OpAsQuery.asQuery(op), dataset as DatasetGraphSparkles,
                inputBinding ?: org.apache.jena.sparql.engine.binding.BindingFactory.empty(), context ?: dataset.context)
    }

    private fun plan(query: Query, dsg: DatasetGraphSparkles, input: Binding, context: Context): Plan {
        context.remove(Sparkles.FALLBACK_REASON)
        DescribeSparkles.select(query, context)
        val at = context.get<Any>(Sparkles.AT)
        if (at != null && !dsg.isPinned()) {
            val view = when (at) {
                is Number -> dsg.at(at.toLong())
                else -> dsg.at(at.toString())
            }
            try {
                context.set(Sparkles.RESOLVED_AT, view.pinnedReference())
                val inner = plan(query, view, input, context)
                return PlanOp(inner.op, null, OwnedViewIterator(inner.iterator(), view, context))
            } catch (e: Throwable) {
                view.close()
                throw e
            }
        }
        val mode = fallbackMode(dsg, context)
        val reason = if (mode == SparklesFallback.ALWAYS) {
            "the fallback mode is ALWAYS"
        } else {
            FallbackDetector.check(query, context, knownOf(dsg))
        }
        if (reason != null) {
            if (mode == SparklesFallback.NEVER) {
                dsg.handle.queryFailures.incrementAndGet()
                throw QueryExecException("the query needs ARQ, and the fallback mode is NEVER: $reason")
            }
            if (mode == SparklesFallback.ALWAYS && requiresInference(dsg, context)) {
                throw QueryExecException("ARQ cannot apply Sparkles query inference")
            }
            if (mode == SparklesFallback.AUTO) {
                arqCannotRead(query, dsg, context)?.let {
                    dsg.handle.queryFailures.incrementAndGet()
                    throw QueryExecException("the query needs ARQ: $reason, but $it")
                }
            }
            context.set(Sparkles.FALLBACK_REASON, reason)
            log.debug("query runs in ARQ: {}", reason)
            dsg.handle.fallbackQueries.incrementAndGet()
            val fallbackContext = if (mode == SparklesFallback.AUTO && !query.hasDatasetDescription() &&
                !unionDefaultGraph(dsg, context) && FallbackDetector.hooks(context) == null
            ) batchContext(dsg, context) else context
            return arqPlan(query, dsg, input, fallbackContext)
        }
        if (mode == SparklesFallback.AUTO && query.isDescribeType && query.queryPattern == null) {
            // DESCRIBE of named resources alone has one empty solution to find, and the
            // DESCRIBE handler asks Sparkles for the descriptions in one query
            dsg.handle.nativeQueries.incrementAndGet()
            return QueryEngineMain(query, dsg, input, context).plan
        }
        if (mode == SparklesFallback.AUTO && SmallQueries.route(query, dsg, context, input)) {
            context.set(Sparkles.FALLBACK_REASON, "the query fits the small-query find limit")
            dsg.handle.smallQueries.incrementAndGet()
            val local = if (input.isEmpty && !unionDefaultGraph(dsg, context) &&
                SparklesJni.QUERY && SparklesJni.directFind && FallbackDetector.hooks(context) == null
            ) starContext(dsg, context) else context
            // GROUP BY can drain the entire stage on its first pull. Bind the
            // final ARQ iterator to the read that opened the plan as well.
            val txn = dsg.txn()
            val inner = arqPlan(query, dsg, input, local)
            val rows = SmallQueryIterator(inner.iterator(), txn, Context.getCancelSignal(local))
            return PlanOp(inner.op, inner, rows)
        }
        dsg.handle.nativeQueries.incrementAndGet()
        val text = sparklesText(query)
        val opts = requestOptions(dsg, context, input.takeUnless { it.isEmpty })
        val iter = QueryIterSparkles(dsg, query, text, opts, input, context, mode)
        return PlanOp(OpLabel.create("sparkles", OpTable.unit()), null, iter)
    }

    // Leave all algebra around the BGP to ARQ. Each unbound object
    // must introduce a fresh variable, so the join is a Cartesian product.
    private fun starContext(dsg: DatasetGraphSparkles, original: Context): Context {
        val context = original.copy()
        val standard = StageBuilder.chooseStageGenerator(original)
        StageBuilder.setGenerator(context) stage@{ pattern, input, exec ->
            val graph = exec.activeGraph as? GraphViewSparkles
            if (!input.isJoinIdentity || graph == null || graph.dataset !== dsg ||
                !Quad.isDefaultGraph(graph.graphName) || pattern.size() !in 1..8
            ) return@stage standard.execute(pattern, input, exec)
            val vars = LinkedHashSet<Var>()
            val request = PatternBatch(pattern.size())
            for (t in pattern.list) {
                val obj = t.`object`
                if (!t.subject.isURI || !t.predicate.isURI ||
                    !(obj.isURI || obj.isLiteral || (Var.isNamedVar(obj) && vars.add(Var.alloc(obj))))
                ) return@stage standard.execute(pattern, input, exec)
                request.add(Quad.defaultGraphIRI, t.subject, t.predicate, if (obj.isVariable) null else obj)
            }
            val txn = dsg.txn()
            val signal = Context.getCancelSignal(exec.context)
            checkSmallQuery(txn, signal)
            val bytes = dsg.source().executeOneShot(request.toByteArray())
            checkSmallQuery(txn, signal)
            if (bytes == null) return@stage standard.execute(pattern, input, exec)
            input.close()
            val decoder = RowDecoder()
            val batch = decoder.decode(bytes)
            val names = vars.toTypedArray()
            val index = BindingSparkles.indexOf(names)
            val nodes = decoder.nodes()
            // Decoding the frame does not detach the query from its transaction.
            // Recheck even when next() follows an earlier successful hasNext().
            val answers = object : Iterator<Binding> {
                private var row = 0
                override fun hasNext(): Boolean {
                    checkSmallQuery(txn, signal)
                    return row < batch.rows
                }
                override fun next(): Binding {
                    if (!hasNext()) throw NoSuchElementException()
                    return BindingSparkles(null, names, index, nodes, batch.cells, row++ * names.size)
                }
            }
            QueryIterPlainWrapper.create(answers, exec)
        }
        return context
    }

    // Only an unbound root on the original default graph can be replaced
    // wholesale. ARQ still owns the surrounding filters, Java functions,
    // joins with non-identity inputs and any user-installed stage.
    private fun batchContext(dsg: DatasetGraphSparkles, original: Context): Context {
        val context = original.copy()
        val standard = StageBuilder.chooseStageGenerator(original)
        StageBuilder.setGenerator(context) { pattern, input, exec ->
            val graph = exec.activeGraph as? GraphViewSparkles
            if (!input.isJoinIdentity || pattern.size() < 2 || graph == null ||
                graph.dataset !== dsg || !Quad.isDefaultGraph(graph.graphName) ||
                pattern.list.any { t ->
                    listOf(t.subject, t.predicate, t.`object`).any { n ->
                        n.isBlank || n.isTripleTerm || (n.isVariable && !Var.isNamedVar(n))
                    }
                }
            ) {
                standard.execute(pattern, input, exec)
            } else {
                val q = Query().apply {
                    setQuerySelectType()
                    setQueryResultStar(true)
                    queryPattern = ElementTriplesBlock(pattern)
                }
                if (FallbackDetector.check(q, original, knownOf(dsg)) != null) {
                    standard.execute(pattern, input, exec)
                } else {
                    input.close()
                    QueryIterSparkles(
                        dsg, q, sparklesText(q), requestOptions(dsg, original, null),
                        BindingFactory.empty(), exec.context, SparklesFallback.NEVER,
                    )
                }
            }
        }
        return context
    }

    /** ARQ's plan for the query, with the union default graph when the request has it. */
    internal fun arqPlan(query: Query, dsg: DatasetGraphSparkles, input: Binding, context: Context): Plan {
        if (!unionDefaultGraph(dsg, context)) return QueryEngineMain(query, dsg, input, context).plan
        // as QueryEngineTDB does: quads, with the default graph renamed to the union graph
        var op = Algebra.compile(query)
        op = AlgebraQuad.quadize(op)
        op = Transformer.transform(TransformGraphRename(Quad.defaultGraphNodeGenerated, Quad.unionGraph), op)
        return QueryEngineMain(op, dsg, input, context).plan
    }

    /**
     * The text Sparkles runs. SELECT and ASK run as they are, and an ASK whose answer is
     * true gives Jena one empty solution. Jena applies the CONSTRUCT template and runs the
     * DESCRIBE handlers itself, so those forms become a SELECT.
     */
    internal fun sparklesText(query: Query): String {
        if (query.isSelectType || query.isAskType) return serialize(query)
        val q = query.cloneQuery()
        q.setQuerySelectType()
        q.setQueryResultStar(true)
        if (q.queryPattern == null) q.queryPattern = ElementGroup()
        return serialize(q)
    }

    /**
     * The query as ARQ syntax. Jena's `Query.serialize` tries to write each IRI relative to
     * the query's base, which costs two IRI parses per IRI. The parser has already made
     * every IRI absolute, and the base it used is Jena's system base unless the query set
     * one with `BASE`. Only then does the text need the base, and only then is it used.
     */
    private fun serialize(query: Query): String {
        if (query.explicitlySetBaseURI()) return query.serialize(Syntax.syntaxARQ)
        val out = TextBuffer()
        val factory = SerializerRegistry.get().getQuerySerializerFactory(Syntax.syntaxARQ)
        query.visit(factory.create(Syntax.syntaxARQ, Prologue(query.prefixMapping), out))
        return out.text()
    }
}

/**
 * What Jena's `IndentedLineBuffer` does, over a `StringBuilder`. `IndentedLineBuffer` writes
 * each character through a `StringWriter`, whose `StringBuffer` takes a lock for every
 * character and grows from 16 characters, and that took about a third of the time of
 * writing a small query.
 */
// Jena 6 deprecates the IndentedWriter(Writer, Boolean) constructor, which this class needs
// to write to its own Writer. The library builds against Jena 5 and 6 with warnings as
// errors, so the warning is suppressed here rather than the constructor replaced.
@Suppress("DEPRECATION")
private class TextBuffer private constructor(private val sink: BuilderWriter) : IndentedWriter(sink, false) {
    constructor() : this(BuilderWriter())

    fun text(): String {
        flush()
        return sink.text.toString()
    }
}

private class BuilderWriter : Writer() {
    val text = StringBuilder(1024)

    override fun write(c: Int) {
        text.append(c.toChar())
    }

    override fun write(cbuf: CharArray, off: Int, len: Int) {
        text.append(cbuf, off, len)
    }

    override fun write(str: String, off: Int, len: Int) {
        text.append(str, off, off + len)
    }

    override fun flush() {}

    override fun close() {}
}

/**
 * The solutions of a query run in Sparkles. The query is prepared when the iterator is
 * made and runs when Jena first asks for a binding, which is when Jena's first timeout
 * starts counting. A syntax error or `Unsupported` from Sparkles before any row replaces
 * it with ARQ's plan for the same query (the late check of P04 §3.5).
 */
internal class QueryIterSparkles(
    private val dsg: DatasetGraphSparkles,
    private val query: Query,
    text: String,
    opts: QueryOpts,
    input: Binding,
    private val context: Context,
    private val mode: SparklesFallback,
) : QueryIteratorBase(Context.getCancelSignal(context)) {
    private val input: Binding = input
    private val cancelSignal = Context.getCancelSignal(context)
    private val parent: Binding? = input.takeUnless { it.isEmpty }
    // requestCancel reads these three from Jena's timeout or abort thread while the
    // iterator's own thread opens and releases them, so their writes must be visible.
    @Volatile private var ffiQuery: FfiQuery? = dsg.source().prepareQuery(text, opts)
    /** The transaction the query runs in, after whose end the iterator refuses to read. */
    private val txn = dsg.txn()
    @Volatile private var cursor: FfiSelectCursor? = null
    private var started = false
    @Volatile private var done = false
    @Volatile private var closed = false
    private val failureRecorded = java.util.concurrent.atomic.AtomicBoolean(false)

    private fun recordFailure() {
        if (failureRecorded.compareAndSet(false, true)) {
            dsg.handle.queryFailures.incrementAndGet()
        }
    }
    /**
     * The prepared query holds no rows: its eager result reported `done`, which frees them
     * natively, or a cursor holds them. Its `release` is then skipped. A cursor's own
     * `release` always runs, because it also records the cursor's final statistics.
     */
    private var drained = false
    @Volatile private var delegate: QueryIterator? = null
    private val decoder = RowDecoder()
    private var frames: SparklesJni.Frames? = null
    private var batch: RowBatch? = null
    /** The decoder's terms when [batch] was decoded, which the batch's bindings resolve their cells with. */
    private var nodes: Array<Node?> = NO_NODES
    private var row = 0
    private var vars: Array<Var> = emptyArray()
    /** The column of each variable, shared by every row, when a row has more than a few. */
    private var varIndex: Map<Var, Int>? = null

    private fun setVars(names: List<String>) {
        vars = names.map { Var.alloc(it) }.toTypedArray()
        varIndex = BindingSparkles.indexOf(vars)
    }

    private fun setBatch(bytes: ByteArray) {
        batch = decoder.decode(bytes)
        nodes = decoder.nodes()
        row = 0
    }

    private fun drainQueryNanos(q: FfiQuery?) {
        if (q != null) dsg.handle.queryTimeNanos.addAndGet(q.takeNativeNanos().toLong())
    }

    private fun drainCursorNanos(c: FfiSelectCursor?) {
        if (c != null) dsg.handle.queryTimeNanos.addAndGet(c.takeNativeNanos().toLong())
    }

    private fun start() {
        started = true
        val q = ffiQuery ?: return
        // Unset is automatic execution, true is a cursor for every plan, and false is
        // eager execution. An ASK has one boolean to return, which needs no cursor.
        val streaming = context.get<Boolean>(Sparkles.STREAMING_EXECUTION)
        if (streaming == true && !query.isAskType) {
            startCursor(q)
            return
        }
        CancelWatcher.watch(q, cancelSignal)
        val timed = try {
            SparklesJni.executeTimed(q, FIRST_ROWS, auto = streaming == null)
        } catch (e: FfiException.Engine) {
            drainQueryNanos(q)
            if (e.kind == ErrorKind.SPARQL_SYNTAX || e.kind == ErrorKind.UNSUPPORTED) {
                fallBack(e.detail)
                return
            }
            recordFailure()
            release()
            throw mapError(e)
        } catch (e: InternalException) {
            drainQueryNanos(q)
            recordFailure()
            release()
            throw SparklesInternalException("Internal", e.message ?: "a failure in the native library")
        } finally {
            CancelWatcher.unwatch(q)
        }
        dsg.handle.queryTimeNanos.addAndGet(timed.nativeNanos.toLong())
        val e = timed.execution
        setVars(e.variables)
        if (e.kind == FfiQueryKind.ASK) {
            done = true
            drained = true
            release()
            // true is one solution that binds nothing, which is how Jena reads an ASK
            if (e.boolean) batch = RowBatch(1, 0, IntArray(0))
            return
        }
        setBatch(e.batch)
        if (e.done) {
            done = true
            drained = true
            release()
        }
    }

    private fun startCursor(q: FfiQuery) {
        val allowMaterialization = context.get<Boolean>(Sparkles.STREAMING_STRICT) != true
        CancelWatcher.watch(q, cancelSignal)
        val first = try {
            val c = q.openCursor(4096u, 1048576uL, allowMaterialization)
            drainQueryNanos(q)
            cursor = c
            // the rows are the cursor's, so the prepared query holds none to release
            drained = true
            setVars(c.variables())
            SparklesJni.nextBatchTimed(c, FIRST_ROWS)
        } catch (e: FfiException.Engine) {
            drainCursorNanos(cursor)
            drainQueryNanos(q)
            if (e.kind == ErrorKind.SPARQL_SYNTAX || e.kind == ErrorKind.UNSUPPORTED) {
                fallBack(e.detail)
                return
            }
            recordFailure()
            release()
            throw mapError(e)
        } catch (e: InternalException) {
            drainCursorNanos(cursor)
            drainQueryNanos(q)
            recordFailure()
            release()
            throw SparklesInternalException("Internal", e.message ?: "a failure in the native library")
        } finally {
            CancelWatcher.unwatch(q)
        }
        dsg.handle.queryTimeNanos.addAndGet(first.nativeNanos)
        setBatch(first.batch)
        if (first.done) {
            done = true
            release()
        }
    }

    private fun fallBack(why: String) {
        release()
        if (mode == SparklesFallback.NEVER) {
            recordFailure()
            throw QueryExecException("Sparkles cannot run the query, and the fallback mode is NEVER: $why")
        }
        arqCannotRead(query, dsg, context)?.let {
            recordFailure()
            throw QueryExecException("Sparkles cannot run the query: $why, and $it")
        }
        context.set(Sparkles.FALLBACK_REASON, why)
        LOG.debug("query runs in ARQ after Sparkles refused it: {}", why)
        dsg.handle.nativeQueries.decrementAndGet()
        dsg.handle.fallbackQueries.incrementAndGet()
        delegate = QueryEngineSparkles.arqPlan(query, dsg, input, context).iterator()
    }

    private fun fetch(): Boolean {
        if (done) return false
        val q = ffiQuery ?: return false
        val c = cursor
        // an automatic query can be streaming, and then its batches run the query
        CancelWatcher.watch(q, cancelSignal)
        val b = try {
            // one native call reads the batch and takes its native time
            if (SparklesJni.directQuery) {
                val scratch = frames ?: SparklesJni.Frames().also { frames = it }
                scratch.query(q, c, LATER_ROWS) {
                    batch = decoder.decode(it)
                    nodes = decoder.nodes()
                    row = 0
                }
            } else if (c != null) {
                SparklesJni.nextBatchTimed(c, LATER_ROWS)
            } else {
                SparklesJni.nextBatchTimed(q, LATER_ROWS)
            }
        } catch (e: FfiException.Engine) {
            drainCursorNanos(c)
            drainQueryNanos(q)
            recordFailure()
            release()
            throw mapError(e)
        } catch (e: InternalException) {
            drainCursorNanos(c)
            drainQueryNanos(q)
            recordFailure()
            release()
            throw SparklesInternalException("Internal", e.message ?: "a failure in the native library")
        } finally {
            CancelWatcher.unwatch(q)
        }
        dsg.handle.queryTimeNanos.addAndGet(b.nativeNanos)
        if (b.batch.isNotEmpty()) setBatch(b.batch)
        if (b.done) {
            done = true
            drained = true
            release()
        }
        return batch!!.rows > 0
    }

    override fun hasNextBinding(): Boolean {
        if (txn != null && !txn.active) {
            closeIterator()
            throw JenaTransactionException("the transaction of this query has ended")
        }
        if (Thread.currentThread().isInterrupted) {
            requestCancel()
            closeIterator()
            throw org.apache.jena.query.QueryCancelledException()
        }
        if (!started) start()
        delegate?.let { return it.hasNext() }
        val b = batch ?: return false
        if (row < b.rows) return true
        return fetch()
    }

    override fun moveToNextBinding(): Binding {
        delegate?.let { return it.nextBinding() }
        val b = batch!!
        val base = row * b.columns
        row++
        return BindingSparkles(parent, vars, varIndex, nodes, b.cells, base)
    }

    private fun release() {
        frames = null
        cursor?.let {
            it.release()
            it.close()
        }
        cursor = null
        ffiQuery?.let {
            if (!drained) it.release()
            it.close()
        }
        ffiQuery = null
    }

    override fun closeIterator() {
        closed = true
        batch = null
        nodes = NO_NODES
        decoder.clear()
        try {
            delegate?.close()
        } finally {
            release()
        }
    }

    /**
     * Runs on Jena's timeout or abort thread and can race [release] on the iterator's own
     * thread. A native object that was closed meanwhile throws `IllegalStateException`
     * from its call counter, which means its query already finished, so there is nothing
     * left to cancel and the exception is not the caller's.
     */
    override fun requestCancel() {
        if (!done && !closed) recordFailure()
        delegate?.cancel()
        cancelNative { cursor?.cancel() }
        cancelNative { ffiQuery?.cancel() }
    }

    private inline fun cancelNative(cancel: () -> Unit) {
        try {
            cancel()
        } catch (_: IllegalStateException) {
            // released on the iterator's thread since the field was read
        }
    }

    override fun output(out: IndentedWriter, sCxt: SerializationContext?) {
        out.print("QueryIterSparkles")
    }

    private companion object {
        val LOG = LoggerFactory.getLogger(QueryIterSparkles::class.java)
        const val FIRST_ROWS = 256
        const val LATER_ROWS = 8192
        val NO_NODES: Array<Node?> = arrayOfNulls(0)
    }
}

/**
 * A solution from Sparkles: the result's variables and the row's cells in its batch,
 * which name terms of the decoder's table as `nodes` held it when the batch was decoded
 * (0 is unbound). The row's nodes are looked up when they are read, so a row makes no
 * array of its own. A result with more than [LINEAR_VARS] variables finds a variable's
 * column in `index`, which its rows share. A binding keeps its whole batch's cells and
 * the table reachable while it lives, which costs memory only when an application keeps
 * bindings after reading past their batch.
 */
internal class BindingSparkles(
    parent: Binding?,
    private val vars: Array<Var>,
    private val index: Map<Var, Int>?,
    private val nodes: Array<Node?>,
    private val cells: IntArray,
    private val base: Int,
) : BindingBase(parent) {
    private fun node(i: Int): Node? {
        val c = cells[base + i]
        return if (c == 0) null else nodes[c - 1]
    }

    private fun index(v: Var): Int {
        val index = index
        if (index != null) return index[v] ?: -1
        for (i in vars.indices) if (vars[i] == v) return i
        return -1
    }

    override fun vars1(): MutableIterator<Var> = object : MutableIterator<Var> {
        private var i = advance(0)

        private fun advance(from: Int): Int {
            var j = from
            while (j < vars.size && cells[base + j] == 0) j++
            return j
        }

        override fun hasNext(): Boolean = i < vars.size

        override fun next(): Var {
            if (i >= vars.size) throw NoSuchElementException()
            val v = vars[i]
            i = advance(i + 1)
            return v
        }

        override fun remove() = throw UnsupportedOperationException()
    }

    override fun size1(): Int {
        var n = 0
        for (i in vars.indices) if (cells[base + i] != 0) n++
        return n
    }

    override fun isEmpty1(): Boolean {
        for (i in vars.indices) if (cells[base + i] != 0) return false
        return true
    }

    override fun contains1(v: Var): Boolean {
        val i = index(v)
        return i >= 0 && cells[base + i] != 0
    }

    override fun get1(v: Var): Node? {
        val i = index(v)
        return if (i >= 0) node(i) else null
    }

    override fun detachWithOriginalParent(): Binding = detachWithNewParent(parent)

    override fun detachWithNewParent(newParent: Binding?): Binding {
        // A retained row must not retain the other rows or their entire term table.
        val builder = org.apache.jena.sparql.engine.binding.BindingBuilder.create(newParent)
        for (i in vars.indices) node(i)?.let { builder.add(vars[i], it) }
        return builder.build()
    }

    internal companion object {
        /** The variables a row looks for by a linear scan, which beats a map lookup. */
        const val LINEAR_VARS = 4

        /** The shared column index of a result's variables, or `null` when a scan suffices. */
        fun indexOf(vars: Array<Var>): Map<Var, Int>? {
            if (vars.size <= LINEAR_VARS) return null
            val m = HashMap<Var, Int>(vars.size * 2)
            // the first column of a repeated name wins, as the scan's does
            for (i in vars.indices.reversed()) m[vars[i]] = i
            return m
        }
    }
}

private fun checkSmallQuery(txn: TxnState?, signal: AtomicBoolean?) {
    if (txn != null && !txn.active) {
        throw JenaTransactionException("the transaction of this query has ended")
    }
    if (Thread.currentThread().isInterrupted || signal?.get() == true) {
        throw QueryCancelledException()
    }
}

/** QueryIteratorWrapper forwards close and cancel to the complete ARQ pipeline. */
private class SmallQueryIterator(
    delegate: QueryIterator,
    private val txn: TxnState?,
    private val signal: AtomicBoolean?,
) : QueryIteratorWrapper(delegate) {
    override fun hasNextBinding(): Boolean = guarded { iterator.hasNext() }
    override fun moveToNextBinding(): Binding = guarded { iterator.nextBinding() }

    private inline fun <T> guarded(pull: () -> T): T = try {
        checkSmallQuery(txn, signal)
        pull().also { checkSmallQuery(txn, signal) }
    } catch (e: Throwable) {
        try {
            if (e is QueryCancelledException) cancel()
        } finally {
            close()
        }
        throw e
    }
}

/** Releases a historical request view on completion, failure or cancellation. */
private class OwnedViewIterator(
    private val delegate: QueryIterator,
    private val owner: DatasetGraphSparkles,
    context: Context,
) : QueryIteratorBase(Context.getCancelSignal(context)) {
    override fun hasNextBinding(): Boolean = try {
        delegate.hasNext().also { if (!it) closeIterator() }
    } catch (e: Throwable) { closeIterator(); throw e }
    override fun moveToNextBinding(): Binding = delegate.nextBinding()
    override fun closeIterator() { try { delegate.close() } finally { owner.close() } }
    override fun requestCancel() { delegate.cancel() }
    override fun output(out: IndentedWriter, sCxt: SerializationContext?) { out.print("HistoricalSparkles") }
}
