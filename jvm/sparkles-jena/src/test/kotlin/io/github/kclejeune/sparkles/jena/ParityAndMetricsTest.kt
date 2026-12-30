package io.github.kclejeune.sparkles.jena

import org.apache.jena.graph.NodeFactory
import org.apache.jena.query.QueryFactory
import org.apache.jena.query.QueryParseException
import org.apache.jena.query.TxnType
import org.apache.jena.riot.Lang
import org.apache.jena.sparql.core.Var
import org.apache.jena.sparql.engine.binding.BindingFactory
import org.apache.jena.sparql.exec.QueryExec
import org.junit.jupiter.api.Assertions.*
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.io.TempDir
import java.io.ByteArrayInputStream
import java.lang.management.ManagementFactory
import java.nio.file.Files
import java.nio.file.Path
import java.util.Collections

class ParityAndMetricsTest {
    private fun iri(local: String) = NodeFactory.createURI("http://ex.org/$local")

    @Test
    fun prepared_query_executes_all_forms_validates_bindings_and_honours_transactions() {
        SparklesDatasets.memory().use { ds ->
            ds.load(
                ByteArrayInputStream(
                    """
                    <http://ex.org/alice> <http://ex.org/name> "Alice" .
                    <http://ex.org/bob> <http://ex.org/name> "Bob" .
                    <http://ex.org/alice> <http://ex.org/knows> <http://ex.org/bob> .
                    """.trimIndent().toByteArray(),
                ),
                Lang.NTRIPLES,
            )

            // Syntax errors are caught at prepare() time
            assertThrows(QueryParseException::class.java) {
                ds.prepare("SELECT ?x WHERE { BROKEN")
            }

            ds.prepare("SELECT ?name WHERE { ?person <http://ex.org/name> ?name }").use { sel ->
                assertEquals(PreparedQueryKind.SELECT, sel.kind)
                assertEquals(listOf("name"), sel.variables)
                assertTrue(sel.parameters.contains("person"))

                val r1 = sel.executeSelect(mapOf("person" to iri("alice")))
                assertEquals(1, r1.size)
                assertEquals("Alice", r1[0].get(Var.alloc("name")).literalLexicalForm)

                // Binding overload works
                val binding = BindingFactory.binding(Var.alloc("person"), iri("bob"))
                val r2 = sel.executeSelect(binding)
                assertEquals(1, r2.size)
                assertEquals("Bob", r2[0].get(Var.alloc("name")).literalLexicalForm)

                // Unknown parameter rejected
                assertThrows(SparklesInvalidException::class.java) {
                    sel.executeSelect(mapOf("no_such_var" to iri("alice")))
                }

                // Wrong query form rejected
                assertThrows(SparklesInvalidException::class.java) {
                    sel.executeAsk(mapOf("person" to iri("alice")))
                }

                // Read transaction sees pinned snapshot; write transaction sees uncommitted writes
                ds.begin(TxnType.READ)
                try {
                    val before = sel.executeSelect(mapOf("person" to iri("carol")))
                    assertTrue(before.isEmpty())
                } finally {
                    ds.end()
                }

                ds.begin(TxnType.WRITE)
                try {
                    ds.add(
                        org.apache.jena.sparql.core.Quad.defaultGraphIRI,
                        iri("carol"),
                        iri("name"),
                        NodeFactory.createLiteralString("Carol"),
                    )
                    val inWrite = sel.executeSelect(mapOf("person" to iri("carol")))
                    assertEquals(1, inWrite.size)
                    assertEquals("Carol", inWrite[0].get(Var.alloc("name")).literalLexicalForm)
                    ds.commit()
                } finally {
                    ds.end()
                }

                // After commit, head sees Carol
                val after = sel.executeSelect(mapOf("person" to iri("carol")))
                assertEquals(1, after.size)
            }

            // Prepare from Jena Query object
            val jenaQuery = QueryFactory.create("SELECT * WHERE { ?s <http://ex.org/name> ?name }")
            ds.prepare(jenaQuery).use { star ->
                assertEquals(PreparedQueryKind.SELECT, star.kind)
                assertEquals(listOf("s", "name"), star.variables)
                val rows = star.executeSelect(mapOf("s" to iri("alice")))
                assertEquals(1, rows.size)
            }

            // ASK prepared query
            ds.prepare("ASK { ?s <http://ex.org/knows> ?o }").use { ask ->
                assertEquals(PreparedQueryKind.ASK, ask.kind)
                assertTrue(ask.executeAsk(mapOf("s" to iri("alice"), "o" to iri("bob"))))
                assertFalse(ask.executeAsk(mapOf("s" to iri("bob"), "o" to iri("alice"))))
            }

            // CONSTRUCT prepared query with template-bound variable
            ds.prepare(
                "CONSTRUCT { ?s <http://ex.org/label> ?name } WHERE { ?s <http://ex.org/name> ?name }",
            ).use { con ->
                assertEquals(PreparedQueryKind.CONSTRUCT, con.kind)
                val quads = con.executeConstruct(mapOf("s" to iri("alice")))
                assertEquals(1, quads.size)
                assertEquals(iri("alice"), quads[0].subject)
                assertEquals("Alice", quads[0].`object`.literalLexicalForm)
            }

            // Closed prepared query rejects execution
            val closed = ds.prepare("ASK { ?s ?p ?o }")
            closed.close()
            assertTrue(closed.isClosed())
            assertThrows(SparklesInvalidException::class.java) {
                closed.executeAsk()
            }
        }
    }

