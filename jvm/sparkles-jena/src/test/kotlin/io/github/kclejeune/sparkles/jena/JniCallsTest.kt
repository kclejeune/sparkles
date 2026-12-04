package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.internal.NativeLoader
import io.github.kclejeune.sparkles.jena.internal.PatternBatch
import io.github.kclejeune.sparkles.jena.internal.encodePattern
import io.github.kclejeune.sparkles.jena.internal.ffi.BlankNodeMode
import io.github.kclejeune.sparkles.jena.internal.ffi.DatasetOptions
import io.github.kclejeune.sparkles.jena.internal.ffi.ErrorKind
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiDataset
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiException
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiOperation
import io.github.kclejeune.sparkles.jena.internal.ffi.InternalException
import io.github.kclejeune.sparkles.jena.internal.ffi.QueryOpts
import io.github.kclejeune.sparkles.jena.internal.ffi.SparklesJni
import org.apache.jena.graph.Node
import org.apache.jena.graph.NodeFactory
import org.apache.jena.sparql.core.Quad
import org.apache.jena.sparql.exec.QueryExec
import org.apache.jena.sparql.util.Context
import org.apache.jena.system.Txn
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertThrows
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Assumptions.assumeTrue
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.Timeout
import org.junit.jupiter.api.io.TempDir
import java.lang.ref.WeakReference
import java.nio.file.Path
import java.util.concurrent.Callable
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * The hand-written JNI calls of P04 §5.4 and their UniFFI fallback. The suite runs once
 * with them (`test`) and once with `-Dsparkles.jni=false` (`testUniffi`), so every test
 * here, and every other test of the suite, checks that both paths give the same answers
 * and the same exceptions.
 */
class JniCallsTest {
    private val ex = "http://example/"
    private fun iri(l: String): Node = NodeFactory.createURI(ex + l)
    private val open = ArrayList<DatasetGraphSparkles>()

    private fun filled(n: Int): DatasetGraphSparkles {
        val dsg = SparklesDatasets.memory().also { open.add(it) }
        Txn.executeWrite(dsg) {
            for (i in 0 until n) {
                dsg.add(Quad.defaultGraphIRI, iri("s${i % 10}"), iri("p$i"), NodeFactory.createLiteralString("v$i"))
                dsg.add(iri("g"), iri("s${i % 10}"), iri("p$i"), NodeFactory.createLiteralString("v$i"))
            }
        }
        return dsg
    }

    @AfterEach
    fun close() {
        open.forEach { it.close() }
    }

    @Test
    fun the_switch_picks_the_path() {
        filled(1)
        val expected = !System.getProperty("sparkles.jni").equals("false", ignoreCase = true)
        assertEquals(expected, NativeLoader.jni)
        assertEquals(expected, SparklesJni.ENABLED)
    }

