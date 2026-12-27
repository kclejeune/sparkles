package io.github.kclejeune.sparkles.jena

import org.apache.jena.graph.NodeFactory
import org.apache.jena.query.Query
import org.apache.jena.query.QueryCancelledException
import org.apache.jena.query.QueryFactory
import org.apache.jena.query.ReadWrite
import org.apache.jena.query.Syntax
import org.apache.jena.riot.Lang
import org.apache.jena.riot.RDFParser
import org.apache.jena.sparql.JenaTransactionException
import org.apache.jena.sparql.core.DatasetGraph
import org.apache.jena.sparql.core.DatasetGraphFactory
import org.apache.jena.sparql.core.DatasetGraphFilteredView
import org.apache.jena.sparql.core.Quad
import org.apache.jena.sparql.engine.binding.BindingFactory
import org.apache.jena.sparql.exec.QueryExec
import org.apache.jena.sparql.expr.NodeValue
import org.apache.jena.sparql.function.FunctionBase1
import org.apache.jena.sparql.function.FunctionRegistry
import org.apache.jena.sparql.core.Var
import org.apache.jena.sparql.util.Context
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertThrows
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test

/**
 * The basic graph patterns that a query in ARQ runs in Sparkles (StageBatching), against
 * the same queries over Jena's own dataset. A function that only Java knows sends every
 * query here to ARQ.
 */
class StageBatchingTest {
    private val java = "urn:java:keep"

    private fun context(): Context {
        val registry = FunctionRegistry()
        registry.put(java) { _: String ->
            object : FunctionBase1() {
                override fun exec(v: NodeValue): NodeValue = NodeValue.TRUE
            }
        }
        return Context().also { FunctionRegistry.set(it, registry) }
    }

    /**
     * Two graphs of people and one of triples that both have, so that the union graph drops
     * duplicates. Blank nodes join within and between patterns.
     */
    private fun data(): String = buildString {
        append("PREFIX : <http://ex/> ")
        for (i in 0 until 60) {
            append(":p$i :age ${i % 7} ; :knows :p${(i + 1) % 60} ; :name \"n${i % 5}\"@en ; :home _:h${i % 9} .\n")
        }
        for (i in 0 until 9) append("_:h$i :city \"c${i % 2}\" ; :rooms $i .\n")
        for (g in 1..2) {
            append(":g$g {\n")
            for (i in 0 until 30) append(":p$i :likes :p${(i * g) % 30} ; :score ${i % 4} ; :at _:x${i % 3} .\n")
            append(":p1 :shared 1 . :p2 :shared 1 . _:x0 :room \"r\" . _:x1 :room \"s\" . }\n")
        }
    }

