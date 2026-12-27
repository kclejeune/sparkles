package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.internal.ffi.executeWithTimed
import io.github.kclejeune.sparkles.jena.internal.NativeLoader
import io.github.kclejeune.sparkles.jena.internal.PatternBatch
import io.github.kclejeune.sparkles.jena.internal.RowDecoder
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

    @Test
    fun namedScansRetainGraphMultiplicityAndSkipDefaults() {
        val dsg = filled(600)
        Txn.executeWrite(dsg) {
            dsg.add(iri("other"), iri("s0"), iri("p0"), NodeFactory.createLiteralString("v0"))
        }
        Txn.executeRead(dsg) {
            val all = dsg.findNG(Node.ANY, Node.ANY, Node.ANY, Node.ANY).asSequence().toList()
            assertEquals(601, all.size)
            assertTrue(all.none { it.isDefaultGraph })
            val filtered = dsg.findNG(Node.ANY, iri("s0"), iri("p0"), Node.ANY).asSequence().toList()
            assertEquals(setOf(iri("g"), iri("other")), filtered.map { it.graph }.toSet())
        }
    }

    @Test
    fun binaryPatternsAndDirectFramesPreserveEarlierValues() {
        val ds = filled(80)
        assumeTrue(SparklesJni.directQuery && SparklesJni.directFind)
        val request = PatternBatch(2)
        request.add(Quad.defaultGraphIRI, iri("s0"), iri("p0"), null)
        request.add(Quad.defaultGraphIRI, iri("s0"), iri("p10"), null)
        SparklesJni.beginRead(ds.handle.ffi).use { tx ->
            val decoder = RowDecoder()
            val batch = decoder.decode(SparklesJni.executeOneShot(tx, request.toByteArray())!!)
            assertEquals(1, batch.rows)
            assertEquals(listOf("v0", "v10"), batch.cells.map { decoder.node(it)!!.literalLexicalForm })
        }
        val query = "SELECT ?o { ?s ?p ?o }"
        ds.handle.ffi.prepareQuery(query, defaultQueryOpts()).use { q ->
            val frames = SparklesJni.Frames()
            val decoder = RowDecoder()
            val first = decoder.decode(SparklesJni.executeTimed(q, 1).execution.batch)
            val nodes = decoder.nodes()
            val saved = nodes[first.cells.single() - 1]
            var count = first.rows
            do {
                val timed = frames.query(q, null, 5) {
                    assertTrue(it.isReadOnly)
                    count += decoder.decode(it).rows
                }
                assertTrue(timed.batch.isEmpty())
                assertTrue(timed.nativeNanos >= 0)
            } while (!timed.done)
            assertEquals(80, count)
            assertEquals(saved, nodes[first.cells.single() - 1])
        }
    }

    /** `contains` asked twice, so that the second answer goes by kept ids, against `find`. */
    private fun containsAsFind(dsg: DatasetGraphSparkles, q: Quad): Boolean {
        val it = dsg.find(q.graph, q.subject, q.predicate, q.`object`)
        val found = it.hasNext()
        org.apache.jena.atlas.iterator.Iter.close(it)
        repeat(3) { round -> assertEquals(found, dsg.contains(q), "$q, round $round") }
        return found
    }

    @Test
    fun keptTermIdsFollowCommitsCompactionsAndTransactions() {
        val dsg = filled(10)
        val g = Quad.defaultGraphIRI
        val old = Quad.create(g, iri("s0"), iri("p0"), NodeFactory.createLiteralString("v0"))
        val added = Quad.create(g, iri("later"), iri("p0"), NodeFactory.createLiteralString("later"))
        for (compacted in listOf(false, true)) {
            if (compacted) dsg.compact()
            assertTrue(containsAsFind(dsg, old))
            assertFalse(containsAsFind(dsg, added))
            dsg.begin(org.apache.jena.query.ReadWrite.READ)
            try {
                // another thread's commit gives the unknown terms ids while this one reads
                val other = Executors.newSingleThreadExecutor()
                try {
                    other.submit {
                        Txn.executeWrite(dsg) {
                            dsg.add(added)
                            dsg.delete(old)
                        }
                        assertTrue(containsAsFind(dsg, added))
                        assertFalse(containsAsFind(dsg, old))
                    }.get(60, TimeUnit.SECONDS)
                } finally {
                    other.shutdownNow()
                }
                assertFalse(containsAsFind(dsg, added))
                assertTrue(containsAsFind(dsg, old))
            } finally {
                dsg.end()
            }
            // this thread kept `added` as unknown, and now it is there
            assertTrue(containsAsFind(dsg, added))
            assertFalse(containsAsFind(dsg, old))
            dsg.begin(org.apache.jena.query.ReadWrite.READ)
            try {
                assertTrue(containsAsFind(dsg, added))
            } finally {
                dsg.end()
            }
            dsg.begin(org.apache.jena.query.ReadWrite.WRITE)
            try {
                dsg.delete(added)
                assertFalse(dsg.contains(added))
                dsg.add(g, iri("aborted"), iri("p0"), iri("aborted"))
                assertTrue(dsg.contains(g, iri("aborted"), iri("p0"), iri("aborted")))
            } finally {
                dsg.abort()
                dsg.end()
            }
            assertTrue(containsAsFind(dsg, added))
            assertFalse(containsAsFind(dsg, Quad.create(g, iri("aborted"), iri("p0"), iri("aborted"))))
            Txn.executeWrite(dsg) {
                dsg.delete(added)
                dsg.add(old)
            }
        }
    }

    /** A datatype of the application's own, whose URI runs `probe` whenever it is read. */
    private class ProbingDatatype(uri: String) : org.apache.jena.datatypes.BaseDatatype(uri) {
        var probe: (() -> Unit)? = null
        var probes = 0

        override fun getURI(): String {
            val p = probe
            if (p != null) {
                probe = null
                try {
                    probes++
                    p()
                } finally {
                    probe = p
                }
            }
            return super.getURI()
        }
    }

    @Test
    fun aProbeInsideAProbeLeavesTheKeptTermIdsAlone() {
        val dsg = filled(10)
        val (s, p) = iri("s0") to iri("p0")
        val v = NodeFactory.createLiteralString("v0")
        Txn.executeWrite(dsg) { dsg.add(iri("h"), iri("other"), p, v) }
        val type = ProbingDatatype(ex + "probing")
        val own = NodeFactory.createLiteralDT("x", type)
        // each inner probe has a new object, so it looks its terms up and does not find them kept
        type.probe = { assertFalse(dsg.contains(iri("g"), s, p, NodeFactory.createLiteralString("new${type.probes}"))) }
        // The terms of the later probes are kept already, so those go by the kept ids alone.
        val (s1, p1, v1) = Triple(iri("s1"), iri("p1"), NodeFactory.createLiteralString("v1"))
        assertTrue(dsg.contains(iri("g"), s, p, v))
        assertTrue(dsg.contains(iri("g"), s1, p1, v1))
        // the outer probe names another graph, which must not get the id of the inner one's
        assertFalse(dsg.contains(iri("h"), s, p, own))
        assertFalse(dsg.contains(iri("h"), s, p, v))
        assertTrue(dsg.contains(iri("g"), s, p, v))
        // a subject that is a literal has no ids, and the outer probe must not take the inner one's
        assertFalse(dsg.contains(iri("g"), own, p1, v))
        assertTrue(dsg.contains(iri("g"), s1, p1, v1))
        assertTrue(type.probes > 0)
        // a probe that fails must not turn the table off or leave it half written
        type.probe = { throw IllegalStateException("in the datatype") }
        assertThrows(IllegalStateException::class.java) { dsg.contains(iri("h"), s, p, own) }
        type.probe = null
        assertTrue(containsAsFind(dsg, Quad.create(iri("g"), s, p, v)))
        assertFalse(containsAsFind(dsg, Quad.create(iri("h"), s, p, v)))
    }

    @Test
    fun keptTermIdsTellATaggedLiteralFromAPlainOne() {
        val dsg = filled(10)
        val string = org.apache.jena.datatypes.xsd.XSDDatatype.XSDstring
        val plain = NodeFactory.createLiteralString("v0")
        // A literal's label keeps the XSD datatype that is given with a language
        val tagged = NodeFactory.createLiteral(
            org.apache.jena.graph.impl.LiteralLabelFactory.createLiteralLabel("v0", "en", null, string),
        )
        assertEquals("en", tagged.literalLanguage)
        assertEquals(string, tagged.literalDatatype)
        Txn.executeWrite(dsg) { dsg.add(iri("t"), iri("s0"), iri("p0"), tagged) }
        // graph g has the plain literal and graph t the tagged one
        val quads = listOf(iri("g") to plain, iri("g") to tagged, iri("t") to plain, iri("t") to tagged)
            .map { (g, o) -> Quad.create(g, iri("s0"), iri("p0"), o) }
        for (order in listOf(quads, quads.reversed())) {
            // a new thread starts with an empty table
            val other = Executors.newSingleThreadExecutor()
            try {
                val found = other.submit(Callable { order.map { it to containsAsFind(dsg, it) } }).get(60, TimeUnit.SECONDS)
                assertEquals(listOf(true, false, false, true), if (order === quads) found.map { it.second } else found.reversed().map { it.second })
            } finally {
                other.shutdownNow()
            }
        }
    }

    /** A literal's value, which can be of any size whatever its lexical form is. */
    private class Value(val content: ByteArray) {
        override fun toString() = "v0"
    }

    @Test
    fun keptTermIdsKeepNoNodeAlive() {
        val dsg = filled(10)
        fun probed(): List<WeakReference<out Any>> {
            val value = Value(ByteArray(1 shl 20))
            val byValue = NodeFactory.createLiteralByValue(value, org.apache.jena.datatypes.xsd.XSDDatatype.XSDstring)
            val type = ProbingDatatype(ex + "large")
            val own = NodeFactory.createLiteralDT("v0", type)
            repeat(2) {
                assertTrue(dsg.contains(iri("g"), iri("s0"), iri("p0"), byValue))
                assertFalse(dsg.contains(iri("g"), iri("s0"), iri("p0"), own))
            }
            return listOf(WeakReference(value), WeakReference(type))
        }
        val gone = probed()
        val end = System.nanoTime() + TimeUnit.SECONDS.toNanos(20)
        while (gone.any { it.get() != null } && System.nanoTime() < end) {
            System.gc()
            Thread.sleep(20)
        }
        for (ref in gone) assertNull(ref.get())
    }

    @Test
    fun keptTermIdsStayWithTheirDatasetGraphAndTerm() {
        val a = filled(10)
        val b = SparklesDatasets.memory().also { open.add(it) }
        val number = NodeFactory.createLiteralDT("7", org.apache.jena.datatypes.xsd.XSDDatatype.XSDinteger)
        val padded = NodeFactory.createLiteralDT("07", org.apache.jena.datatypes.xsd.XSDDatatype.XSDinteger)
        val v0 = NodeFactory.createLiteralString("v0")
        val long = NodeFactory.createLiteralString("long ".repeat(200))
        val blank = NodeFactory.createBlankNode("kept")
        Txn.executeWrite(b) {
            // other ids for the same terms, and a quad that only one dataset has
            b.add(iri("g"), iri("p0"), iri("s0"), v0)
            b.add(iri("g"), iri("s0"), iri("p0"), number)
            b.add(iri("g"), iri("s0"), iri("p0"), long)
            b.add(iri("g"), iri("s0"), iri("p0"), NodeFactory.createLiteralLang("chat", "fr"))
            b.add(iri("g"), blank, iri("p0"), Quad.unionGraph)
            b.add(Quad.defaultGraphIRI, Quad.defaultGraphIRI, iri("p0"), v0)
        }
        val graphs = listOf(Quad.defaultGraphIRI, Quad.defaultGraphNodeGenerated, Quad.unionGraph, iri("g"), iri("none"), Node.ANY)
        val objects = listOf(
            v0, number, padded, long, iri("s0"), Quad.unionGraph, Quad.defaultGraphIRI, NodeFactory.createLiteralString("7"),
            NodeFactory.createLiteralLang("chat", "fr"), NodeFactory.createLiteralLang("chat", "FR"),
        )
        val seen = IntArray(2)
        repeat(2) {
            for (g in graphs) for (s in listOf(iri("s0"), iri("p0"), blank, v0, Quad.defaultGraphIRI)) for (o in objects) {
                val q = Quad.create(g, s, iri("p0"), o)
                if (containsAsFind(a, q)) seen[0]++
                if (containsAsFind(b, q)) seen[1]++
            }
            b.compact()
        }
        assertTrue(seen[0] > 0)
        assertTrue(seen[1] > 0)
    }

    @AfterEach
    fun close() {
        open.forEach { it.close() }
    }

    @Test
    fun queryOptionsRequireTheCurrentAbi() {
        NativeLoader.load()
        SparklesJni.checkAbi(9)
        for (other in listOf(8, 10)) {
            val error = assertThrows(UnsatisfiedLinkError::class.java) { SparklesJni.checkAbi(other) }
            assertTrue(error.message.orEmpty().contains("ABI $other"))
        }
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
        val long = Long::class.javaPrimitiveType
        val int = Int::class.javaPrimitiveType
        val calls = listOf(
            "containsAllHead" to { jni.getDeclaredMethod("containsAllHead", long, ByteArray::class.java) } to arrayOf<Any?>(0L, null),
            "containsHead" to { jni.getDeclaredMethod("containsHead", long, ByteArray::class.java, int) } to arrayOf<Any?>(0L, null, 0),
            "countHead" to { jni.getDeclaredMethod("countHead", long, ByteArray::class.java, int) } to arrayOf<Any?>(0L, null, 0),
            "writeApply" to { jni.getDeclaredMethod("writeApply", long, ByteArray::class.java, int, LongArray::class.java) } to arrayOf<Any?>(0L, null, 0, LongArray(2)),
        )
        for ((call, args) in calls) {
            val (name, lookup) = call
            val method = lookup()
            method.isAccessible = true
            // the array is read before the handle, so no handle is needed to be refused
            val thrown = assertThrows(java.lang.reflect.InvocationTargetException::class.java) {
                method.invoke(null, *args)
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
        includeInferred = null,
        inference = null,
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
        extensions = null,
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
                try {
                    Thread.sleep(5)
                } catch (_: InterruptedException) {
                    break
                }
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

    @Test fun oversized_select_row_refuses_low_memory_and_releases_on_close() {
        val ds = filled(0)
        val large = "x".repeat(2 shl 20)
        Txn.executeWrite(ds) {
            ds.add(Quad.defaultGraphIRI, iri("s"), iri("p"), NodeFactory.createLiteralString(large))
        }
        val text = "SELECT ?o WHERE { ?s ?p ?o }"
        for (cursor in listOf(false, true)) {
            val small = defaultQueryOpts().copy(maxMemoryBytes = 3uL shl 20)
            ds.handle.ffi.prepareQuery(text, small).use { q ->
                val error = assertThrows(FfiException.Engine::class.java) {
                    if (cursor) {
                        q.openCursor(16u, 1048576uL, true).use { SparklesJni.nextBatchTimed(it, 16) }
                    } else {
                        SparklesJni.executeTimed(q, 16)
                    }
                }
                assertEquals(ErrorKind.BUDGET_EXCEEDED, error.kind)
            }
            ds.handle.ffi.prepareQuery(text, defaultQueryOpts()).use { q ->
                val bytes = if (cursor) {
                    q.openCursor(16u, 1048576uL, true).use { SparklesJni.nextBatchTimed(it, 16).batch }
                } else {
                    SparklesJni.executeTimed(q, 16).execution.batch
                }
                val decoder = RowDecoder()
                val batch = decoder.decode(bytes)
                assertEquals(large, decoder.node(batch.cells.single())!!.literalLexicalForm)
            }
        }
    }

    /** The rows of every batch of a prepared query, read with `executeTimed` and `nextBatchTimed`. */
    private fun rowsOf(q: io.github.kclejeune.sparkles.jena.internal.ffi.FfiQuery, first: Int, later: Int): Pair<Int, Int> {
        val decoder = RowDecoder()
        val e = SparklesJni.executeTimed(q, first)
        var rows = decoder.decode(e.execution.batch).rows
        var batches = 1
        var done = e.execution.done
        while (!done) {
            val b = SparklesJni.nextBatchTimed(q, later)
            assertTrue(b.nativeNanos >= 0)
            rows += decoder.decode(b.batch).rows
            done = b.done
            batches++
        }
        return rows to batches
    }

    /**
     * A query's later batches and a SELECT cursor's batches arrive with their native time
     * in one call, and `executeTimed` gives the kind, the variables, the ASK answer and
     * the first batch as the UniFFI record does.
     */
    @Test
    fun query_and_cursor_batches_read_with_their_native_time() {
        val dsg = filled(100)
        val opts = defaultQueryOpts()
        val select = "SELECT ?s ?p ?o { ?s ?p ?o }"
        val e = SparklesJni.executeTimed(dsg.handle.ffi.prepareQuery(select, opts), 3)
        assertEquals(io.github.kclejeune.sparkles.jena.internal.ffi.FfiQueryKind.SELECT, e.execution.kind)
        assertEquals(listOf("s", "p", "o"), e.execution.variables)
        assertFalse(e.execution.done)
        val reference = dsg.handle.ffi.prepareQuery(select, opts).executeWithTimed(3u, false).execution
        assertTrue(reference.batch.contentEquals(e.execution.batch))
        assertEquals(reference.variables, e.execution.variables)

        val ask = SparklesJni.executeTimed(dsg.handle.ffi.prepareQuery("ASK { ?s ?p ?o }", opts), 3)
        assertEquals(io.github.kclejeune.sparkles.jena.internal.ffi.FfiQueryKind.ASK, ask.execution.kind)
        assertTrue(ask.execution.boolean)
        assertTrue(ask.execution.done)
        assertEquals(emptyList<String>(), ask.execution.variables)

        val (rows, batches) = rowsOf(dsg.handle.ffi.prepareQuery("SELECT ?s ?p ?o { GRAPH ?g { ?s ?p ?o } }", opts), 4, 7)
        assertEquals(100, rows)
        assertTrue(batches > 2)

        val q = dsg.handle.ffi.prepareQuery(select, opts)
        val cursor = q.openCursor(8u, 1048576uL, true)
        val decoder = RowDecoder()
        var cursorRows = 0
        var cursorBatches = 0
        while (true) {
            val b = SparklesJni.nextBatchTimed(cursor, 9)
            cursorRows += decoder.decode(b.batch).rows
            cursorBatches++
            if (b.done) break
        }
        assertEquals(100, cursorRows)
        assertTrue(cursorBatches > 2)
        cursor.close()
        q.close()
    }

    /**
     * Write batches pass as the writer's own buffer: a batch longer than its length is
     * read only to its length, and the bulk sink and a transaction's batches write what
     * they were given, with repeated terms and blank nodes that keep their node across
     * the batch.
     */
    @Test
    fun write_batches_apply_from_the_writers_buffer() {
        val dsg = filled(0)
        val w = checkNotNull(dsg.handle.ffi.beginWrite(null, true))
        val writer = io.github.kclejeune.sparkles.jena.internal.TermWriter()
        for (i in 0 until 50) {
            writer.buf.put(io.github.kclejeune.sparkles.jena.internal.Tag.OP_ADD)
            writer.graph(Quad.defaultGraphIRI)
            writer.term(iri("s${i % 5}"))
            writer.term(iri("p"))
            writer.term(NodeFactory.createLiteralString("v$i"))
        }
        // the array is larger than the batch
        assertTrue(writer.buf.array.size > writer.buf.size)
        val stats = SparklesJni.apply(w, writer.buf.array, writer.buf.size)
        assertEquals(50uL, stats.inserted)
        assertEquals(0uL, stats.deleted)
        w.commit()
        w.close()
        assertEquals(50L, dsg.countQuads(null, null, iri("p"), null))
        assertEquals(10L, dsg.countQuads(null, iri("s3"), iri("p"), null))

        // more operations than one batch holds, with a blank node in each of them
        val b = NodeFactory.createBlankNode("shared")
        Txn.executeWrite(dsg) {
            for (i in 0 until 25_000) dsg.add(Quad.defaultGraphIRI, b, iri("q"), NodeFactory.createLiteralString("w${i % 1000}"))
            dsg.delete(Quad.defaultGraphIRI, b, iri("q"), NodeFactory.createLiteralString("w7"))
        }
        Txn.executeRead(dsg) {
            assertEquals(999L, dsg.countQuads(null, null, iri("q"), null))
            val subjects = HashSet<Node>()
            dsg.find(null, null, iri("q"), null).forEach { subjects.add(it.subject) }
            assertEquals(1, subjects.size)
        }
    }

    /**
     * A row with more variables than a scan suits finds each one through the result's
     * shared index, iterates only its bound variables, and keeps its nodes after the
     * term table restarts in later batches.
     */
    @Test
    fun wide_bindings_read_their_cells_after_later_batches() {
        val dsg = SparklesDatasets.memory(SparklesOptions.builder().termCacheSize(16).build()).also { open.add(it) }
        Txn.executeWrite(dsg) {
            for (i in 0 until 600) {
                dsg.add(Quad.defaultGraphIRI, iri("s$i"), iri("a"), NodeFactory.createLiteralString("a$i"))
                dsg.add(Quad.defaultGraphIRI, iri("s$i"), iri("b"), NodeFactory.createLiteralString("b$i"))
                if (i % 2 == 0) dsg.add(Quad.defaultGraphIRI, iri("s$i"), iri("c"), NodeFactory.createLiteralString("c$i"))
            }
        }
        val names = listOf("s", "a", "b", "c", "k", "x")
        val text = "SELECT ?s ?a ?b ?c ?k ?x { ?s <${ex}a> ?a . ?s <${ex}b> ?b OPTIONAL { ?s <${ex}c> ?c } BIND(STR(?a) AS ?k) }"
        val bindings = Txn.calculateRead(dsg) {
            QueryExec.dataset(dsg).query(text).build().use { exec ->
                val out = ArrayList<org.apache.jena.sparql.engine.binding.Binding>()
                val it = exec.select()
                while (it.hasNext()) out.add(it.next())
                out
            }
        }
        assertEquals(600, bindings.size)
        val vars = names.map { org.apache.jena.sparql.core.Var.alloc(it) }
        for (row in bindings) {
            val s = row.get(vars[0])!!.uri
            val i = s.removePrefix("${ex}s").toInt()
            assertEquals("a$i", row.get(vars[1])!!.literalLexicalForm)
            assertEquals("b$i", row.get(vars[2])!!.literalLexicalForm)
            assertEquals("a$i", row.get(vars[4])!!.literalLexicalForm)
            assertNull(row.get(vars[5]))
            assertFalse(row.contains(vars[5]))
            val bound = ArrayList<org.apache.jena.sparql.core.Var>()
            row.vars().forEachRemaining { bound.add(it) }
            if (i % 2 == 0) {
                assertEquals("c$i", row.get(vars[2 + 1])!!.literalLexicalForm)
                assertEquals(listOf(vars[0], vars[1], vars[2], vars[3], vars[4]), bound)
                assertEquals(5, row.size())
            } else {
                assertNull(row.get(vars[3]))
                assertEquals(listOf(vars[0], vars[1], vars[2], vars[4]), bound)
                assertEquals(4, row.size())
            }
            assertFalse(row.isEmpty)
            assertNull(row.get(org.apache.jena.sparql.core.Var.alloc("missing")))
        }
    }
}
