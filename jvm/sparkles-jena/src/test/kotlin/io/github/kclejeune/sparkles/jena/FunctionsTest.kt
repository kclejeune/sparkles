package io.github.kclejeune.sparkles.jena

import org.apache.jena.datatypes.xsd.XSDDatatype
import org.apache.jena.graph.Node
import org.apache.jena.graph.NodeFactory
import org.apache.jena.query.QueryBuildException
import org.apache.jena.query.QueryCancelledException
import org.apache.jena.query.QueryExecException
import org.apache.jena.query.TxnType
import org.apache.jena.sparql.core.Quad
import org.apache.jena.sparql.exec.QueryExec
import org.apache.jena.sparql.exec.UpdateExec
import org.apache.jena.sparql.expr.ExprEvalException
import org.apache.jena.sparql.expr.NodeValue
import org.apache.jena.sparql.function.FunctionBase1
import org.apache.jena.sparql.function.FunctionBase2
import org.apache.jena.sparql.function.FunctionRegistry
import org.apache.jena.sparql.util.Context
import org.apache.jena.update.UpdateAction
import org.junit.jupiter.api.Assertions.*
import org.junit.jupiter.api.Test
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/** Java functions that Sparkles' engine calls (P03 §7, P04 §3.5). */
class FunctionsTest {
    private val double = "urn:test:double"
    private val join = "urn:test:join"

    private fun int(i: Int): Node = NodeFactory.createLiteralDT(i.toString(), XSDDatatype.XSDinteger)

    private fun intOf(n: Node?): Int? = n?.literalLexicalForm?.toInt()

    /** Doubles integers, counts crossings and refuses anything else. */
    private class Doubling(private val crossings: AtomicInteger = AtomicInteger()) : SparklesBatchFunction {
        val rows = AtomicInteger()
        fun crossings() = crossings.get()
        override fun callBatch(rows: List<List<Node>>): List<Node?> {
            crossings.incrementAndGet()
            this.rows.addAndGet(rows.size)
            return rows.map { row ->
                row[0].takeIf { it.isLiteral }?.literalLexicalForm?.toIntOrNull()
                    ?.let { NodeFactory.createLiteralDT((it * 2).toString(), XSDDatatype.XSDinteger) }
            }
        }
    }

    /** Joins the text of its arguments, sorted, and counts the accumulators that are open. */
    private class Joining(private val open: AtomicInteger) : SparklesAccumulator {
        private val parts = ArrayList<String>()
        init { open.incrementAndGet() }
        override fun add(arguments: List<Node>) {
            val part = arguments.joinToString("-") { it.literalLexicalForm }
            when (part) {
                "bad" -> throw ExprEvalException("bad")
                "fatal" -> throw IllegalStateException("secret value")
            }
            parts.add(part)
        }
        override fun result(): Node? = if (parts.isEmpty()) null else NodeFactory.createLiteralString(parts.sorted().joinToString(" "))
        override fun close() { open.decrementAndGet() }
    }

    private fun functions(f: SparklesBatchFunction): SparklesFunctions =
        SparklesFunctions.builder().batchFunction(double, 1, 1, SparklesVolatility.IMMUTABLE, f).build()

    private fun open(functions: SparklesFunctions?): DatasetGraphSparkles =
        SparklesDatasets.memory(SparklesOptions.builder().functions(functions).build())

    private fun fill(ds: DatasetGraphSparkles, n: Int) = ds.executeWrite {
        val p = NodeFactory.createURI("urn:v")
        for (i in 0 until n) ds.add(Quad.defaultGraphIRI, NodeFactory.createURI("urn:s$i"), p, int(i))
    }

    private fun rows(ds: DatasetGraphSparkles, query: String, vararg vars: String, context: Context = Context()): List<List<Node?>> =
        QueryExec.dataset(ds).query(query).context(context).build().use { q ->
            q.select().asSequence().map { b -> vars.map { b.get(it) } }.toList()
        }