    /**
     * `containsAll` answers each quad as `contains` does, on the newest commit, in a read
     * transaction and in a write transaction with changes that are not flushed, for
     * quads that are there, quads that are not, patterns and repeated terms.
     */
    @Test
    fun contains_all_answers_each_quad_as_contains_does() {
        val dsg = filled(40)
        val g = iri("g")
        val blank = NodeFactory.createBlankNode("made-here")
        val tagged = NodeFactory.createLiteralLang("chat", "fr")
        val number = NodeFactory.createLiteralDT("7", org.apache.jena.datatypes.xsd.XSDDatatype.XSDinteger)
        Txn.executeWrite(dsg) {
            dsg.add(g, blank, iri("q"), tagged)
            dsg.add(Quad.defaultGraphIRI, iri("s0"), iri("q"), number)
        }
        val quads = ArrayList<Quad>()
        for (i in 0 until 40) {
            val (s, p, v) = Triple(iri("s${i % 10}"), iri("p$i"), NodeFactory.createLiteralString("v$i"))
            quads.add(Quad.create(Quad.defaultGraphIRI, s, p, v))
            quads.add(Quad.create(g, s, p, v))
            quads.add(Quad.create(Quad.defaultGraphNodeGenerated, s, p, v))
            quads.add(Quad.create(Quad.unionGraph, s, p, v))
            // a term the dataset does not know, in each position
            quads.add(Quad.create(iri("unknown"), s, p, v))
            quads.add(Quad.create(g, iri("unknown"), p, v))
            quads.add(Quad.create(g, s, iri("unknown"), v))
            quads.add(Quad.create(g, s, p, iri("unknown")))
            // the subject of another quad
            quads.add(Quad.create(g, iri("s${(i + 1) % 10}"), p, v))
        }
        quads.add(Quad.create(g, blank, iri("q"), tagged))
        quads.add(Quad.create(Quad.defaultGraphIRI, blank, iri("q"), tagged))
        quads.add(Quad.create(g, NodeFactory.createBlankNode("another"), iri("q"), tagged))
        quads.add(Quad.create(Quad.defaultGraphIRI, iri("s0"), iri("q"), number))
        quads.add(Quad.create(Quad.defaultGraphIRI, iri("s0"), iri("q"), NodeFactory.createLiteralString("7")))
        // patterns, which `contains` takes too
        quads.add(Quad.create(Node.ANY, iri("s0"), Node.ANY, Node.ANY))
        quads.add(Quad.create(g, Node.ANY, iri("q"), Node.ANY))
        quads.add(Quad.create(Quad.unionGraph, Node.ANY, iri("q"), number))
        quads.add(Quad.create(Node.ANY, iri("unknown"), Node.ANY, Node.ANY))
        // a literal where a subject belongs
        quads.add(Quad.create(g, tagged, iri("q"), tagged))
        quads.addAll(quads.take(9))

        fun oneByOne() = BooleanArray(quads.size) { dsg.contains(quads[it]) }
        fun check(where: String) {
            val expected = oneByOne()
            assertEquals(expected.toList(), dsg.containsAll(quads).toList(), where)
            // every size of batch, the single quad included
            for (n in listOf(1, 2, 9, 10)) {
                assertEquals(expected.take(n), dsg.containsAll(quads.take(n)).toList(), "$where, $n quads")
            }
        }
        check("outside a transaction")
        val head = oneByOne()
        assertEquals(listOf(true, true, true, true, false, false, false, false, false), head.take(9))
        // the quads of the loop, the number, two patterns and the repeat of the first nine
        assertTrue(head.count { it } >= 40 * 4 + 1 + 2 + 4)
        assertTrue(head.count { !it } >= 40 * 5 + 5)
        Txn.executeRead(dsg) { check("in a read transaction") }
        dsg.begin(org.apache.jena.query.ReadWrite.WRITE)
        try {
            dsg.delete(g, iri("s0"), iri("p0"), NodeFactory.createLiteralString("v0"))
            dsg.add(g, iri("unknown"), iri("p1"), NodeFactory.createLiteralString("v1"))
            check("in a write transaction")
            val inWrite = oneByOne()
            assertFalse(inWrite[1])
            assertTrue(inWrite[9 + 5])
        } finally {
            dsg.abort()
            dsg.end()
        }
        assertEquals(head.toList(), dsg.containsAll(quads).toList())

        // the triples of one graph, as the graph's own `contains` answers them
        val triples = quads.take(90).map { it.asTriple() }
        for (graph in listOf(g, Quad.defaultGraphIRI, Quad.unionGraph, iri("unknown"))) {
            val view = dsg.getGraph(graph)
            assertEquals(triples.map { view.contains(it) }, dsg.containsAll(graph, triples).toList(), "$graph")
        }

        assertEquals(0, dsg.containsAll(emptyList()).size)
        assertEquals(0, dsg.containsAll(g, emptyList()).size)
        dsg.close()
        assertThrows(SparklesInvalidException::class.java) { dsg.containsAll(quads) }
        assertThrows(SparklesInvalidException::class.java) { dsg.containsAll(emptyList()) }
    }