    private val batched = listOf(
        // the whole pattern, and a pattern after a filter only Java can run
        "{ ?p :age ?a ; :knows ?q . ?q :name ?n FILTER(<$java>(?a) && ?a < 3) }",
        "{ ?p :age ?a FILTER(<$java>(?a) && ?a < 5) ?p :knows ?q . ?q :age ?b FILTER(?b > ?a) }",
        // an input whose solutions repeat, and one that shares nothing with the pattern
        "{ VALUES ?p { :p1 :p1 :p2 :p3 :p3 :p99 } FILTER(<$java>(?p)) ?p :knows ?q . ?q :name ?n }",
        "{ VALUES ?z { 1 1 2 3 4 } FILTER(<$java>(?z)) ?p :rooms ?r ; :city ?c }",
        // an unbound variable of the input
        "{ VALUES (?p ?a) { (:p1 UNDEF) (:p2 2) (UNDEF 3) (:p4 5) (UNDEF UNDEF) } BIND(<$java>(?z) AS ?t) ?p :age ?a ; :name ?n }",
        "{ ?p :age ?a OPTIONAL { ?p :knows ?q . ?q :age 6 } ?q :name ?n FILTER(<$java>(?a)) }",
        // Blank nodes in the query become variables and can join on both sides of a path.
        "{ ?p :home _:b . _:b :city ?c FILTER(<$java>(?c)) }",
        "{ ?p :home _:b . _:b :city ?c . _:b :rooms|:city ?r FILTER(<$java>(?c)) }",
        // named graphs
        "{ GRAPH :g1 { ?p :likes ?q ; :score ?s . ?q :score ?t } FILTER(<$java>(?s)) }",
        "{ GRAPH ?g { ?p :likes ?q ; :at ?x . ?x :room ?r } FILTER(<$java>(?r)) }",
        "{ GRAPH :g1 { ?p :likes ?q FILTER(<$java>(?q)) ?q :score ?s ; :at ?x } }",
        "{ GRAPH <urn:x-arq:UnionGraph> { ?p :shared ?v ; :score ?s } FILTER(<$java>(?v)) }",
        // MINUS and a grouped subquery
        "{ ?p :age ?a MINUS { ?p :knows ?q . ?q :age 2 FILTER(<$java>(?q)) } }",
        "{ { SELECT ?a (COUNT(*) AS ?n) { ?p :age ?a ; :name ?m FILTER(<$java>(?m)) } GROUP BY ?a } ?p :age ?a ; :rooms? ?r }",
        // patterns with nothing to join, no variable, and a variable in every place
        "{ :p1 :age 1 ; :knows :p2 . ?p :age 0 FILTER(<$java>(?p)) }",
        "{ :p1 :age 1 ; :knows :p2 FILTER(<$java>(1)) }",
        "{ VALUES ?p { :p1 :p2 :p3 :p4 :p5 } FILTER(<$java>(?p)) ?p ?k ?v . ?v ?l ?w }",
    )

    private val findOnly = listOf(
        // The second stage would have to put the data's blank nodes in VALUES.
        "{ ?p :home ?h FILTER(<$java>(?p)) ?h :city ?c ; :rooms ?r }",
        // ARQ evaluates GRAPH and EXISTS once per outer binding, below the batch threshold.
        "{ ?p :age ?a FILTER(<$java>(?a)) GRAPH :g2 { ?p :likes ?q FILTER(<$java>(?q)) ?q :score ?s } }",
        "{ ?p :age 1 FILTER EXISTS { ?p :knows ?q . ?q :age 2 FILTER(<$java>(?q)) } }",
        // ARQ skips the pattern in a missing graph.
        "{ GRAPH :none { ?p :likes ?q ; :score ?s } FILTER(<$java>(?s)) }",
    )

    private fun load(dsg: DatasetGraph) {
        dsg.executeWrite { RDFParser.fromString(data(), Lang.TRIG).parse(dsg) }
    }

    private fun parse(pattern: String): Query =
        QueryFactory.create("PREFIX : <http://ex/> SELECT * $pattern", Syntax.syntaxARQ)

    /** The rows as a sorted list, with every blank node alike: labels differ between stores. */
    private fun rows(dsg: DatasetGraph, query: Query, context: Context): List<String> = dsg.calculateRead {
        QueryExec.dataset(dsg).query(query).context(context).build().use { exec ->
            exec.select().asSequence().map { row ->
                row.vars().asSequence().map { v -> v.varName to row.get(v) }
                    .map { (name, n) -> "$name=${if (n.isBlank) "_:" else n}" }.sorted().joinToString(" ")
            }.sorted().toList()
        }
    }

    private fun batches(body: (DatasetGraphSparkles) -> Unit): Long =
        SparklesDatasets.memory().use { ds ->
            load(ds)
            body(ds)
            ds.stats().fallbackQueries
        }

    @Test fun stages_answer_as_the_reference_dataset_does() {
        val reference = DatasetGraphFactory.createTxnMem().also(::load)
        val queries = batched + findOnly
        val fallbacks = batches { ds ->
            for (q in queries) {
                val query = parse(q)
                val expected = rows(reference, query, context())
                // only a query that runs natively adds to the engine's query time
                val before = ds.handle.queryTimeNanos.get()
                assertEquals(expected, rows(ds, query, context()), q)
                val native = ds.handle.queryTimeNanos.get() > before
                assertEquals(q in batched, native, "ran natively: $q")
            }
        }
        assertEquals(queries.size.toLong(), fallbacks)
    }