    @Test fun a_function_is_called_with_batches_of_solutions() {
        val f = Doubling()
        open(functions(f)).use { ds ->
            fill(ds, 100_000)
            val out = rows(ds, "SELECT ?x ?y { ?s <urn:v> ?x BIND(<$double>(?x) AS ?y) }", "x", "y")
            assertEquals(100_000, out.size)
            assertTrue(out.all { (x, y) -> intOf(y) == 2 * intOf(x)!! })
            assertEquals(100_000, f.rows.get())
            assertTrue(f.crossings() <= 100, "${f.crossings()} crossings")
            assertEquals(1, ds.stats().nativeQueries)
            assertEquals(0, ds.stats().fallbackQueries)
        }
    }

    @Test fun a_small_query_that_counts_a_function_calls_it() {
        val f = Doubling()
        open(functions(f)).use { ds ->
            fill(ds, 3)
            for (count in listOf("COUNT(<$double>(?o))", "COUNT(DISTINCT <$double>(?o))")) {
                val n = rows(ds, "SELECT ($count AS ?n) WHERE { <urn:s1> <urn:v> ?o }", "n").single().single()
                assertEquals(1, intOf(n), count)
            }
            assertEquals(2, f.rows.get())
            assertEquals(0, ds.stats().smallQueries)
        }
    }

    @Test fun a_prepared_plan_calls_the_functions_of_its_dataset() {
        val f = Doubling()
        open(functions(f)).use { ds ->
            fill(ds, 3)
            ds.prepare("SELECT ?y { ?s <urn:v> ?x BIND(<$double>(?x) AS ?y) } ORDER BY ?y").use { plan ->
                repeat(2) {
                    val answer = plan.executeSelect().map { intOf(it.get("y")) }
                    assertEquals(listOf<Int?>(0, 2, 4), answer)
                }
            }
            assertEquals(6, f.rows.get())
        }
    }

    @Test fun a_row_function_sees_every_kind_of_term() {
        val same = SparklesFunctions.builder().function(double, 1) { it[0] }.build()
        open(same).use { ds ->
            ds.executeWrite {
                UpdateAction.parseExecute(
                    """INSERT DATA { _:b <urn:v> <urn:iri>, "text", "fr"@fr, 1.50, "x"^^<urn:type>, _:c, <<( <urn:a> <urn:b> _:b )>> .
                       _:b <urn:v> "multi\nline é 😀" }""", ds,
                )
            }
            val out = rows(ds, "SELECT ?x ?y { ?s <urn:v> ?x BIND(<$double>(?x) AS ?y) }", "x", "y")
            assertEquals(8, out.size)
            for ((x, y) in out) assertEquals(x, y)
        }
    }

    @Test fun errors_of_a_function_are_the_rows_or_the_querys() {
        val f = SparklesFunctions.builder().function(double, 1) {
            when (val x = intOf(it[0])!!) {
                1 -> null
                2 -> throw ExprEvalException("two")
                99 -> throw IllegalStateException("secret value")
                else -> int(x * 2)
            }
        }.build()
        open(f).use { ds ->
            val query = "SELECT ?y { VALUES ?x { 0 1 2 3 } BIND(COALESCE(<$double>(?x), -1) AS ?y) }"
            assertEquals(listOf(0, -1, -1, 6), rows(ds, query, "y").map { intOf(it[0]) })
            val e = assertThrows(SparklesInvalidException::class.java) { rows(ds, query.replace("3 }", "99 }"), "y") }
            assertTrue(e.message!!.contains("java.lang.IllegalStateException"), e.message)
            assertFalse(e.message!!.contains("secret"), e.message)
            // An arm that is not chosen calls nothing.
            assertEquals(listOf(7), rows(ds, "SELECT (IF(true, 7, <$double>(99)) AS ?y) {}", "y").map { intOf(it[0]) })
        }
        val short = functions { rows -> rows.drop(1).map { it[0] } }
        open(short).use { ds ->
            assertThrows(SparklesInvalidException::class.java) { rows(ds, "SELECT (<$double>(1) AS ?y) {}", "y") }
        }
    }