    /**
     * A null array reaches an entry point only through reflection, since the Kotlin
     * callers take a `ByteArray`. The entry point refuses it with the exception of a
     * malformed request, and the JVM goes on.
     */
    @Test
    fun a_null_array_is_refused_by_the_jni_calls() {
        val dsg = filled(1)
        assumeTrue(SparklesJni.CONTAINS)
        val jni = Class.forName("io.github.kclejeune.sparkles.jena.internal.ffi.SparklesJni")
        for (name in listOf("containsAllHead", "containsHead")) {
            val method = jni.getDeclaredMethod(name, Long::class.javaPrimitiveType, ByteArray::class.java)
            method.isAccessible = true
            // the array is read before the handle, so no handle is needed to be refused
            val thrown = assertThrows(java.lang.reflect.InvocationTargetException::class.java) {
                method.invoke(null, 0L, null)
            }
            val failure = thrown.targetException
            assertEquals("SparklesJniFailure", failure.javaClass.simpleName, name)
            val toException = failure.javaClass.getDeclaredMethod("toException")
            toException.isAccessible = true
            val e = toException.invoke(failure) as FfiException.Engine
            assertEquals(ErrorKind.MALFORMED, e.kind, name)
        }
        // the dataset answers afterwards
        assertTrue(dsg.contains(Quad.defaultGraphIRI, iri("s0"), iri("p0"), NodeFactory.createLiteralString("v0")))
        assertEquals(listOf(true), dsg.containsAll(listOf(Quad.create(iri("g"), iri("s0"), iri("p0"), NodeFactory.createLiteralString("v0")))).toList())
    }

    @Test
    fun errors_and_panics_become_the_exceptions_uniffi_throws() {
        filled(1)
        assumeTrue(SparklesJni.ENABLED)
        assertEquals(0, SparklesJni.selfTest(0))
        val e = assertThrows(FfiException.Engine::class.java) { SparklesJni.selfTest(1) }
        assertEquals(ErrorKind.INVALID, e.kind)
        assertEquals("the JNI self-test error", e.detail)
        val p = assertThrows(InternalException::class.java) { SparklesJni.selfTest(2) }
        assertEquals("the JNI self-test panic", p.message)
        // the thread and the library work on after a panic
        assertEquals(3, SparklesJni.selfTest(3))
    }

    private fun countFind(dsg: DatasetGraphSparkles, g: Node?, s: Node?, p: Node?, o: Node?): Int {
        val it = dsg.find(g, s, p, o)
        var n = 0
        while (it.hasNext()) {
            it.next()
            n++
        }
        return n
    }

    @Test
    fun reads_agree_on_the_head_and_in_a_transaction() {
        val dsg = filled(300)
        val v = NodeFactory.createLiteralString("v7")
        val checks = {
            assertTrue(dsg.contains(Quad.defaultGraphIRI, iri("s7"), iri("p7"), v))
            assertFalse(dsg.contains(Quad.defaultGraphIRI, iri("s7"), iri("p7"), iri("v7")))
            assertTrue(dsg.contains(Node.ANY, iri("s7"), Node.ANY, Node.ANY))
            assertTrue(dsg.defaultGraph.contains(iri("s7"), iri("p7"), v))
            // 30 matches fit the first batch, 300 and 600 need the cursor
            assertEquals(30, countFind(dsg, Quad.defaultGraphIRI, iri("s3"), null, null))
            assertEquals(300, countFind(dsg, Quad.defaultGraphIRI, null, null, null))
            assertEquals(600, countFind(dsg, null, null, null, null))
            assertEquals(300, countFind(dsg, Quad.unionGraph, null, null, null))
            assertEquals("v7", dsg.defaultGraph.find(iri("s7"), iri("p7"), Node.ANY).next().`object`.literalLexicalForm)
            assertEquals(30, QueryExec.dataset(dsg).query("SELECT ?o { <${ex}s3> ?p ?o }").select().asSequence().count())
            assertTrue(QueryExec.dataset(dsg).query("ASK { <${ex}s3> <${ex}p3> \"v3\" }").ask())
        }
        checks()
        Txn.executeRead(dsg) { checks() }
    }

