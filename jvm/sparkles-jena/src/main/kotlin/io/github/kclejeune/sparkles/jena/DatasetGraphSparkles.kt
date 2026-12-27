package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.internal.CancelWatcher
import io.github.kclejeune.sparkles.jena.internal.GraphViewSparkles
import io.github.kclejeune.sparkles.jena.internal.CallbackScope
import io.github.kclejeune.sparkles.jena.internal.Handle
import io.github.kclejeune.sparkles.jena.internal.LoadInput
import io.github.kclejeune.sparkles.jena.internal.NodeIds
import io.github.kclejeune.sparkles.jena.internal.PatternBatch
import io.github.kclejeune.sparkles.jena.internal.PrefixMapSparkles
import io.github.kclejeune.sparkles.jena.internal.QuadIter
import io.github.kclejeune.sparkles.jena.internal.Registry
import io.github.kclejeune.sparkles.jena.internal.Source
import io.github.kclejeune.sparkles.jena.internal.Tag
import io.github.kclejeune.sparkles.jena.internal.TxnState
import io.github.kclejeune.sparkles.jena.internal.FIRST_FIND_ROWS
import io.github.kclejeune.sparkles.jena.internal.WRITE_BATCH_OPS
import io.github.kclejeune.sparkles.jena.internal.decodeColumn
import io.github.kclejeune.sparkles.jena.internal.encodePattern
import io.github.kclejeune.sparkles.jena.internal.withPattern
import io.github.kclejeune.sparkles.jena.internal.ffi
import io.github.kclejeune.sparkles.jena.internal.ffi.QueryOpts
import io.github.kclejeune.sparkles.jena.internal.toInfo
import io.github.kclejeune.sparkles.jena.internal.toReceipt
import org.apache.jena.graph.Graph
import org.apache.jena.graph.Node
import org.apache.jena.graph.Triple
import org.apache.jena.query.QueryCancelledException
import org.apache.jena.query.ReadWrite
import org.apache.jena.query.TxnType
import org.apache.jena.riot.Lang
import org.apache.jena.riot.system.PrefixMap
import org.apache.jena.shared.AddDeniedException
import org.apache.jena.shared.DeleteDeniedException
import org.apache.jena.sparql.JenaTransactionException
import io.github.kclejeune.sparkles.jena.internal.DatasetGraphFindCompatibility
import org.apache.jena.sparql.core.Quad
import org.apache.jena.sparql.core.Transactional.Promote
import org.apache.jena.sparql.util.Context
import java.io.InputStream
import java.io.OutputStream
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiReadTxn
import io.github.kclejeune.sparkles.jena.internal.ffi.SparklesJni
import java.nio.file.FileSystems
import java.nio.file.Files
import java.nio.file.Path

/**
 * A Jena `DatasetGraph` backed by a Sparkles database (P04 §3). Open one with
 * [SparklesDatasets].
 *
 * Reads outside a transaction each read the newest commit. Writes need a write
 * transaction, unless the dataset was opened with [SparklesOptions.autocommit]. Queries and
 * updates through Jena's `QueryExecution` and `UpdateExec` run in Sparkles' engine when
 * they can, and in ARQ over `find()` when they use something only Java can evaluate.
 */