    /** A chunk numbers its input solutions in a column of its own, whatever the query calls its variables. */
    @Test fun a_variable_named_row_keeps_its_bindings() {
        val reference = DatasetGraphFactory.createTxnMem().also(::load)
        batches { ds ->
            for (q in listOf(
                // the pattern binds ?row
                "{ VALUES ?p { :p1 :p2 :p3 :p4 :p5 } FILTER(<$java>(?p)) ?p :age ?row ; :name ?n }",
                // every input solution binds it, inside and outside the pattern
                "{ VALUES ?row { :p1 :p2 :p3 :p4 :p5 } FILTER(<$java>(?row)) ?row :knows ?q . ?q :name ?n }",
                "{ VALUES (?p ?row) { (:p1 9) (:p2 8) (:p3 7) (:p4 6) (:p5 5) } FILTER(<$java>(?p)) ?p :age ?a ; :name ?n }",
                // some of them do, and the names tried next are taken as well
                "{ VALUES (?p ?row) { (:p1 1) (:p2 UNDEF) (:p3 3) (:p4 UNDEF) (:p5 0) } FILTER(<$java>(?p)) ?p :age ?row ; :name ?n }",
                "{ VALUES (?p ?row0) { (:p1 9) (:p2 8) (:p3 7) (:p4 6) (:p5 5) } FILTER(<$java>(?p)) ?p :age ?row ; :name ?row1 }",
            )) {
                val expected = rows(reference, parse(q), context())
                assertFalse(expected.isEmpty(), q)
                val before = ds.handle.queryTimeNanos.get()
                assertEquals(expected, rows(ds, parse(q), context()), q)
                assertTrue(ds.handle.queryTimeNanos.get() > before, "ran natively: $q")
            }
        }
    }

    @Test fun stages_read_the_union_default_graph() {
        val reference = DatasetGraphFactory.createTxnMem().also(::load)
        batches { ds ->
            val union = context().set(Sparkles.UNION_DEFAULT_GRAPH, true)
            for (q in listOf(
                "{ ?p :shared ?v ; :score ?s FILTER(<$java>(?v)) }",
                "{ ?p :likes ?q FILTER(<$java>(?q)) ?q :shared ?v ; :at ?x }",
                "{ GRAPH :g1 { ?p :shared ?v ; :likes ?q } FILTER(<$java>(?v)) }",
            )) {
                val asGraph = if (q.startsWith("{ GRAPH")) q else "{ GRAPH <urn:x-arq:UnionGraph> $q }"
                val expected = rows(reference, parse(asGraph), context())
                assertFalse(expected.isEmpty(), q)
                assertEquals(expected, rows(ds, parse(q), union), q)
            }
        }
    }

    @Test fun terms_that_a_query_cannot_carry_use_find() {
        val odd = listOf(
            NodeFactory.createURI("http://ex/a b"), NodeFactory.createURI("http://ex/> } #"),
            NodeFactory.createURI("http://ex/a/../b"), NodeFactory.createLiteralString("a \"b\"\n\\ \u0000 é"),
            NodeFactory.createLiteralLang("x", "en-GB"), NodeFactory.createBlankNode("b"),
        )
        val stores = listOf<DatasetGraph>(DatasetGraphFactory.createTxnMem(), SparklesDatasets.memory())
        try {
            val answers = stores.map { dsg ->
                val p = NodeFactory.createURI("http://ex/p")
                val q = NodeFactory.createURI("http://ex/q")
                dsg.executeWrite {
                    odd.forEachIndexed { i, n ->
                        val s = NodeFactory.createURI("http://ex/s$i")
                        dsg.add(Quad.defaultGraphIRI, s, p, n)
                        dsg.add(Quad.defaultGraphIRI, s, q, n)
                    }
                }
                rows(dsg, parse("{ ?s :p ?n FILTER(<$java>(?n)) ?t :q ?n }"), context())
            }
            assertEquals(odd.size, answers[0].size)
            assertEquals(answers[0], answers[1])
        } finally {
            stores.forEach(DatasetGraph::close)
        }
    }