    @Test fun aggregates_take_any_number_of_arguments() {
        val open = AtomicInteger()
        val f = SparklesFunctions.builder()
            .aggregate(join, 2) { Joining(open) }
            .aggregate("urn:test:one", 1) { Joining(open) }
            .aggregate("urn:test:none", 0) { Joining(open) }
            .build()
        open(f).use { ds ->
            val values = "VALUES (?g ?a ?b) { (1 'x' 'y') (1 'x' 'y') (2 'z' 'w') }"
            fun text(query: String) = rows(ds, query, "r").map { it[0]?.literalLexicalForm }
            assertEquals(listOf("x-y x-y", "z-w"), text("SELECT ?g (AGG <$join>(?a, ?b) AS ?r) { $values } GROUP BY ?g ORDER BY ?g"))
            assertEquals(listOf("x-y z-w"), text("SELECT (AGG <$join>(DISTINCT ?a, ?b) AS ?r) { $values }"))
            assertEquals(listOf("  "), text("SELECT (AGG <urn:test:none>() AS ?r) { $values }"))
            assertEquals(listOf("x x z"), text("SELECT (AGG <urn:test:one>(?a) AS ?r) { $values }"))
            // No value for an empty group, and an expression error, leave it unbound.
            assertEquals(listOf(null), text("SELECT (AGG <$join>(?a, ?b) AS ?r) { VALUES (?a ?b) {} }"))
            assertEquals(listOf(null), text("SELECT (AGG <urn:test:one>(?a) AS ?r) { VALUES ?a { 'x' 'bad' } }"))
            assertThrows(SparklesInvalidException::class.java) { text("SELECT (AGG <urn:test:one>(?a) AS ?r) { VALUES ?a { 'x' 'fatal' } }") }
            // The solutions before a failed argument have reached the accumulator.
            assertThrows(SparklesInvalidException::class.java) { text("SELECT (AGG <urn:test:one>(?a) AS ?r) { VALUES ?a { 'fatal' UNDEF } }") }
            assertThrows(SparklesInvalidException::class.java) { text("SELECT (AGG <$join>(?a) AS ?r) { $values }") }
            assertEquals(0, open.get(), "every accumulator is closed")
            assertEquals(0, ds.stats().fallbackQueries)
        }
    }

    @Test fun a_failure_to_close_an_accumulator_ends_the_query() {
        val closed = AtomicInteger()
        var failure: RuntimeException = IllegalStateException("secret value")
        val f = SparklesFunctions.builder().aggregate(join, 1) {
            object : SparklesAccumulator {
                override fun add(arguments: List<Node>) {
                    if (intOf(arguments[0]) == 0) throw ExprEvalException("zero")
                }
                override fun result(): Node? = int(1)
                override fun close() { closed.incrementAndGet(); throw failure }
            }
        }.build()
        open(f).use { ds ->
            // The group ends with a value, at an unbound argument or at an error of `add`.
            val queries = listOf("1", "1 UNDEF", "0").map { "SELECT (AGG <$join>(?v) AS ?r) { VALUES ?v { $it } }" }
            for (query in queries) {
                closed.set(0)
                val e = assertThrows(SparklesInvalidException::class.java, { rows(ds, query, "r") }, query)
                assertTrue(e.message!!.contains("java.lang.IllegalStateException"), e.message)
                assertFalse(e.message!!.contains("secret"), e.message)
                assertEquals(1, closed.get(), query)
            }
            failure = ExprEvalException("close")
            closed.set(0)
            assertNull(rows(ds, queries[1], "r").single().single())
            assertEquals(1, closed.get())
        }
    }