    @Test
    fun operation_progress_callbacks_are_monotonic_and_tolerate_throwing_listeners(@TempDir tempDir: Path) {
        val tmp = tempDir.toRealPath()
        val dbDir = tmp.resolve("db")
        val f1 = tmp.resolve("a.nt")
        val f2 = tmp.resolve("b.nt")
        Files.writeString(f1, "<http://ex.org/a> <http://ex.org/p> \"1\" .\n")
        Files.writeString(f2, "<http://ex.org/b> <http://ex.org/p> \"2\" .\n")

        SparklesDatasets.open(dbDir).use { ds ->
            val fileEvents = Collections.synchronizedList(ArrayList<OperationProgress>())
            SparklesOperation.withProgress { fileEvents.add(it) }.use { op ->
                val receipt = ds.loadFiles(listOf(f1, f2), null, op)
                assertEquals(2L, receipt.commit.inserted)
            }
            assertTrue(fileEvents.size >= 2, "expected start and finish progress events")
            assertEquals(0.0f, fileEvents.first().fraction)
            assertEquals(1.0f, fileEvents.last().fraction)
            for (i in 1 until fileEvents.size) {
                assertTrue(fileEvents[i - 1].fraction <= fileEvents[i].fraction, "progress must be monotonic")
            }

            // Throwing listener must not abort native load or compact
            SparklesOperation.withProgress { throw RuntimeException("listener failure") }.use { op ->
                val receipt = ds.load(
                    ByteArrayInputStream("<http://ex.org/c> <http://ex.org/p> \"3\" .\n".toByteArray()),
                    Lang.NTRIPLES,
                    null,
                    op,
                )
                assertEquals(1L, receipt.commit.inserted)
            }

            val compactEvents = Collections.synchronizedList(ArrayList<OperationProgress>())
            SparklesOperation.withProgress { compactEvents.add(it) }.use { op ->
                ds.compact(op)
            }
            for (i in 1 until compactEvents.size) {
                assertTrue(compactEvents[i - 1].fraction <= compactEvents[i].fraction)
            }

            val cloneEvents = Collections.synchronizedList(ArrayList<OperationProgress>())
            SparklesOperation.withProgress { cloneEvents.add(it) }.use { op ->
                ds.cloneTo(tmp.resolve("clone"), op)
            }
            for (i in 1 until cloneEvents.size) {
                assertTrue(cloneEvents[i - 1].fraction <= cloneEvents[i].fraction)
            }

            // Pre-cancelled operation aborts load cleanly
            SparklesOperation().use { op ->
                op.cancel()
                assertThrows(org.apache.jena.query.QueryCancelledException::class.java) {
                    ds.load(
                        ByteArrayInputStream("<http://ex.org/d> <http://ex.org/p> \"4\" .\n".toByteArray()),
                        Lang.NTRIPLES,
                        null,
                        op,
                    )
                }
            }
        }
    }