public class DatasetGraphSparkles internal constructor(
    internal val handle: Handle,
    /** the options this dataset was opened with */
    public val options: SparklesOptions,
    private val pinned: FfiReadTxn? = null,
    /**
     * The counts of the job records that [cloneToMemory] or [SparklesCatalog.cloneDataset]
     * copied into this dataset with `jobs`, or null for any other dataset
     */
    public val clonedJobs: ClonedJobs? = null,
) : DatasetGraphFindCompatibility(), AutoCloseable {
    @Volatile
    private var closed = false

    private val prefixMap = PrefixMapSparkles(handle)

    init {
        if (options.unionDefaultGraph) context.set(Sparkles.UNION_DEFAULT_GRAPH, true)
    }

    internal fun checkOpen() {
        if (closed) throw SparklesInvalidException("Closed", "the dataset is closed")
        handle.checkOpen()
    }

    /**
     * Where this dataset keeps each thread's transaction. Live datasets on one native handle
     * share the handle's slot, so that every alias sees the thread's transaction. A pinned
     * historical view has a slot of its own, because its read transaction is on another
     * snapshot and must not change what the live dataset reads or writes.
     */
    private val txns: ThreadLocal<TxnState?> = if (pinned == null) handle.txns else ThreadLocal()

    internal fun txn(): TxnState? {
        val t = txns.get() ?: return null
        if (t.depth < CallbackScope.depth()) throw CallbackScope.refuse()
        return t
    }

    /** What reads run on for this thread: its transaction, or the head snapshot. */
    internal fun source(): Source {
        checkOpen()
        pinned?.let { return Source.Read(it) }
        val t = txn() ?: return Source.Head(handle.ffi)
        val w = t.write
        if (w != null) {
            t.flush()
            return Source.Write(w)
        }
        return Source.Read(t.read ?: throw JenaTransactionException("the transaction has ended"))
    }

    // ------------------------------------------------------------------- reads ----

    internal fun findQuads(g: Node?, s: Node?, p: Node?, o: Node?, namedOnly: Boolean): QuadIter {
        val src = source()
        val first = withPattern(g, s, p, o) { b, n ->
            if (namedOnly) src.findNamed(b, n, FIRST_FIND_ROWS) else src.find(b, n, FIRST_FIND_ROWS)
        }
        return QuadIter(first, txn(), g != null && Quad.isUnionGraph(g), namedOnly)
    }

    internal fun countQuads(g: Node?, s: Node?, p: Node?, o: Node?): Long {
        val src = source()
        return withPattern(g, s, p, o) { b, n -> src.count(b, n) }
    }

    override fun find(g: Node?, s: Node?, p: Node?, o: Node?): MutableIterator<Quad> =
        findQuads(g, s, p, o, namedOnly = false)

    override fun findNG(g: Node?, s: Node?, p: Node?, o: Node?): MutableIterator<Quad> =
        if (isWildcard(g)) findQuads(null, s, p, o, namedOnly = true) else findQuads(g, s, p, o, namedOnly = false)

    override fun findInDftGraph(s: Node?, p: Node?, o: Node?): MutableIterator<Quad> = findQuads(Quad.defaultGraphIRI, s, p, o, namedOnly = false)
    override fun findInSpecificNamedGraph(g: Node, s: Node?, p: Node?, o: Node?): MutableIterator<Quad> = findQuads(g, s, p, o, namedOnly = false)
    override fun findInAnyNamedGraphs(s: Node?, p: Node?, o: Node?): MutableIterator<Quad> = findQuads(null, s, p, o, namedOnly = true)

    override fun contains(g: Node?, s: Node?, p: Node?, o: Node?): Boolean =
        NodeIds.contains(source(), g, s, p, o)

    override fun contains(quad: Quad): Boolean = contains(quad.graph, quad.subject, quad.predicate, quad.`object`)

    /**
     * Whether each quad is in the dataset, in the order given: element `i` of the answer
     * is what `contains` returns for the quad at position `i`. The quads cross into the
     * engine in bounded batches. All batches use the same read, including outside a transaction.
     */
    public fun containsAll(quads: Collection<Quad>): BooleanArray = probe(quads) { batch, q ->
        batch.add(q.graph, q.subject, q.predicate, q.`object`)
    }

    /** [containsAll] for the triples of one graph, as `getGraph(graph).contains` answers each. */
    public fun containsAll(graph: Node, triples: Collection<Triple>): BooleanArray = probe(triples) { batch, t ->
        batch.add(graph, t.subject, t.predicate, t.`object`)
    }

    private inline fun <T> probe(items: Collection<T>, add: (PatternBatch, T) -> Unit): BooleanArray {
        checkOpen()
        if (items.isEmpty()) return BooleanArray(0)
        val answers = BooleanArray(items.size)
        val transaction = txn()
        var src = source()
        var read: FfiReadTxn? = null
        var probes: io.github.kclejeune.sparkles.jena.internal.ffi.FfiProbes? = null
        try {
            val iterator = items.iterator()
            var offset = 0
            while (iterator.hasNext()) {
                val batch = PatternBatch(answers.size - offset, options.termCacheSize)
                var count = 0
                do {
                    if (Thread.currentThread().isInterrupted) throw QueryCancelledException()
                    add(batch, iterator.next())
                    count++
                } while (count < WRITE_BATCH_OPS && !batch.full && iterator.hasNext())
                if (transaction !== txn() || transaction?.active == false) {
                    throw JenaTransactionException("the transaction changed during a probe")
                }
                // Keep the single-call fast path when the whole request fits.
                if (src is Source.Head && offset + count < answers.size) {
                    read = ffi { SparklesJni.beginRead(handle.ffi) }
                    src = Source.Read(read)
                }
                // A collection callback can change a live writer between batches, even
                // though its transaction identity stays the same.
                if (src is Source.Write && probes == null && offset + count < answers.size) {
                    probes = ffi { transaction!!.writeOrThrow().pinProbes() }
                }
                val patterns = batch.toByteArray()
                val found = probes?.let { ffi { it.containsAll(patterns) } } ?: src.containsAll(patterns)
                check(found.size == count) { "the engine answered ${found.size} of $count probes" }
                for (answer in found) answers[offset++] = answer != 0.toByte()
            }
            check(offset == answers.size) { "the collection changed during a probe" }
            return answers
        } finally {
            probes?.close()
            read?.close()
        }
    }

    override fun isEmpty(): Boolean = !contains(null, null, null, null)

    /** The number of named graphs, as Jena's `DatasetGraph.size` means. */
    override fun size(): Long = graphNames().size.toLong()

    private fun graphNames(): List<Node> = decodeColumn(source().graphNames())

    override fun listGraphNodes(): MutableIterator<Node> = graphNames().toMutableList().iterator()

    override fun containsGraph(graphNode: Node): Boolean {
        if (Quad.isDefaultGraph(graphNode) || Quad.isUnionGraph(graphNode)) return true
        return contains(graphNode, Node.ANY, Node.ANY, Node.ANY)
    }

    override fun getDefaultGraph(): Graph = GraphViewSparkles(this, Quad.defaultGraphNodeGenerated)

    override fun getUnionGraph(): Graph = GraphViewSparkles(this, Quad.unionGraph)

    override fun getGraph(graphNode: Node): Graph = when {
        Quad.isDefaultGraph(graphNode) -> getDefaultGraph()
        Quad.isUnionGraph(graphNode) -> getUnionGraph()
        else -> GraphViewSparkles(this, graphNode)
    }

    override fun prefixes(): PrefixMap = prefixMap

    override fun getContext(): Context = super.getContext()

    // ------------------------------------------------------------------ writes ----

    /** Run a write: in the thread's transaction, promoting it if it may, or on its own. */
    private inline fun mutate(op: (TxnState) -> Unit) {
        checkOpen()
        val t = txn()
        if (t == null) {
            if (!options.autocommit) {
                throw JenaTransactionException("Not in a write transaction (see SparklesOptions.autocommit)")
            }
            begin(TxnType.WRITE)
            try {
                op(txn()!!)
                commit()
            } finally {
                end()
            }
            return
        }
        op(writeState(t))
    }

    /** The thread's transaction as a write transaction, promoting a `READ_PROMOTE` one. */
    internal fun writeState(t: TxnState): TxnState {
        if (t.mode == ReadWrite.WRITE) return t
        if (t.type == TxnType.READ) throw JenaTransactionException("Not in a write transaction: the transaction is READ")
        val mode = if (t.type == TxnType.READ_COMMITTED_PROMOTE) Promote.READ_COMMITTED else Promote.ISOLATED
        if (!promoteState(t, mode)) {
            throw JenaTransactionException("Can't promote the transaction: a commit has landed since it began")
        }
        return t
    }

    /** The thread's write transaction for an operation that needs one (updates). */
    internal fun writeTxnForRequest(): TxnState? {
        checkOpen()
        val t = txn() ?: return null
        return writeState(t)
    }

    /**
     * Run SPARQL Update text in the thread's write transaction. Native errors are not
     * mapped, so that the update engine can fall back on a syntax error.
     */
    internal fun nativeUpdate(text: String, opts: QueryOpts) {
        val t = writeTxnForRequest() ?: throw JenaTransactionException("Not in a write transaction")
        t.flush()
        t.write!!.update(text, opts)
    }

    override fun add(quad: Quad): Unit = add(quad.graph, quad.subject, quad.predicate, quad.`object`)

    override fun delete(quad: Quad): Unit = delete(quad.graph, quad.subject, quad.predicate, quad.`object`)

    override fun add(g: Node?, s: Node, p: Node, o: Node) {
        if (g != null && Quad.isUnionGraph(g)) throw AddDeniedException("Can't add to the union graph")
        mutate { it.addOp(Tag.OP_ADD, graphOrDefault(g), s, p, o) }
    }

    override fun delete(g: Node?, s: Node, p: Node, o: Node) {
        if (g != null && Quad.isUnionGraph(g)) throw DeleteDeniedException("Can't remove from the union graph")
        mutate { it.addOp(Tag.OP_DELETE, graphOrDefault(g), s, p, o) }
    }

    private fun graphOrDefault(g: Node?): Node = if (g == null || g === Quad.tripleInQuad) Quad.defaultGraphIRI else g

    /** One native call: the matches are never sent to Java. */
    override fun deleteAny(g: Node?, s: Node?, p: Node?, o: Node?) {
        if (g != null && Quad.isUnionGraph(g)) throw DeleteDeniedException("Can't remove from the union graph")
        mutate {
            it.flush()
            val w = it.write!!
            ffi { w.removeMatching(encodePattern(g, s, p, o)) }
        }
    }

    override fun clear(): Unit = deleteAny(Node.ANY, Node.ANY, Node.ANY, Node.ANY)

    override fun addGraph(graphName: Node, graph: Graph) {
        mutate { t ->
            val g = graphOrDefault(graphName)
            val it = graph.find()
            try {
                while (it.hasNext()) {
                    val tr = it.next()
                    t.addOp(Tag.OP_ADD, g, tr.subject, tr.predicate, tr.`object`)
                }
            } finally {
                it.close()
            }
        }
        graph.prefixMapping.nsPrefixMap.forEach { (p, u) -> prefixMap.add(p, u) }
    }

    override fun removeGraph(graphName: Node): Unit = deleteAny(graphName, Node.ANY, Node.ANY, Node.ANY)

    // ------------------------------------------------------------ transactions ----

    override fun supportsTransactions(): Boolean = true

    override fun supportsTransactionAbort(): Boolean = true

    override fun begin(type: TxnType) {
        checkOpen()
        handle.checkNoSink()
        if (txn() != null) throw JenaTransactionException("Currently in an active transaction")
        if (type != TxnType.READ && pinned != null) throw JenaTransactionException("historical views are read-only")
        val t = TxnState(handle, type)
        if (type == TxnType.WRITE) {
            val w = ffi { handle.ffi.beginWrite(null, true) }
                ?: throw JenaTransactionException("the write transaction did not start")
            t.write = w
            handle.openWrites.add(t)
        } else {
            val r = pinned?.fork() ?: ffi { SparklesJni.beginRead(handle.ffi) }
            t.read = r
            if (type != TxnType.READ) t.baseSeq = r.commitSeq().toLong()
        }
        txns.set(t)
    }

    override fun begin(readWrite: ReadWrite): Unit = begin(TxnType.convert(readWrite))

    override fun begin(): Unit = begin(TxnType.READ_PROMOTE)

    override fun promote(mode: Promote): Boolean {
        val t = txn() ?: throw JenaTransactionException("Not in a transaction")
        if (t.mode == ReadWrite.WRITE) return true
        if (t.type == TxnType.READ) return false
        return promoteState(t, mode)
    }

    /**
     * Promote a read transaction: `ISOLATED` succeeds only if no commit has landed since
     * it began, checked again once the writer lock is held; `READ_COMMITTED` waits for the
     * lock and continues from the newest commit (P04 §3.3).
     */
    private fun promoteState(t: TxnState, mode: Promote): Boolean {
        val expect = if (mode == Promote.ISOLATED) t.baseSeq.toULong() else null
        val w = ffi { handle.ffi.beginWrite(expect, true) } ?: return false
        t.read?.close()
        t.read = null
        t.write = w
        t.mode = ReadWrite.WRITE
        handle.openWrites.add(t)
        return true
    }

    override fun commit() {
        val t = txn() ?: throw JenaTransactionException("Not in an active transaction")
        if (t.loading) throw JenaTransactionException("cannot commit while loading transaction input")
        try {
            if (t.mode == ReadWrite.WRITE) {
                val w = t.writeOrThrow()
                t.flush()
                val r = ffi { w.commit() }
                handle.lastReceipt.set(r.toReceipt())
            }
        } catch (e: RuntimeException) {
            try {
                t.write?.abort()
            } catch (abortFailure: RuntimeException) {
                // Shutdown can destroy the native writer before cleanup reaches it.
                e.addSuppressed(abortFailure)
            }
            throw if (e is JenaTransactionException) e else JenaTransactionException("the commit failed: ${e.message}", e)
        } finally {
            finish(t)
        }
    }

    override fun abort() {
        val t = txn() ?: throw JenaTransactionException("Not in an active transaction")
        try {
            t.write?.abort()
        } finally {
            finish(t)
        }
    }

    override fun end() {
        val t = txn() ?: return
        if (t.mode == ReadWrite.WRITE) {
            try {
                t.write?.abort()
            } finally {
                finish(t)
            }
            throw JenaTransactionException("end() of a write transaction that was neither committed nor aborted: it has been aborted")
        }
        finish(t)
    }

    private fun finish(t: TxnState) {
        t.release()
        txns.remove()
    }

    override fun transactionMode(): ReadWrite? = txn()?.mode

    override fun transactionType(): TxnType? = txn()?.type

    override fun isInTransaction(): Boolean = txn() != null

    // ---------------------------------------------------------------- Sparkles ----

    /** The receipt of the last commit this thread made on the dataset, or `null`. */
    public fun lastReceipt(): CommitReceipt? = handle.lastReceipt.get()

    /** The newest commit. */
    public fun headCommit(): CommitInfo {
        checkOpen()
        return ffi { handle.ffi.headCommit() }.toInfo()
    }

    /** The dataset's id, a UUID made with the database. */
    public fun datasetId(): String {
        checkOpen()
        return ffi { handle.ffi.datasetId() }
    }

    internal fun checkNoTxn(what: String) {
        checkOpen()
        handle.checkNoSink()
        if (txn() != null) {
            throw JenaTransactionException("$what runs outside a transaction, and this thread is in one")
        }
        if (options.readOnly || pinned != null) throw SparklesNotPermittedException("NotPermitted", "the dataset was opened read-only")
    }

    internal fun checkCapture(what: String) {
        checkOpen()
        handle.checkNoSink()
        if (txn() != null || pinned != null) throw JenaTransactionException("$what runs outside a transaction on the live dataset")
    }

    /** Bulk-load files in one commit. Each file's format comes from its extension (`.ttl`, `.nq.gz`, …). */
    public fun loadFiles(paths: List<Path>): CommitReceipt = loadFiles(paths, null)

    /** Bulk-load files in one commit, with their triples in `graph` (quads keep their graphs). */
    public fun loadFiles(paths: List<Path>, graph: Node?): CommitReceipt {
        checkNoTxn("loadFiles")
        val g = graph?.takeUnless { Quad.isDefaultGraph(it) }?.uri
        val r = ffi { handle.ffi.loadFiles(paths.map { it.toAbsolutePath().toString() }, g) }.toReceipt()
        handle.lastReceipt.set(r)
        return r
    }

    /** Bulk-load files with cancellation, deadline, and progress reporting. */
    public fun loadFiles(paths: List<Path>, graph: Node?, operation: SparklesOperation): CommitReceipt {
        checkNoTxn("loadFiles")
        if (graph != null && !Quad.isDefaultGraph(graph) && !graph.isURI) {
            throw SparklesInvalidException("Invalid", "target graph must be an IRI or default graph")
        }
        val g = graph?.takeUnless { Quad.isDefaultGraph(it) }?.uri
        val names = paths.map { it.toAbsolutePath().toString() }
        checkNoTxn("loadFiles")
        val r = handle.duringLoad {
            ffi { handle.ffi.loadFilesWith(names, g, operation.native) }
        }.toReceipt()
        handle.lastReceipt.set(r)
        return r
    }

    /** Load RDF data with Sparkles' parsers in one commit. */
    public fun load(input: InputStream, lang: Lang): CommitReceipt = load(input, lang, null)

    /** Load RDF data with Sparkles' parsers in one commit, resolving relative IRIs against `base`. */
    public fun load(input: InputStream, lang: Lang, base: String?): CommitReceipt =
        SparklesOperation().use { load(input, lang, base, it) }

    /** Load RDF data with cancellation, deadline, and progress reporting. */
    public fun load(input: InputStream, lang: Lang, base: String?, operation: SparklesOperation): CommitReceipt =
        load(input, lang, base, operation, Long.MAX_VALUE)

    /**
     * The input stays open. The byte limit counts the bytes supplied by the caller, before
     * decompression. Large inputs are staged before acquiring the writer, so a slow or
     * failing producer does not occupy it. Small inputs still use the native byte API.
     */
    public fun load(
        input: InputStream, lang: Lang, base: String?, operation: SparklesOperation, maxBytes: Long,
    ): CommitReceipt {
        checkNoTxn("load")
        val source = LoadInput(input, operation, maxBytes) { checkNoTxn("load") }
        val prefix = source.readNBytes(65536)
        val format = lang.contentType.contentTypeStr
        val receipt = if (prefix.size < 65536) {
            CancelWatcher.duringLoad(operation) {
                handle.duringLoad { ffi { handle.ffi.loadBytesWith(prefix, format, base, null, operation.native) } }
            }
        } else {
            val path = Files.createTempFile("sparkles-load-", ".rdf")
            try {
                Files.newOutputStream(path).use { out ->
                    out.write(prefix)
                    source.copyTo(out, 65536)
                }
                source.checkActive()
                CancelWatcher.duringLoad(operation) {
                    handle.duringLoad { ffi { handle.ffi.loadStaged(path.toString(), format, base, operation.native) } }
                }
            } finally {
                try {
                    Files.deleteIfExists(path)
                } catch (failure: java.io.IOException) {
                    // A cleanup failure cannot turn an already committed write into a failed load.
                    org.slf4j.LoggerFactory.getLogger(javaClass).warn("Could not remove load spool {}", path, failure)
                    path.toFile().deleteOnExit()
                }
            }
        }
        return receipt.toReceipt().also { handle.lastReceipt.set(it) }
    }

    /**
     * Parse into the caller's active write transaction with RIOT. The caller commits or
     * aborts it. A failed parse aborts the transaction so a prefix cannot be committed.
     */
    public fun loadIntoTransaction(
        input: InputStream, lang: Lang, base: String?, operation: SparklesOperation, maxBytes: Long,
    ): TransactionLoadReport {
        val t = txn()
        if (t == null || t.mode != ReadWrite.WRITE) throw JenaTransactionException("load requires a write transaction")
        if (t.loading) throw JenaTransactionException("a transaction load is already active")
        val source = LoadInput(input, operation, maxBytes) {
            if (txn() !== t || !t.active) throw JenaTransactionException("the load transaction has ended")
            checkOpen()
        }
        var count = 0L
        t.loading = true
        try {
            source.checkActive()
            val parser = org.apache.jena.riot.RDFParser.create().source(source).lang(lang)
            if (base != null) parser.base(base)
            parser.parse(object : org.apache.jena.riot.system.StreamRDFBase() {
                override fun triple(triple: Triple) = quad(Quad.create(Quad.defaultGraphIRI, triple))
                override fun quad(quad: Quad) {
                    if (count % WRITE_BATCH_OPS == 0L) source.checkActive()
                    add(quad)
                    count++
                }
            })
            source.checkActive()
            return TransactionLoadReport(source.bytes, count)
        } catch (failure: Throwable) {
            if (txn() === t) {
                try { abort() } catch (cleanup: Throwable) { failure.addSuppressed(cleanup) }
            }
            throw failure
        } finally {
            t.loading = false
        }
    }

    /**
     * Apply an RDF Patch in one commit of kind `patch`. A `TA` row aborts the whole patch,
     * and an `H prev` header that names a commit of this dataset applies the patch only
     * when that commit is the head. `binary` selects the RDF Thrift form instead of text.
     */
    @JvmOverloads
    public fun applyPatch(input: InputStream, binary: Boolean = false): PatchReport =
        SparklesOperation().use { applyPatch(input, binary, it) }

    public fun applyPatch(input: InputStream, binary: Boolean, operation: SparklesOperation): PatchReport {
        checkNoTxn("applyPatch")
        val bytes = LoadInput(input, operation, Long.MAX_VALUE) { checkNoTxn("applyPatch") }.readBytes()
        val r = ffi { handle.ffi.applyPatch(bytes, binary, operation.native) }
        val receipt = r.receipt.toReceipt()
        handle.lastReceipt.set(receipt)
        if (r.prefixesSet > 0u || r.prefixesRemoved > 0u) {
            val now = ffi { handle.ffi.prefixes() }
            handle.prefixes.keys.retainAll(now.keys)
            handle.prefixes.putAll(now)
        }
        return PatchReport(
            receipt,
            r.rows.toLong(),
            r.inserted.toLong(),
            r.deleted.toLong(),
            r.aborted,
            r.prevChecked,
            r.prefixesSet.toLong(),
            r.prefixesRemoved.toLong(),
        )
    }

    /**
     * A `StreamRDF` that writes what Jena's parsers send it to one write transaction, in
     * batches of 65,536 quads, and commits when the stream finishes. Blank node labels are
     * scoped to the load.
     */
    public fun bulkSink(): SparklesBulkSink {
        checkNoTxn("bulkSink")
        return SparklesBulkSink(this)
    }

    internal fun setLastReceipt(r: CommitReceipt) = handle.lastReceipt.set(r)

    /** A read-only dataset pinned to the selected commit. */
    public fun at(reference: String): DatasetGraphSparkles {
        checkOpen()
        val read = ffi { handle.ffi.beginReadAt(reference) }
        handle.refs.incrementAndGet()
        return DatasetGraphSparkles(handle, options.toBuilder().readOnly(true).build(), read)
    }

    public fun at(commit: Long): DatasetGraphSparkles {
        require(commit >= 0) { "commit must be nonnegative" }
        return at("commit:$commit")
    }

    internal fun isPinned(): Boolean = pinned != null

    /**
     * The committed snapshot that a read of `what` answers at on this thread: a pinned
     * view's, a read transaction's, or `null` for the live dataset outside a transaction.
     * A write transaction is refused before anything is flushed, since kept and
     * materialized state describe commits and never the transaction's pending writes.
     */
    internal fun committedRead(what: String): FfiReadTxn? {
        checkOpen()
        handle.checkNoSink()
        pinned?.let { return it }
        val t = txn() ?: return null
        if (t.mode == ReadWrite.WRITE || t.write != null) {
            throw JenaTransactionException("$what reads committed state: run it in a read transaction, on a pinned view or outside a transaction")
        }
        return t.read ?: throw JenaTransactionException("the transaction has ended")
    }
    /**
     * The overview of what this thread reads: its transaction, the pinned commit, or the head
     * at the request's own point. Only a read of the head can name a point in history.
     */
    internal fun overview(request: org.apache.jena.atlas.json.JsonObject, opts: io.github.kclejeune.sparkles.jena.internal.ffi.GroupsOpts, operation: SparklesOperation): ByteArray {
        val src = source()
        require(src is Source.Head || !request.hasKey("at")) { "a request that names a point in history runs on the live dataset outside a transaction" }
        return src.groups(request.bytes(), opts, operation.native)
    }
    internal fun pinnedReference(): String? = pinned?.let { "commit:${ffi { it.commitSeq() }}" }

    public fun snapshots(): SparklesSnapshots = SparklesSnapshots(this)
    public fun history(): SparklesHistory = SparklesHistory(this)
    public fun settings(): SparklesSettings = SparklesSettings(this)
    public fun indexes(): SparklesIndexes = SparklesIndexes(this)
    public fun reasoning(): SparklesReasoning = SparklesReasoning(this)
    public fun validation(): SparklesValidation = SparklesValidation(this)
    public fun backups(repository: SparklesBackupRepository): SparklesBackups = SparklesBackups(this, repository)
    public fun mappings(): SparklesMappings = SparklesMappings(this)
    @JvmOverloads public fun runMapping(text: String, inputs: MappingInputs = MappingInputs(), kind: String? = null, graph: String? = null): org.apache.jena.atlas.json.JsonObject = SparklesOperation().use { runMapping(text, inputs, kind, graph, it) }
    public fun runMapping(text: String, inputs: MappingInputs, kind: String?, graph: String?, operation: SparklesOperation): org.apache.jena.atlas.json.JsonObject {
        checkNoTxn("runMapping")
        return document(ffi { handle.ffi.runMapping(text, kind, inputs.native(), graph, operation.native) }).asObject
    }
    public fun jobs(): SparklesJobs = SparklesJobs(this)
    public fun gate(): SparklesGate = SparklesGate(this)
    public fun views(): SparklesViews = SparklesViews(this)
    private val liveQueries = mutableSetOf<LiveQuery>()

    @JvmOverloads
    public fun live(query: String, after: Long? = null): LiveQuery = synchronized(liveQueries) {
        checkCapture("live")
        require(after == null || after >= 0)
        LiveQuery(ffi { handle.ffi.live(query, after?.toULong()) }) { q ->
            synchronized(liveQueries) { liveQueries.remove(q) }
        }.also { liveQueries.add(it) }
    }

    public fun queries(): SparklesQueries = SparklesQueries(this)
    public fun algorithms(): SparklesAlgorithms = SparklesAlgorithms(this)
    public fun schema(): SparklesSchema = SparklesSchema(this)
    /** The OWL 2 ontology of the dataset's graphs (spec F21). */
    public fun ontology(): SparklesOntology = SparklesOntology(this)
    public fun graphql(): SparklesGraphQl = SparklesGraphQl(this)
    public fun graph(): SparklesGraphOverview = SparklesGraphOverview(this)
    /** Evidence settings, durable holds, reference resolution, proposals, reviews and withdrawals (spec C25). */
    public fun evidence(): SparklesEvidence = SparklesEvidence(this)

    /** The caller owns the stream. It can hold a partial document after an error. */
    public fun dump(output: OutputStream, lang: Lang): Unit = SparklesOperation().use { dump(output, lang, it) }

    public fun dump(output: OutputStream, lang: Lang, operation: SparklesOperation) {
        dumpRead().use { read ->
            ffi { read.dumpCursor(lang.contentType.contentTypeStr) }.use { cursor ->
                var written = false
                try {
                    do {
                        checkOpen()
                        val batch = ffi { cursor.nextChunk(65536u, operation.native) }
                        // The stream can consume a prefix before throwing.
                        if (batch.batch.isNotEmpty()) written = true
                        output.write(batch.batch)
                        ffi { operation.native.check() }
                    } while (!batch.done)
                } catch (e: QueryCancelledException) {
                    if (!written) throw e
                    throw object : QueryCancelledException() {
                        override val message: String = "Export cancelled or timed out. Stream may contain partial output"
                        init { initCause(e) }
                    }
                } catch (e: java.io.IOException) {
                    throw java.io.IOException("Stream may contain partial output", e)
                } finally { cursor.release() }
            }
        }
    }

    private fun dumpRead(): FfiReadTxn {
        checkOpen()
        if (txn() != null) throw JenaTransactionException("dump runs outside a transaction")
        return pinned?.fork() ?: ffi { handle.ffi.beginRead() }
    }

    /** Publish a complete file. Omitted syntax and compression follow the filename independently. */
    @JvmOverloads
    public fun dump(path: Path, lang: Lang? = null, fromGraph: Node? = null, compression: String? = null): Unit =
        SparklesOperation().use { dump(path, lang, fromGraph, compression, it) }

    public fun dump(path: Path, lang: Lang?, fromGraph: Node?, compression: String?, operation: SparklesOperation) {
        require(path.fileSystem == FileSystems.getDefault()) {
            "Native exports require the default filesystem"
        }
        val graph = fromGraph?.let {
            require(Quad.isDefaultGraph(it) || it.isURI) { "Select the default graph or a named graph IRI" }
            if (Quad.isDefaultGraph(it)) "" else it.uri
        }
        dumpRead().use { read ->
            ffi { read.exportPath(path.toAbsolutePath().toString(), lang?.contentType?.contentTypeStr, graph, compression, operation.native) }
        }
    }

    public fun compact(): Unit = SparklesOperation().use { compact(it) }
    public fun compact(operation: SparklesOperation) {
        checkNoTxn("compact")
        ffi { handle.ffi.compact(operation.native) }
    }
    /** Drop cached query results without changing the dataset. */
    public fun clearCache() { checkOpen(); ffi { handle.ffi.clearCache() } }
    @JvmOverloads
    public fun explain(query: String, inference: InferenceOverrides? = null, includeInferred: Boolean? = null): org.apache.jena.atlas.json.JsonObject =
        SparklesOperation().use { explain(query, it, inference, includeInferred) }

    @JvmOverloads
    public fun explain(query: String, operation: SparklesOperation, inference: InferenceOverrides? = null, includeInferred: Boolean? = null): org.apache.jena.atlas.json.JsonObject {
        val read = committedRead("explain")?.fork() ?: ffi { handle.ffi.beginRead() }
        return read.use { document(ffi { it.explainWith(query, includeInferred, inference?.bytes(), operation.native) }).asObject }
    }
    public fun cloneToMemory(): DatasetGraphSparkles = SparklesOperation().use { cloneToMemory(it) }
    public fun cloneToMemory(operation: SparklesOperation): DatasetGraphSparkles = cloneToMemory(false, operation)
    /**
     * Clone into memory. With [jobs] the clone also receives the job records under new ids,
     * with their unfinished work paused, and its [clonedJobs] counts them. A branch other
     * than main has no job records to copy and is refused.
     */
    public fun cloneToMemory(jobs: Boolean): DatasetGraphSparkles = SparklesOperation().use { cloneToMemory(jobs, it) }
    public fun cloneToMemory(jobs: Boolean, operation: SparklesOperation): DatasetGraphSparkles {
        checkCapture("cloneToMemory")
        val clone = ffi { handle.ffi.cloneToMemory(jobs, operation.native) }
        val copied = clone.clonedJobs()?.toPublic()
        return DatasetGraphSparkles(Registry.fromNative(clone, options), options, clonedJobs = copied)
    }

    public fun cloneTo(path: Path): Unit = SparklesOperation().use { cloneTo(path, it) }
    public fun cloneTo(path: Path, operation: SparklesOperation) { cloneTo(path, false, operation) }
    /**
     * Clone into a new database directory. With [jobs] the clone also receives the job
     * records under new ids, with their unfinished work paused, and the call returns their
     * counts. Without it the clone starts with no job records and the call returns null.
     */
    public fun cloneTo(path: Path, jobs: Boolean): ClonedJobs? = SparklesOperation().use { cloneTo(path, jobs, it) }
    public fun cloneTo(path: Path, jobs: Boolean, operation: SparklesOperation): ClonedJobs? {
        checkCapture("cloneTo")
        return ffi { handle.ffi.cloneTo(path.toAbsolutePath().toString(), jobs, operation.native) }?.toPublic()
    }
    public fun backup(path: Path): Path {
        checkCapture("backup")
        return Path.of(ffi { handle.ffi.backup(path.toAbsolutePath().toString()) })
    }

    /** Counts of the queries and updates that ran in Sparkles and in ARQ. */
    public fun stats(): DatasetStats = DatasetStats(
        handle.nativeQueries.get(),
        handle.fallbackQueries.get(),
        handle.nativeUpdates.get(),
        handle.fallbackUpdates.get(),
        handle.smallQueries.get(),
    )

    /**
     * Parse and validate a SPARQL query once for repeated parameterized execution (P04 item 32).
     *
     * Eager `SELECT`, `ASK`, and unbound `CONSTRUCT`/`DESCRIBE` executions reuse the retained
     * parsed AST while planning against the target snapshot; scalar-bound `CONSTRUCT` and
     * `DESCRIBE` executions re-parse from the prepared text.
     */
    @JvmOverloads
    public fun prepare(
        query: String,
        baseIri: String? = null,
        includeInferred: Boolean? = null,
        inference: InferenceOverrides? = null,
    ): SparklesPreparedQuery {
        checkOpen()
        val opts = io.github.kclejeune.sparkles.jena.internal.ffi.QueryOpts(
            baseIri = baseIri,
            unionDefaultGraph = options.unionDefaultGraph,
            includeInferred = includeInferred,
            inference = inference?.bytes(),
            timeoutMs = null,
            maxRows = null,
            maxMemoryBytes = null,
            maxRowsProduced = null,
            allowService = true,
            allowPrivateNetwork = options.outboundPolicy == SparklesOutbound.OPEN,
            bindingNames = emptyList(),
            bindingValues = ByteArray(0),
            noCache = false,
            aggregateErrors = null,
            extensions = options.functions?.native,
        )
        val plan = ffi { handle.ffi.preparePlan(query, opts) }
        return SparklesPreparedQuery(this, plan)
    }

    /** Parse and prepare a Jena [org.apache.jena.query.Query] for repeated parameterized execution. */
    @JvmOverloads
    public fun prepare(
        query: org.apache.jena.query.Query,
        includeInferred: Boolean? = null,
        inference: InferenceOverrides? = null,
    ): SparklesPreparedQuery = prepare(query.serialize(), query.baseURI, includeInferred, inference)

    /**
     * Lightweight point-in-time store, cache, and JVM execution metrics (P04 item 76).
     *
     * Pass `includeDiskBytes = false` on hot polling paths to skip the recursive
     * directory walk that computes [DatasetMetrics.diskBytes] (returning `0L` for it).
     */
    @JvmOverloads
    public fun metrics(includeDiskBytes: Boolean = true): DatasetMetrics {
        checkOpen()
        val native = ffi { handle.ffi.metrics(includeDiskBytes) }
        return DatasetMetrics.from(native, handle)
    }

    internal fun diskBytes(): Long {
        checkOpen()
        return ffi { handle.ffi.diskBytes() }.toLong()
    }

    internal fun pinnedRead(): FfiReadTxn? = pinned

    /** Whether a query must consult Sparkles for this dataset's inference defaults. */
    internal fun hasQueryInference(): Boolean = ffi { SparklesJni.hasQueryInference(handle.ffi) }

    /**
     * Release this handle. The native dataset closes, and its directory lock is released,
     * when the last handle on it in this JVM is closed. A function of a query on the dataset
     * cannot close it, and the query fails.
     */
    override fun close() {
        if (closed) return
        checkCallback()
        handle.closeSinksFor(this)
        if (pinned != null) txns.get()?.let { finish(it) }
        pinned?.close()
        synchronized(liveQueries) {
            closed = true
            liveQueries.toList().forEach { it.close() }
        }
        Registry.release(handle)
    }

    /**
     * Refuse to end this dataset from a function that one of its own queries or updates
     * calls. Closing waits for transactions to end, and an update that waits for the function
     * would never end. The engine knows which dataset called the function, also on its own
     * threads, and a function may still close a dataset that has nothing to do with its query.
     */
    internal fun checkCallback() {
        if (CallbackScope.depth() > 0 && !handle.closed) ffi { handle.ffi.checkCallback() }
    }

    public fun isClosed(): Boolean = closed
    public fun branches(): SparklesBranches = SparklesBranches(this)
    public fun branch(name: String): DatasetGraphSparkles {
        checkCapture("branch")
        require(pinned == null) { "branch opens operate on the live dataset" }
        handle.checkNoSink()
        Registry.checkNoTransactionsForDataset(handle.ownerDatasetId)
        return DatasetGraphSparkles(Registry.fromNative(ffi { handle.ffi.branch(name) }, options), options)
    }

    override fun toString(): String = "DatasetGraphSparkles(${handle.key ?: "memory"})"
}
