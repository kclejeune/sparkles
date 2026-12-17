package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.engine.BindingSparkles
import org.apache.jena.graph.NodeFactory
import org.apache.jena.query.QueryCancelledException
import org.apache.jena.query.TxnType
import org.apache.jena.riot.Lang
import org.apache.jena.sparql.JenaTransactionException
import org.apache.jena.sparql.core.Quad
import org.apache.jena.sparql.exec.QueryExec
import org.apache.jena.sparql.util.Context
import org.junit.jupiter.api.Assertions.*
import org.junit.jupiter.api.Test
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit

class PreparedBoundariesTest {
    private fun iri(name: String) = NodeFactory.createURI("urn:$name")
    private fun quad(i: Int) = Quad.create(Quad.defaultGraphIRI, iri("s$i"), iri("p"), iri("o$i"))
    private fun memory(n: Int): DatasetGraphSparkles =
        SparklesDatasets.memory(SparklesOptions.builder().termCacheSize(2).build()).also { ds ->
            ds.load((1..n).joinToString("\n") { "<urn:s$it> <urn:p> <urn:o$it> ." }.byteInputStream(), Lang.NTRIPLES)
        }

    @Test fun comments_literals_unbound_columns_and_parameter_aliases() {
        memory(2).use { ds ->
            ds.prepare("""# SELECT ?a ?ghost
                SELECT # ?a
                * WHERE { ?z <urn:p> ?a . FILTER (str(?a) != "?ignored") }
            """).use { p ->
                assertEquals(listOf("z", "a"), p.variables)
                assertEquals(setOf("z", "a"), p.parameters.toSet())
                for (i in listOf(1, 2, 1)) {
                    val row = p.executeSelect(mapOf("?z" to iri("s$i"))).single()
                    assertEquals(iri("s$i"), row.get("z"))
                    assertEquals(iri("o$i"), row.get("a"))
                }
                assertThrows(SparklesInvalidException::class.java) {
                    p.streamSelect(mapOf("z" to iri("s1"), "\$z" to iri("s2")))
                }
                assertThrows(SparklesInvalidException::class.java) { p.executeSelect(mapOf("ghost" to iri("s1"))) }
            }
            ds.prepare("SELECT ?missing ?z ?a { ?z <urn:p> ?a }").use { p ->
                assertEquals(listOf("missing", "z", "a"), p.variables)
                p.streamSelect().use { rows ->
                    val row = rows.next()
                    assertNull(row.get("missing"))
                    assertEquals(2, row.size())
                    assertNotNull(row.get("a"))
                }
            }
        }
    }

    @Test fun repeated_reads_stay_on_the_branch_snapshot_until_end() {
        memory(1).use { ds ->
            ds.branches().create("work")
            ds.branch("work").use { work ->
                work.prepare("SELECT ?s { ?s ?p ?o }").use { p ->
                    work.begin(TxnType.READ)
                    val stream = p.streamSelect()
                    try {
                        CompletableFuture.runAsync {
                            work.load("<urn:s2> <urn:p> <urn:o2> .".byteInputStream(), Lang.NTRIPLES)
                        }.get(10, TimeUnit.SECONDS)
                        assertEquals(1, p.executeSelect().size)
                        assertTrue(stream.hasNext())
                        assertArrayEquals(booleanArrayOf(true, false), work.containsAll(listOf(quad(1), quad(2))))
                    } finally {
                        work.end()
                    }
                    stream.use { assertThrows(JenaTransactionException::class.java) { it.next() } }
                    assertEquals(2, p.executeSelect().size)
                    assertFalse(ds.contains(quad(2)))
                }
            }
        }
    }

    @Test fun graph_results_rebind_and_survive_early_close_and_rollback() {
        memory(300).use { ds ->
            ds.prepare("CONSTRUCT { ?s <urn:q> ?o } WHERE { ?s <urn:p> ?o }").use { p ->
                val first = p.streamConstruct().use { it.next() }
                assertEquals(iri("q"), first.predicate)
                assertEquals(300, p.streamConstruct().use { it.asSequence().count() })
                ds.begin(TxnType.WRITE)
                ds.add(quad(301))
                val rows = p.streamConstruct(mapOf("s" to iri("s301")))
                assertTrue(rows.hasNext())
                ds.abort()
                rows.use { assertThrows(JenaTransactionException::class.java) { it.next() } }
                assertTrue(p.executeConstruct(mapOf("s" to iri("s301"))).isEmpty())
                assertEquals(iri("s1"), p.executeConstruct(mapOf("s" to iri("s1"))).single().subject)
            }
        }
    }