    @Test
    fun dataset_metrics_and_jmx_mbean_report_live_counters() {
        SparklesDatasets.memory().use { ds ->
            val name = "parity-test-${System.nanoTime()}"
            val objectName = SparklesJmx.register(ds, name)
            try {
                val mbs = ManagementFactory.getPlatformMBeanServer()
                assertTrue(mbs.isRegistered(objectName))
                assertEquals(0L, mbs.getAttribute(objectName, "Quads"))
                assertEquals(false, mbs.getAttribute(objectName, "Closed"))

                ds.load(
                    ByteArrayInputStream(
                        """
                        <http://ex.org/a> <http://ex.org/p> "1" .
                        <http://ex.org/b> <http://ex.org/p> "2" .
                        """.trimIndent().toByteArray(),
                    ),
                    Lang.NTRIPLES,
                )

                // Run one native Jena query and one prepared query
                QueryExec.dataset(ds).query("SELECT ?s WHERE { ?s <http://ex.org/p> ?o }").build().use { qe ->
                    val rs = qe.select()
                    var count = 0
                    while (rs.hasNext()) {
                        rs.next()
                        count++
                    }
                    assertEquals(2, count)
                }
                ds.prepare("SELECT ?o WHERE { ?s <http://ex.org/p> ?o }").use { pq ->
                    assertEquals(1, pq.executeSelect(mapOf("s" to iri("a"))).size)
                }

                val m = ds.metrics()
                assertEquals(2L, m.quads)
                assertTrue(m.commit >= 1L)
                assertTrue(m.nativeQueries >= 1L)
                assertEquals(1L, m.preparedQueries)
                assertTrue(m.totalQueryTimeNanos > 0L)
                assertEquals(0L, m.queryFailures)

                // JMX reflects live values
                assertEquals(2L, mbs.getAttribute(objectName, "Quads"))
                assertEquals(1L, mbs.getAttribute(objectName, "PreparedQueries"))
                assertEquals(m.commit, mbs.getAttribute(objectName, "Commit"))
            } finally {
                SparklesJmx.unregister(objectName)
            }
            assertFalse(ManagementFactory.getPlatformMBeanServer().isRegistered(objectName))
        }
    }

    @Test
    fun prepared_query_handles_unicode_keywords_subquery_and_releases_lock_on_close(@TempDir tmp: Path) {
        val dbDir = tmp.resolve("weak_lock_db")
        val leakedPrepared: SparklesPreparedQuery
        SparklesDatasets.open(dbDir).use { ds ->
            ds.load(
                ByteArrayInputStream(
                    """
                    <http://ex.org/alice> <http://ex.org/name> "Alice" .
                    <http://ex.org/bob> <http://ex.org/name> "Bob" .
                    """.trimIndent().toByteArray(),
                ),
                Lang.NTRIPLES,
            )

            // Unicode variable name must not panic
            ds.prepare("SELECT ?\u00e9 WHERE { ?s <http://ex.org/name> ?\u00e9 }").use { uni ->
                assertEquals(listOf("\u00e9"), uni.variables)
                val rows = uni.executeSelect(mapOf("s" to iri("alice")))
                assertEquals(1, rows.size)
                assertEquals("Alice", rows[0].get(Var.alloc("\u00e9")).literalLexicalForm)
            }

            // Variables named ?where and ?from
            ds.prepare("SELECT ?where ?from WHERE { ?where <http://ex.org/name> ?from }").use { kw ->
                assertEquals(listOf("where", "from"), kw.variables)
                val rows = kw.executeSelect(mapOf("where" to iri("bob")))
                assertEquals(1, rows.size)
                assertEquals("Bob", rows[0].get(Var.alloc("from")).literalLexicalForm)
            }

            // Subquery SELECT * exposes only outer visible variables
            ds.prepare(
                "SELECT * WHERE { { SELECT ?outer WHERE { ?inner <http://ex.org/name> ?outer } } }",
            ).use { sub ->
                assertEquals(listOf("outer"), sub.variables)
                assertEquals(2, sub.executeSelect().size)
            }

            // Parameters appearing only inside < and <= comparisons must be recognized and bindable
            ds.load(
                ByteArrayInputStream(
                    """
                    <http://ex.org/n1> <http://ex.org/score> "10"^^<http://www.w3.org/2001/XMLSchema#integer> .
                    <http://ex.org/n2> <http://ex.org/score> "20"^^<http://www.w3.org/2001/XMLSchema#integer> .
                    """.trimIndent().toByteArray(),
                ),
                Lang.NTRIPLES,
            )
            val int15 = NodeFactory.createLiteralDT("15", org.apache.jena.datatypes.xsd.XSDDatatype.XSDinteger)
            val int20 = NodeFactory.createLiteralDT("20", org.apache.jena.datatypes.xsd.XSDDatatype.XSDinteger)
            ds.prepare(
                "SELECT ?s WHERE { ?s <http://ex.org/score> ?v FILTER(?v < ?ceiling) }",
            ).use { lt ->
                assertTrue(lt.parameters.contains("ceiling"))
                val rows = lt.executeSelect(mapOf("ceiling" to int15))
                assertEquals(listOf(iri("n1")), rows.map { it.get(Var.alloc("s")) })
            }
            ds.prepare(
                "SELECT ?s WHERE { ?s <http://ex.org/score> ?v FILTER(?v <= ?ceiling) }",
            ).use { le ->
                assertTrue(le.parameters.contains("ceiling"))
                val rows = le.executeSelect(mapOf("ceiling" to int20))
                assertEquals(setOf(iri("n1"), iri("n2")), rows.map { it.get(Var.alloc("s")) }.toSet())
            }

            // Valid IRIs containing Unicode whitespace (U+00A0) stay opaque through `>`
            ds.prepare("BASE <http://example.org/a\u00a0b/> ASK { ?s <p> ?v }").use { nbspAsk ->
                assertEquals(PreparedQueryKind.ASK, nbspAsk.kind)
                assertFalse(nbspAsk.executeAsk())
            }
            ds.prepare("SELECT ?s WHERE { ?s <http://example.org/p\u00a0?ghost)> ?v }").use { nbspSel ->
                assertEquals(PreparedQueryKind.SELECT, nbspSel.kind)
                assertEquals(listOf("s"), nbspSel.variables)
                assertFalse(nbspSel.parameters.contains("ghost"))
            }

            // Intentionally leave a prepared query unclosed when ds closes
            leakedPrepared = ds.prepare("ASK { ?s <http://ex.org/name> ?o }")
        }

        // Unclosed prepared query must reject execution and must not keep the directory locked
        assertThrows(SparklesInvalidException::class.java) {
            leakedPrepared.executeAsk()
        }
        SparklesDatasets.open(dbDir).use { reopened ->
            assertEquals(4L, reopened.metrics(false).quads)
            assertEquals(0L, reopened.metrics(false).diskBytes)
            assertTrue(reopened.metrics(true).diskBytes > 0L)
        }
        leakedPrepared.close()
    }