    @Test
    fun budgets_fail_with_their_fields() {
        val dsg = filled(300)
        val rows = Context().set(Sparkles.MAX_ROWS, 2L)
        val e = assertThrows(SparklesBudgetExceededException::class.java) {
            Txn.executeRead(dsg) {
                QueryExec.dataset(dsg).query("SELECT * { ?s ?p ?o }").context(rows).select().asSequence().count()
            }
        }
        assertEquals("rows", e.budget)
        assertEquals(2L, e.limit)
        val memory = Context().set(Sparkles.MAX_MEMORY_BYTES, 64L)
        val m = assertThrows(SparklesBudgetExceededException::class.java) {
            QueryExec.dataset(dsg).query("SELECT * { ?s ?p ?o . ?a ?b ?c } ORDER BY ?o ?c").context(memory)
                .select().asSequence().count()
        }
        assertEquals("memory", m.budget)
        assertEquals(64L, m.limit)
    }

    @Test
    fun a_closed_object_is_refused_as_uniffi_refuses_it() {
        val dsg = filled(3)
        val txn = SparklesJni.beginRead(dsg.handle.ffi)
        val pattern = encodePattern(Quad.defaultGraphIRI, iri("s1"), iri("p1"), NodeFactory.createLiteralString("v1"))
        assertTrue(SparklesJni.contains(txn, pattern))
        txn.close()
        assertThrows(IllegalStateException::class.java) { SparklesJni.contains(txn, pattern) }
    }

    private fun defaultQueryOpts(): QueryOpts = QueryOpts(
        baseIri = null,
        unionDefaultGraph = false,
        includeInferred = false,
        timeoutMs = null,
        maxRows = null,
        maxMemoryBytes = null,
        maxRowsProduced = null,
        allowService = false,
        allowPrivateNetwork = false,
        bindingNames = emptyList(),
        bindingValues = ByteArray(0),
        noCache = true,
        aggregateErrors = null,
    )