    @Test fun an_aggregate_over_many_solutions_keeps_one_accumulator() {
        val open = AtomicInteger()
        val made = AtomicInteger()
        val f = SparklesFunctions.builder().aggregate(join, 1) { made.incrementAndGet(); Joining(open) }.build()
        open(f).use { ds ->
            fill(ds, 5000)
            val r = rows(ds, "SELECT (AGG <$join>(?x) AS ?r) { ?s <urn:v> ?x }", "r").single().single()!!
            assertEquals(5000, r.literalLexicalForm.split(' ').size)
            assertEquals(1, made.get())
            assertEquals(0, open.get())
        }
    }

    @Test fun updates_call_functions_and_a_failure_ends_the_transaction() {
        val fail = AtomicBoolean()
        val f = SparklesFunctions.builder().function(double, 1) { if (fail.get()) throw IllegalStateException() else int(intOf(it[0])!! * 2) }.build()
        open(f).use { ds ->
            fill(ds, 3)
            val update = "INSERT { ?s <urn:d> ?y } WHERE { ?s <urn:v> ?x BIND(<$double>(?x) AS ?y) }"
            UpdateAction.parseExecute(update, ds)
            val query = "SELECT ?y { ?s <urn:d> ?y } ORDER BY ?y"
            assertEquals(listOf(0, 2, 4), rows(ds, query, "y").map { intOf(it[0]) })
            assertEquals(0, ds.stats().fallbackUpdates)
            fail.set(true)
            assertThrows(RuntimeException::class.java) { UpdateAction.parseExecute("INSERT DATA { <urn:a> <urn:b> 1 } ; $update", ds) }
            assertEquals(0, rows(ds, "SELECT ?o { <urn:a> ?p ?o }", "o").size)
            fail.set(false)
            UpdateAction.parseExecute(update, ds)
            assertEquals(3, rows(ds, query, "y").size)
        }
    }

    @Test fun a_query_can_bring_its_own_functions() {
        open(functions(Doubling())).use { ds ->
            val query = "SELECT (<$double>(4) AS ?y) {}"
            val own = Context().set(Sparkles.FUNCTIONS, SparklesFunctions.builder().function(double, 1) { int(-1) }.build())
            assertEquals(8, intOf(rows(ds, query, "y").single().single()))
            assertEquals(-1, intOf(rows(ds, query, "y", context = own).single().single()))
        }
    }

    @Test fun a_query_that_needs_arq_does_not_lose_a_registered_function() {
        val registry = FunctionRegistry.createFrom(FunctionRegistry.get())
        registry.put("urn:test:impure") { object : FunctionBase1() { override fun exec(v: NodeValue) = v } }
        val open = AtomicInteger()
        val f = SparklesFunctions.builder().function(double, 1) { it[0] }.aggregate(join, 1) { Joining(open) }.build()
        open(f).use { ds ->
            fun context() = Context().also { FunctionRegistry.set(it, registry) }
            for (query in listOf(
                "SELECT (<urn:test:impure>(<$double>(1)) AS ?y) {}",
                "SELECT (<urn:test:impure>(AGG <$join>(?x)) AS ?y) { VALUES ?x { 'a' } }",
            )) {
                val e = assertThrows(QueryExecException::class.java) { rows(ds, query, "y", context = context()) }
                assertTrue(e.message!!.contains("registered with Sparkles"), e.message)
            }
            val always = context().set(Sparkles.FALLBACK, SparklesFallback.ALWAYS)
            assertThrows(QueryExecException::class.java) { rows(ds, "SELECT (<$double>(1) AS ?y) {}", "y", context = always) }
        }
    }

    /** A Jena function that declares itself pure, and counts the solutions it sees. */
    private class PureJoin(private val calls: AtomicInteger) : FunctionBase2(), SparklesPureFunction {
        override fun exec(a: NodeValue, b: NodeValue): NodeValue {
            calls.incrementAndGet()
            if (!a.isInteger) throw ExprEvalException("not an integer")
            return NodeValue.makeString(a.integer.add(b.integer).toString() + "!")
        }
    }