    @Test
    fun load_checks_operation_before_reading_stream_and_between_chunks() {
        SparklesDatasets.memory().use { ds ->
            // Pre-cancelled operation must fail without calling InputStream.read()
            SparklesOperation().use { op ->
                op.cancel()
                val failOnRead = object : java.io.InputStream() {
                    override fun read(): Int {
                        fail<Unit>("InputStream.read() must not be called for a cancelled operation")
                        return -1
                    }
                }
                assertThrows(org.apache.jena.query.QueryCancelledException::class.java) {
                    ds.load(failOnRead, Lang.NTRIPLES, null, op)
                }
            }

            // Cancelling mid-stream stops reading before EOF
            SparklesOperation().use { op ->
                var reads = 0
                val cancelAfterFirstChunk = object : java.io.InputStream() {
                    override fun read(): Int = -1
                    override fun read(b: ByteArray, off: Int, len: Int): Int {
                        reads++
                        if (reads == 1) {
                            val chunk = "<http://ex.org/a> <http://ex.org/p> \"1\" .\n".toByteArray()
                            System.arraycopy(chunk, 0, b, off, chunk.size)
                            op.cancel()
                            return chunk.size
                        }
                        fail<Unit>("InputStream.read() must stop after cancellation")
                        return -1
                    }
                }
                assertThrows(org.apache.jena.query.QueryCancelledException::class.java) {
                    ds.load(cancelAfterFirstChunk, Lang.NTRIPLES, null, op)
                }
                assertEquals(1, reads)
            }
            assertEquals(0L, ds.metrics(false).quads)
        }
    }