    @Test fun snapshot_is_bound_before_first_pull_and_cancel_discards_buffered_rows() {
        memory(600).use { ds ->
            val p = ds.prepare("SELECT * { ?s ?p ?o }")
            val old = p.streamSelect()
            ds.load("<urn:s601> <urn:p> <urn:o601> .".byteInputStream(), Lang.NTRIPLES)
            old.use { assertEquals(600, it.asSequence().count()) }
            p.streamSelect().use { rows ->
                rows.next()
                CompletableFuture.runAsync { rows.cancel() }.get(5, TimeUnit.SECONDS)
                assertThrows(QueryCancelledException::class.java) { rows.hasNext() }
                assertFalse(rows.hasNext())
            }
            p.streamSelect().use { rows ->
                p.close()
                assertTrue(rows.hasNext())
                rows.close()
                assertFalse(rows.hasNext())
                assertThrows(NoSuchElementException::class.java) { rows.next() }
            }
        }
    }

    @Test fun detached_binding_and_prefetched_quad_do_not_depend_on_a_live_cursor() {
        memory(600).use { ds ->
            val find = ds.find()
            assertTrue(find.hasNext())
            (find as AutoCloseable).close()
            assertFalse(find.hasNext())
            val ctx = Context().set(Sparkles.FALLBACK, SparklesFallback.NEVER)
            val kept = QueryExec.dataset(ds).query("SELECT ?s ?o { ?s ?p ?o }").context(ctx).build().use { exec ->
                val rs = exec.select()
                val original = rs.next()
                val detached = original.detach()
                assertFalse(detached is BindingSparkles)
                rs.forEachRemaining { }
                assertEquals(original, detached)
                detached
            }
            assertTrue(ds.contains(null, kept.get("s"), iri("p"), kept.get("o")))
        }
    }

    @Test fun large_probes_share_a_read_and_keep_order_with_a_tiny_dictionary() {
        memory(1).use { ds ->
            val items = object : AbstractList<Quad>() {
                override val size = 9000
                override fun get(index: Int): Quad {
                    if (index == 5000) ds.load("<urn:s2> <urn:p> <urn:o2> .".byteInputStream(), Lang.NTRIPLES)
                    return quad(1 + index % 2)
                }
            }
            assertArrayEquals(BooleanArray(items.size) { it % 2 == 0 }, ds.containsAll(items))
            assertTrue(ds.contains(quad(2)))

            ds.begin(TxnType.WRITE)
            try {
                val changing = object : AbstractList<Quad>() {
                    override val size = 9000
                    override fun get(index: Int): Quad {
                        if (index == 5000) ds.deleteAny(null, iri("s1"), null, null)
                        return quad(1 + index % 2)
                    }
                }
                assertArrayEquals(BooleanArray(changing.size) { true }, ds.containsAll(changing))
                assertFalse(ds.contains(quad(1)))
            } finally {
                ds.abort()
            }
        }
    }

    @Test fun interruption_releases_buffered_results_and_prevents_probe_reads() {
        memory(300).use { ds ->
            ds.prepare("SELECT ?s WHERE { ?s ?p ?o }").use { plan ->
                plan.streamSelect().use { rows ->
                    val quads = ds.find()
                    assertTrue(rows.hasNext())
                    assertTrue(quads.hasNext())
                    try {
                        Thread.currentThread().interrupt()
                        assertThrows(QueryCancelledException::class.java) { rows.next() }
                        assertThrows(QueryCancelledException::class.java) { quads.next() }
                        assertThrows(QueryCancelledException::class.java) { ds.containsAll(listOf(quad(1))) }
                        assertTrue(Thread.currentThread().isInterrupted)
                    } finally {
                        Thread.interrupted()
                    }
                    assertFalse(rows.hasNext())
                    assertFalse(quads.hasNext())
                }
                assertEquals(300, plan.executeSelect().size)
            }
        }
    }

    @Test fun arq_reason_is_per_execution() {
        memory(1).use { ds ->
            for (mode in listOf(SparklesFallback.ALWAYS, SparklesFallback.NEVER)) {
                val ctx = Context().set(Sparkles.FALLBACK, mode).set(Sparkles.FALLBACK_REASON, "stale")
                QueryExec.dataset(ds).query("SELECT * { ?s ?p ?o }").context(ctx).build().use { exec ->
                    assertTrue(exec.select().hasNext())
                    val why = exec.context.get<String>(Sparkles.FALLBACK_REASON)
                    if (mode == SparklesFallback.ALWAYS) assertTrue(why.contains("ALWAYS")) else assertNull(why)
                }
            }
        }
    }
}