    /**
     * Ephemeral (immediately unreachable) Cleaner-managed FFI wrappers passed into
     * `SparklesJni` borrows and UniFFI secondary-handle arguments must stay strongly
     * reachable via `Reference.reachabilityFence` for the duration of each native call,
     * even under aggressive concurrent `System.gc()` and heap allocation pressure.
     */
    @Test
    @Timeout(60)
    fun ephemeral_handles_survive_concurrent_gc_stress_during_native_calls() {
        val dsg = filled(200)
        val hitPattern = encodePattern(Quad.defaultGraphIRI, iri("s1"), iri("p1"), NodeFactory.createLiteralString("v1"))
        val anyDefault = encodePattern(Quad.defaultGraphIRI, null, null, null)
        val batchBytes = PatternBatch(2).apply {
            add(Quad.defaultGraphIRI, iri("s1"), iri("p1"), NodeFactory.createLiteralString("v1"))
            add(Quad.defaultGraphIRI, iri("missing"), iri("p1"), NodeFactory.createLiteralString("v1"))
        }.toByteArray()
        val opts = defaultQueryOpts()
        val askQuery = "ASK { <${ex}s1> <${ex}p1> \"v1\" }"
        val selectQuery = "SELECT ?s ?p ?o { ?s ?p ?o }"
        val plan = dsg.handle.ffi.preparePlan(askQuery, opts)

        val stopGc = AtomicBoolean(false)
        val gcThread = Thread {
            while (!stopGc.get()) {
                // Allocate transient garbage to exercise young/old collection alongside explicit System.gc().
                val churn = ByteArray(1 shl 18)
                if (churn[0] == 1.toByte()) break
                System.gc()
            }
        }.apply {
            name = "jni-gc-stressor"
            isDaemon = true
            start()
        }

        val pool = Executors.newFixedThreadPool(4)
        try {
            val tasks = (0 until 4).map {
                Callable {
                    repeat(60) {
                        assertTrue(SparklesJni.contains(SparklesJni.beginRead(dsg.handle.ffi), hitPattern))
                        val probes = SparklesJni.containsAll(SparklesJni.beginRead(dsg.handle.ffi), batchBytes)
                        assertEquals(listOf(1.toByte(), 0.toByte()), probes.toList())

                        // Iterate every cursor batch with explicit GC between fetches; drop the
                        // final batch's cursor reference as soon as it enters nextBatch.
                        val first = SparklesJni.find(SparklesJni.beginRead(dsg.handle.ffi), anyDefault, 16)
                        var cursor = first.cursor
                        while (cursor != null) {
                            val current = cursor
                            val next = SparklesJni.nextBatch(current, 32)
                            if (next.done) {
                                cursor = null
                            }
                        }
                        // Ephemeral cursor used once without storing it in a long-lived local.
                        SparklesJni.find(dsg.handle.ffi, anyDefault, 8).cursor?.let { ephemeralCursor ->
                            assertFalse(SparklesJni.nextBatch(ephemeralCursor, 16).done)
                        }

                        assertTrue(
                            SparklesJni.execute(
                                SparklesJni.prepareQuery(dsg.handle.ffi, askQuery, opts),
                                1,
                                false,
                            ).boolean,
                        )
                        assertFalse(
                            SparklesJni.executeTimed(
                                SparklesJni.prepareQuery(SparklesJni.beginRead(dsg.handle.ffi), selectQuery, opts),
                                32,
                                true,
                            ).execution.batch.isEmpty(),
                        )

                        // Secondary handle-owning arguments lowered via `uniffiCloneHandle`.
                        assertTrue(
                            SparklesJni.execute(
                                plan.bindRead(SparklesJni.beginRead(dsg.handle.ffi), emptyList(), ByteArray(0), null, null),
                                1,
                                false,
                            ).boolean,
                        )
                        assertTrue(dsg.handle.ffi.explain(askQuery, FfiOperation(null)).isNotEmpty())
                    }
                    true
                }
            }
            val results = pool.invokeAll(tasks).map { it.get(50, TimeUnit.SECONDS) }
            assertTrue(results.all { it })
        } finally {
            stopGc.set(true)
            gcThread.join(5_000)
            pool.shutdownNow()
            plan.close()
        }

        // Dataset remains healthy after GC stress.
        assertEquals(200, countFind(dsg, Quad.defaultGraphIRI, null, null, null))
    }