    private class ImpureJoin : FunctionBase2() {
        override fun exec(a: NodeValue, b: NodeValue): NodeValue {
            if (!a.isInteger) throw ExprEvalException("not an integer")
            return NodeValue.makeString(a.integer.add(b.integer).toString() + "!")
        }
    }

    @Test fun a_pure_jena_function_runs_natively_with_arqs_answer() {
        val iri = "urn:test:pure"
        val calls = AtomicInteger()
        fun context(pure: Boolean): Context {
            val registry = FunctionRegistry.createFrom(FunctionRegistry.get())
            registry.put(iri) { if (pure) PureJoin(calls) else ImpureJoin() }
            return Context().also { FunctionRegistry.set(it, registry) }
        }
        open(null).use { ds ->
            fill(ds, 3000)
            val pure = context(true)
            for (query in listOf(
                "SELECT ?x ?y { ?s <urn:v> ?x BIND(<$iri>(?x, 1) AS ?y) } ORDER BY ?x",
                "SELECT ?x ?y { ?s <urn:v> ?x BIND(<$iri>(IF(?x < 10, 'a', ?x), 1) AS ?y) } ORDER BY ?x",
                "SELECT ?x { ?s <urn:v> ?x FILTER(<$iri>(?x, 1) = '8!') }",
            )) {
                val native = ds.stats().nativeQueries
                val fallback = ds.stats().fallbackQueries
                val answer = rows(ds, query, "x", "y", context = pure)
                assertEquals(native + 1, ds.stats().nativeQueries, query)
                assertEquals(rows(ds, query, "x", "y", context = context(false)), answer, query)
                assertEquals(fallback + 1, ds.stats().fallbackQueries, query)
            }
            assertTrue(calls.get() > 0)
            // NEVER refuses the other functions of the registry and not this one.
            val never = pure.copy().set(Sparkles.FALLBACK, SparklesFallback.NEVER)
            assertEquals("3!", rows(ds, "SELECT (<$iri>(1, 2) AS ?y) {}", "y", context = never).single().single()!!.literalLexicalForm)
            // A wrong number of arguments is ARQ's to report, as for any function of its registry.
            assertThrows(QueryBuildException::class.java) { rows(ds, "SELECT (<$iri>(1) AS ?y) {}", "y", context = pure) }
            UpdateExec.dataset(ds).context(pure).update(
                "INSERT { ?s <urn:p> ?y } WHERE { ?s <urn:v> ?x FILTER(?x < 2) BIND(<$iri>(?x, 1) AS ?y) }",
            ).execute()
            assertEquals(0, ds.stats().fallbackUpdates)
            assertEquals(listOf("1!", "2!"), rows(ds, "SELECT ?y { ?s <urn:p> ?y } ORDER BY ?y", "y").map { it[0]!!.literalLexicalForm })
        }
    }

    @Test fun a_function_that_uses_its_own_dataset_fails_without_a_deadlock() {
        var target: DatasetGraphSparkles? = null
        val f = SparklesFunctions.builder().function(double, 1) {
            // Suppressing the refusal does not hide it from the query.
            runCatching {
                target!!.begin(TxnType.WRITE)
                try { target!!.add(Quad.defaultGraphIRI, it[0], it[0], it[0]) } finally { target!!.end() }
            }
            it[0]
        }.build()
        open(f).use { ds ->
            target = ds
            val query = "SELECT (<$double>(1) AS ?y) {}"
            // In a write transaction, the function would wait for its own query's lock.
            for (write in listOf(false, true)) {
                val failure = java.util.concurrent.CompletableFuture.supplyAsync {
                    if (write) ds.begin(TxnType.WRITE)
                    try {
                        runCatching { rows(ds, query, "y") }
                    } finally {
                        if (write) { ds.abort(); ds.end() }
                    }
                }.get(30, TimeUnit.SECONDS)
                assertTrue(failure.isFailure, "in a write transaction: $write")
            }
            fill(ds, 1)
        }
    }

