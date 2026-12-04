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
    fun operation_progress_callbacks_are_monotonic_and_tolerate_throwing_listeners(@TempDir tmp: Path) {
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
}