    /**
     * Racing explicit `close()` and `System.gc()` on another thread against active JNI calls,
     * cursor iteration, and secondary-argument lowering must either complete normally or fail
     * cleanly with `IllegalStateException`, never crashing or freeing a borrowed handle early.
     */
    @Test
    @Timeout(60)
    fun concurrent_close_and_gc_during_active_jni_and_cursor_iteration() {
        val dsg = filled(300)
        val hitPattern = encodePattern(Quad.defaultGraphIRI, iri("s1"), iri("p1"), NodeFactory.createLiteralString("v1"))
        val anyDefault = encodePattern(Quad.defaultGraphIRI, null, null, null)
        val opts = defaultQueryOpts()
        val selectQuery = "SELECT ?s ?p ?o { ?s ?p ?o }"
        val plan = dsg.handle.ffi.preparePlan("ASK { <${ex}s1> <${ex}p1> \"v1\" }", opts)

        val pool = Executors.newFixedThreadPool(2)
        try {
            repeat(120) { round ->
                val txn = SparklesJni.beginRead(dsg.handle.ffi)
                val cursor = SparklesJni.find(txn, anyDefault, 8).cursor!!
                val query = SparklesJni.prepareQuery(txn, selectQuery, opts)
                val op = FfiOperation(null)

                val ready = CountDownLatch(2)
                val go = CountDownLatch(1)
                val closer = pool.submit(Callable {
                    ready.countDown()
                    go.await(5, TimeUnit.SECONDS)
                    txn.close()
                    cursor.close()
                    query.close()
                    op.close()
                    if (round % 8 == 0) System.gc()
                })
                val caller = pool.submit(Callable {
                    ready.countDown()
                    go.await(5, TimeUnit.SECONDS)
                    try {
                        assertTrue(SparklesJni.contains(txn, hitPattern))
                    } catch (_: IllegalStateException) {
                        // Refused cleanly once close() completed before the borrow.
                    }
                    try {
                        while (!SparklesJni.nextBatch(cursor, 16).done) {
                            // keep advancing until drained or closed
                        }
                    } catch (_: IllegalStateException) {
                    }
                    try {
                        SparklesJni.executeTimed(query, 32, true)
                    } catch (_: IllegalStateException) {
                    }
                    try {
                        plan.bindRead(txn, emptyList(), ByteArray(0), null, null).close()
                    } catch (_: IllegalStateException) {
                    }
                    try {
                        dsg.handle.ffi.explain("ASK {}", op)
                    } catch (_: IllegalStateException) {
                    }
                })
                assertTrue(ready.await(5, TimeUnit.SECONDS))
                go.countDown()
                closer.get(10, TimeUnit.SECONDS)
                caller.get(10, TimeUnit.SECONDS)
            }
        } finally {
            pool.shutdownNow()
            plan.close()
        }

        assertEquals(300, countFind(dsg, Quad.defaultGraphIRI, null, null, null))
    }

    /**
     * Lowering an already-closed secondary handle argument (`FfiReadTxn`, `FfiOperation`)
     * goes through `uniffiCloneHandle` -> `uniffiBorrowHandle` and must throw
     * `IllegalStateException` without leaking the cloned receiver handle or any already-
     * lowered `RustBuffer` arguments. Reopening a persistent disk dataset after such a
     * failure proves the receiver `Arc<FfiDataset>` was not leaked and its lock was released.
     */
    @Test
    fun closed_secondary_handle_argument_is_refused_cleanly_without_leaking_receiver(@TempDir dir: Path) {
        val dsg = filled(3)
        val opts = defaultQueryOpts()
        val plan = dsg.handle.ffi.preparePlan("ASK { <${ex}s1> <${ex}p1> \"v1\" }", opts)
        try {
            val txn = SparklesJni.beginRead(dsg.handle.ffi)
            txn.close()
            assertThrows(IllegalStateException::class.java) {
                plan.bindRead(txn, emptyList(), ByteArray(0), null, null)
            }

            val op = FfiOperation(null)
            op.close()
            assertThrows(IllegalStateException::class.java) {
                dsg.handle.ffi.explain("ASK {}", op)
            }
        } finally {
            plan.close()
        }
        assertTrue(dsg.contains(Quad.defaultGraphIRI, iri("s1"), iri("p1"), NodeFactory.createLiteralString("v1")))

        // Persistent disk dataset: failed secondary-argument lowering must not leak the
        // receiver FfiDataset Arc, so closing and reopening the same directory succeeds.
        val dbDir = dir.resolve("reopen-db")
        val disk = SparklesDatasets.open(dbDir)
        try {
            Txn.executeWrite(disk) {
                disk.add(Quad.defaultGraphIRI, iri("s0"), iri("p0"), NodeFactory.createLiteralString("persisted"))
            }
            val closedOp = SparklesOperation()
            closedOp.close()
            assertThrows(IllegalStateException::class.java) {
                disk.explain("ASK { ?s ?p ?o }", closedOp)
            }
            assertThrows(IllegalStateException::class.java) {
                disk.handle.ffi.explain("ASK { ?s ?p ?o }", closedOp.native)
            }
        } finally {
            disk.close()
        }
        SparklesDatasets.open(dbDir).use { reopened ->
            assertTrue(
                reopened.contains(
                    Quad.defaultGraphIRI,
                    iri("s0"),
                    iri("p0"),
                    NodeFactory.createLiteralString("persisted"),
                ),
            )
        }
    }