    @Test fun a_function_cannot_close_its_own_dataset() {
        var close: () -> Unit = {}
        val f = SparklesFunctions.builder().function(double, 1) {
            // Another dataset is the function's own business.
            SparklesDatasets.memory().close()
            runCatching { close() }
            it[0]
        }.build()
        SparklesCatalog.memory(SparklesOptions.builder().functions(f).build()).use { catalog ->
            val ds = catalog.create("a")
            fill(ds, 2)
            val query = "SELECT ?y { ?s <urn:v> ?x BIND(<$double>(?x) AS ?y) }"
            val update = "INSERT { ?s <urn:d> ?y } WHERE { ?s <urn:v> ?x BIND(<$double>(?x) AS ?y) }"
            for (target in listOf<() -> Unit>({ ds.close() }, { catalog.close() })) {
                close = target
                for (run in listOf<() -> Unit>({ rows(ds, query, "y") }, { UpdateAction.parseExecute(update, ds) })) {
                    // The update runs on a thread that has no transaction in Java.
                    val outcome = java.util.concurrent.CompletableFuture.supplyAsync { runCatching(run) }.get(30, TimeUnit.SECONDS)
                    assertTrue(outcome.isFailure)
                    assertFalse(ds.isClosed())
                    assertEquals(1, catalog.list().size)
                }
            }
            close = {}
            assertEquals(2, rows(ds, query, "y").size)
            assertEquals(0, rows(ds, "SELECT ?s { ?s <urn:d> ?y }", "s").size)
        }
    }

    @Test fun a_function_cannot_write_into_its_callers_transaction() {
        val iri = NodeFactory.createURI("urn:x")
        var target: DatasetGraphSparkles? = null
        val f = SparklesFunctions.builder().function(double, 1) {
            runCatching { target!!.add(Quad.defaultGraphIRI, iri, iri, it[0]) }
            it[0]
        }.build()
        open(f).use { ds ->
            target = ds
            ds.executeWrite {
                ds.add(Quad.defaultGraphIRI, iri, iri, int(1))
                assertThrows(RuntimeException::class.java) { rows(ds, "SELECT (<$double>(2) AS ?y) {}", "y") }
                // The transaction is the caller's again.
                ds.add(Quad.defaultGraphIRI, iri, iri, int(3))
            }
            assertEquals(listOf(1, 3), ds.find().asSequence().map { intOf(it.`object`) }.toList().sortedBy { it })
        }
    }

    @Test fun a_cancelled_query_stops_between_batches() {
        val started = java.util.concurrent.CountDownLatch(1)
        val slow = Doubling()
        val f = functions { rows -> started.countDown(); Thread.sleep(20); slow.callBatch(rows) }
        open(f).use { ds ->
            fill(ds, 200_000)
            val q = QueryExec.dataset(ds).query("SELECT (SUM(<$double>(?x)) AS ?y) { ?s <urn:v> ?x }").build()
            val aborter = Thread { started.await(); q.abort() }.also { it.start() }
            assertThrows(QueryCancelledException::class.java) { q.use { it.select().hasNext() } }
            aborter.join()
            assertTrue(slow.rows.get() < 200_000)
        }
    }

    @Test fun registration_is_checked_when_it_is_built() {
        val b = SparklesFunctions.builder().function(double, 1) { it[0] }
        assertThrows(IllegalArgumentException::class.java) { b.function(double, 1) { it[0] } }
        assertThrows(IllegalArgumentException::class.java) { b.function("urn:x", 129) { it[0] } }
        assertThrows(IllegalArgumentException::class.java) { b.aggregate("urn:x", -1) { Joining(AtomicInteger()) } }
        assertEquals(setOf(double), b.build().functions)
        for (iri in listOf("relative", "http://www.w3.org/2001/XMLSchema#integer", "http://jena.apache.org/ARQ/function#sqrt")) {
            assertThrows(SparklesInvalidException::class.java, {
                SparklesFunctions.builder().function(iri, 1) { it[0] }.build()
            }, iri)
        }
    }
}