    @Test
    fun streaming_queries_record_time_and_failures_and_jmx_caches_disk_bytes(@TempDir tmp: Path) {
        val dbDir = tmp.resolve("streaming_metrics_db")
        SparklesDatasets.open(dbDir).use { ds ->
            val sb = StringBuilder()
            for (i in 0 until 6000) {
                sb.append("<http://ex.org/s").append(i).append("> <http://ex.org/p> \"").append(i).append("\" .\n")
            }
            ds.load(ByteArrayInputStream(sb.toString().toByteArray()), Lang.NTRIPLES)
            ds.compact()

            val beforeTime = ds.metrics(false).totalQueryTimeNanos
            // Successful streaming query records elapsed time
            QueryExec.dataset(ds)
                .query("SELECT ?s ?o WHERE { ?s <http://ex.org/p> ?o }")
                .set(Sparkles.STREAMING_EXECUTION, true)
                .build()
                .use { qe ->
                    val rs = qe.select()
                    var count = 0
                    while (rs.hasNext()) {
                        rs.next()
                        count++
                    }
                    assertEquals(6000, count)
                }
            val afterSuccess = ds.metrics(false)
            assertTrue(afterSuccess.totalQueryTimeNanos > beforeTime)
            assertEquals(0L, afterSuccess.queryFailures)

            // 1. Explicit streaming failure AFTER a successful first batch (internal cursor batch is 4096; FIRST_ROWS=256)
            var explicitRowsBeforeFail = 0
            assertThrows(RuntimeException::class.java) {
                QueryExec.dataset(ds)
                    .query("SELECT ?s ?o WHERE { ?s <http://ex.org/p> ?o }")
                    .set(Sparkles.STREAMING_EXECUTION, true)
                    .set(Sparkles.MAX_ROWS, 5000L)
                    .build()
                    .use { qe ->
                        val rs = qe.select()
                        while (rs.hasNext()) {
                            rs.next()
                            explicitRowsBeforeFail++
                        }
                    }
            }
            assertTrue(
                explicitRowsBeforeFail >= 256,
                "expected first batch (>=256 rows) to succeed before later-pull failure, got $explicitRowsBeforeFail",
            )
            val afterExplicitFail = ds.metrics(false)
            assertEquals(1L, afterExplicitFail.queryFailures)

            // 2. Auto streaming native later-pull failure AFTER a successful first batch:
            //    Use QueryEngineSparkles.factory directly so no Jena AlarmClock or cancelSignal
            //    is installed; ARQ.queryTimeout="1" gives a 1001ms native backstop deadline that
            //    expires strictly inside native fetch() (`q.nextBatch`) after batch 1 succeeds.
            var autoRowsBeforeFail = 0
            var timeAfterFirstBatch = 0L
            val autoCtx = org.apache.jena.sparql.util.Context()
                .set(org.apache.jena.query.ARQ.queryTimeout, "1")
            val autoPlan = io.github.kclejeune.sparkles.jena.engine.QueryEngineSparkles.factory.create(
                QueryFactory.create("SELECT ?s ?o WHERE { ?s <http://ex.org/p> ?o }"),
                ds,
                BindingFactory.empty(),
                autoCtx,
            )
            val autoIter = autoPlan.iterator()
            try {
                assertThrows(org.apache.jena.query.QueryCancelledException::class.java) {
                    while (autoIter.hasNext()) {
                        autoIter.next()
                        autoRowsBeforeFail++
                        if (autoRowsBeforeFail == 256) {
                            timeAfterFirstBatch = ds.metrics(false).totalQueryTimeNanos
                            Thread.sleep(1150)
                        }
                    }
                }
            } finally {
                autoIter.close()
            }
            assertTrue(
                autoRowsBeforeFail >= 256,
                "expected Auto first batch (>=256 rows) to succeed before later-pull failure, got $autoRowsBeforeFail",
            )
            val afterAutoFail = ds.metrics(false)
            assertEquals(2L, afterAutoFail.queryFailures)
            assertTrue(
                afterAutoFail.totalQueryTimeNanos > timeAfterFirstBatch,
                "expected native fetch() to accumulate queryTimeNanos on later-pull failure",
            )

            // 3. Forbidden-fallback error counts in queryFailures
            val customStage = org.apache.jena.sparql.util.Context()
                .set(
                    org.apache.jena.query.ARQ.stageGenerator,
                    org.apache.jena.sparql.engine.main.StageGenerator { pattern, input, exec ->
                        org.apache.jena.sparql.engine.main.StageBuilder.standardGenerator().execute(pattern, input, exec)
                    },
                )
                .set(Sparkles.FALLBACK, SparklesFallback.NEVER)
            assertThrows(org.apache.jena.query.QueryExecException::class.java) {
                QueryExec.dataset(ds)
                    .query("SELECT ?s WHERE { ?s <http://ex.org/p> ?o }")
                    .context(customStage)
                    .build()
                    .use { qe ->
                        val rs = qe.select()
                        while (rs.hasNext()) rs.next()
                    }
            }
            val afterFallbackFail = ds.metrics(false)
            assertEquals(3L, afterFallbackFail.queryFailures)

            // JMX DiskBytes and refreshDiskBytes work on persistent store
            val objectName = SparklesJmx.register(ds, "streaming-test-${System.nanoTime()}")
            try {
                val mbs = ManagementFactory.getPlatformMBeanServer()
                val disk = mbs.getAttribute(objectName, "DiskBytes") as Long
                assertTrue(disk > 0L)
                val refreshed = mbs.invoke(objectName, "refreshDiskBytes", emptyArray(), emptyArray()) as Long
                assertTrue(refreshed > 0L)
                assertEquals(afterFallbackFail.queryFailures, mbs.getAttribute(objectName, "QueryFailures"))
            } finally {
                SparklesJmx.unregister(objectName)
            }
        }
    }
}