    /**
     * `Reference.reachabilityFence` only keeps wrappers alive for the duration of each native
     * call; abandoned wrappers (including one whose JNI call threw an exception) are still
     * collected by GC and their `Cleaner` frees the underlying native handle and directory lock.
     */
    @Test
    @Timeout(30)
    fun cleaner_reclaims_abandoned_wrappers_and_releases_native_lock_after_fenced_calls(@TempDir dir: Path) {
        NativeLoader.load()
        val dbPath = dir.resolve("cleaner-db").toAbsolutePath().toString()
        val nativeOpts = DatasetOptions(BlankNodeMode.DATASET, false, 1024u)
        val anyDefault = encodePattern(Quad.defaultGraphIRI, null, null, null)
        val hitPattern = encodePattern(Quad.defaultGraphIRI, iri("s1"), iri("p1"), NodeFactory.createLiteralString("v1"))
        val opts = defaultQueryOpts()

        fun createAndUseEphemeralRefs(): List<WeakReference<Any>> {
            val diskDs = FfiDataset.open(dbPath, nativeOpts)
            // Populate enough quads so `find` allocates a cursor.
            val ttl = (0 until 100).joinToString("\n") { "<${ex}s${it % 10}> <${ex}p$it> \"v$it\" ." }
            diskDs.loadBytes(ttl.encodeToByteArray(), "text/turtle", null, null)
            // Verify the exclusive native lock is held while `diskDs` is live.
            assertThrows(FfiException.Engine::class.java) {
                FfiDataset.open(dbPath, nativeOpts).close()
            }

            val txn = SparklesJni.beginRead(diskDs)
            assertTrue(SparklesJni.contains(txn, hitPattern))
            val cursor = SparklesJni.find(txn, anyDefault, 8).cursor!!
            assertFalse(SparklesJni.nextBatch(cursor, 8).done)
            val query = SparklesJni.prepareQuery(txn, "ASK { <${ex}s1> <${ex}p1> \"v1\" }", opts)
            assertTrue(SparklesJni.execute(query, 1, false).boolean)
            // Also exercise the exception path through uniffiBorrowHandle and verify the
            // failing query wrapper is still reclaimed by GC afterwards.
            val badQuery = SparklesJni.prepareQuery(txn, "NOT VALID SPARQL {{{", opts)
            assertThrows(FfiException.Engine::class.java) {
                SparklesJni.execute(badQuery, 1, false)
            }
            return listOf(
                WeakReference(diskDs),
                WeakReference(txn),
                WeakReference(cursor),
                WeakReference(query),
                WeakReference(badQuery),
            )
        }

        val refs = createAndUseEphemeralRefs()
        var reopened: FfiDataset? = null
        try {
            val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(15)
            while (System.nanoTime() < deadline) {
                System.gc()
                if (refs.all { it.get() == null }) {
                    reopened = try {
                        FfiDataset.open(dbPath, nativeOpts)
                    } catch (_: FfiException.Engine) {
                        null
                    }
                    if (reopened != null) break
                }
                Thread.sleep(50)
            }
            refs.forEach { assertNull(it.get(), "abandoned FFI wrapper was not collected after GC") }
            assertTrue(reopened != null, "Cleaner did not release the native dataset lock after GC")
            assertTrue(SparklesJni.contains(reopened!!, hitPattern))
        } finally {
            reopened?.close()
        }
    }
}