    @Test fun an_initial_binding_reaches_the_stages() {
        val reference = DatasetGraphFactory.createTxnMem().also(::load)
        batches { ds ->
            val query = parse("{ ?p :knows ?q . ?q :name ?n FILTER(<$java>(?n)) }")
            val initial = BindingFactory.binding(Var.alloc("p"), NodeFactory.createURI("http://ex/p3"))
            val answers = listOf(reference, ds).map { dsg ->
                dsg.calculateRead {
                    QueryExec.dataset(dsg).query(query).context(context()).substitution(initial).build().use { exec ->
                        exec.select().asSequence().map { it.get("n").toString() }.toList()
                    }
                }
            }
            assertEquals(1, answers[0].size)
            assertEquals(answers[0], answers[1])
        }
    }

    @Test fun stages_read_their_own_transaction() {
        batches { ds ->
            val query = parse("{ ?p :knows ?q FILTER(<$java>(?q)) ?q :age ?a ; :fresh ?f }")
            ds.begin(ReadWrite.WRITE)
            RDFParser.fromString("PREFIX : <http://ex/> :p1 :fresh 1 . :p2 :fresh 2 .", Lang.TRIG).parse(ds)
            QueryExec.dataset(ds).query(query).context(context()).build().use {
                assertEquals(2, it.select().asSequence().count())
            }
            ds.abort()
            ds.end()
            assertEquals(emptyList<String>(), rows(ds, query, context()))
            // a later chunk must not read past the end of the transaction
            ds.begin(ReadWrite.READ)
            val open = QueryExec.dataset(ds).query(parse("{ ?p :knows ?q FILTER(<$java>(?q)) ?q :age ?a }"))
                .context(context()).build()
            val results = open.select()
            results.next()
            ds.end()
            assertThrows(JenaTransactionException::class.java) { while (results.hasNext()) results.next() }
            open.close()
        }
    }

    @Test fun a_view_that_hides_quads_hides_them_from_the_stages() {
        val g1 = NodeFactory.createURI("http://ex/g1")
        val visible = { q: Quad -> q.graph == g1 || (q.isDefaultGraph && q.predicate.uri != "http://ex/name") }
        val reference = DatasetGraphFactory.createTxnMem().also(::load)
        batches { ds ->
            for (q in listOf(
                "{ ?p :age ?a ; :name ?n FILTER(<$java>(?a)) }",
                "{ ?p :age ?a FILTER(<$java>(?a)) ?p :knows ?q ; :name ?n }",
                "{ ?p :age ?a FILTER(<$java>(?a)) ?p :knows ?q . ?q :home ?h }",
                "{ GRAPH ?g { ?p :likes ?q ; :score ?s } FILTER(<$java>(?s)) }",
            )) {
                val answers = listOf(reference, ds).map { dsg ->
                    rows(DatasetGraphFilteredView(dsg, visible, listOf(g1)), parse(q), context())
                }
                assertEquals(answers[0], answers[1], q)
                assertEquals(q.contains(":name"), answers[1].isEmpty(), q)
            }
        }
    }

    @Test fun cancelling_a_query_stops_its_stages() {
        batches { ds ->
            val query = parse("{ ?p :age ?a FILTER(<$java>(?a)) ?q :age ?b . ?r :age ?c }")
            ds.begin(ReadWrite.READ)
            try {
                val exec = QueryExec.dataset(ds).query(query).context(context()).build()
                val results = exec.select()
                assertTrue(results.hasNext())
                results.next()
                exec.abort()
                assertThrows(QueryCancelledException::class.java) { while (results.hasNext()) results.next() }
                exec.close()
            } finally {
                ds.end()
            }
            // the dataset still answers
            assertEquals(60, rows(ds, parse("{ ?p :age ?a ; :knows ?q FILTER(<$java>(?a)) }"), context()).size)
        }
    }
}
