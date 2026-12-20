package io.github.kclejeune.sparkles.jena

import org.apache.jena.ontapi.OntSpecification
import org.apache.jena.ontapi.model.OntClass
import org.apache.jena.query.ReadWrite
import org.apache.jena.update.UpdateAction
import org.junit.jupiter.api.Assertions.*
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.io.TempDir

/** Spec F21 Phase 2 on the JVM: jena-ontapi over a Sparkles graph, and the native handle. */
class OntologyTest {
    @Test fun fetched_imports_require_a_live_dataset() {
        SparklesDatasets.memory().use { ds ->
            val read = OntologyRead(fetchImports = true)
            assertTrue(ds.ontology().summary(read).get("fetchedImports").asArray.isEmpty())
            assertThrows(IllegalArgumentException::class.java) {
                ds.ontology().summary(read.copy(at = "commit:0"))
            }
            ds.begin(ReadWrite.READ)
            try {
                assertThrows(RuntimeException::class.java) { ds.ontology().summary(read) }
            } finally {
                ds.end()
            }
        }
    }

    @Test fun strict_materialized_browse_preserves_source_and_read_only_hierarchy() {
        SparklesDatasets.memory().use { ds ->
            UpdateAction.parseExecute("""$prefixes INSERT DATA {
                :A a owl:Class; rdfs:subClassOf :B . :B a owl:Class; rdfs:subClassOf :C . :C a owl:Class .
                :p a owl:ObjectProperty; rdfs:subPropertyOf :q .
                :q a owl:ObjectProperty; rdfs:subPropertyOf :r . :r a owl:ObjectProperty .
                :i a owl:NamedIndividual, :A .
            }""", ds)
            val onto = ds.ontology()
            // the dataset keeps the classification of the terminology alone
            onto.classify(query = ClassifyQuery(threads = 1, assertions = false))
            val classified = ds.headCommit().seq
            val roots = onto.keptClassification(OntologyRead(at = "commit:$classified"), KeptClassificationQuery(part = "roots"))
            val children = onto.keptClassification(OntologyRead(at = "commit:$classified"), KeptClassificationQuery(part = "children", about = "http://ex.org/C", resultId = roots.get("result").asObject.getString("resultId")))
            assertEquals(listOf("http://ex.org/B"), children.get("page").asObject.get("items").asArray.map { it.asObject.getString("iri") })
            ds.reasoning().run()
            val at = ds.headCommit().seq
            val read = OntologyRead(at = "commit:$at", inferences = true)
            val page = onto.hierarchy("http://ex.org/r", read, kind = "objectProperty")
            assertEquals(listOf("http://ex.org/q"), page.get("children").asArray.map { it.asObject.getString("iri") })
            val source = page.get("inferenceSource").asObject
            assertEquals(at, source.getNumber("producerCommit").toLong())
            val pinned = read.copy(sourceId = source.getString("sourceId"))
            val individual = onto.individuals(pinned, iri = "http://ex.org/i")
            val types = individual.get("individuals").asArray[0].asObject.get("types").asArray.map { it.asObject.getString("iri") }
            assertTrue(types.containsAll(listOf("http://ex.org/A", "http://ex.org/B", "http://ex.org/C")))
            val frame = onto.term("http://ex.org/i", pinned)
            assertEquals(source.toString(), frame.get("inferenceSource").toString())
            assertTrue(frame.get("axioms").asArray.any { it.asObject.getString("graph") == "urn:x-sparkles:inferred" && it.asObject.getString("ofn").contains("http://ex.org/C") })
            assertEquals(at, ds.headCommit().seq)
            ds.reasoning().clear()
            assertThrows(RuntimeException::class.java) { onto.hierarchy(read = pinned) }
        }
    }

    private val prefixes = """
        PREFIX : <http://ex.org/>
        PREFIX owl: <http://www.w3.org/2002/07/owl#>
        PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
    """.trimIndent()

    private fun a1(ds: DatasetGraphSparkles, graph: String = "http://ex.org/onto") {
        UpdateAction.parseExecute(
            """$prefixes
            INSERT DATA { GRAPH <$graph> {
              :onto a owl:Ontology .
              :Professor a owl:Class . :Course a owl:Class . :teaches a owl:ObjectProperty .
              :Professor rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :teaches ; owl:someValuesFrom :Course ] .
            } }""",
            ds,
        )
    }

    /** A9: OntModel over a Sparkles graph lists the classes of A1, and a transaction's edits make one commit. */
    @Test fun ontapi_reads_the_graph_and_writes_in_the_callers_transaction() {
        SparklesDatasets.memory().use { ds ->
            a1(ds)
            val m = SparklesOnt.model(ds, "http://ex.org/onto", OntSpecification.OWL2_DL_MEM)
            val classes = m.classes().map { it.uri }.toList().filterNotNull().sorted()
            assertEquals(listOf("http://ex.org/Course", "http://ex.org/Professor"), classes)
            val professor = m.getOntClass("http://ex.org/Professor")!!
            assertEquals(1L, professor.superClasses(true).filter { !it.isURIResource }.count())
            val before = ds.headCommit().seq
            ds.begin(ReadWrite.WRITE)
            try {
                val person: OntClass = m.createOntClass("http://ex.org/Person")
                professor.addSuperClass(person)
                ds.commit()
            } finally {
                ds.end()
            }
            assertEquals(before + 1, ds.headCommit().seq, "one Sparkles commit")
            val g = ds.getGraph(org.apache.jena.graph.NodeFactory.createURI("http://ex.org/onto"))
            assertTrue(g.contains(
                org.apache.jena.graph.NodeFactory.createURI("http://ex.org/Professor"),
                org.apache.jena.vocabulary.RDFS.subClassOf.asNode(),
                org.apache.jena.graph.NodeFactory.createURI("http://ex.org/Person"),
            ))
            // a new model reads what the edit wrote
            val again = SparklesOnt.model(ds, "http://ex.org/onto")
            assertNotNull(again.getOntClass("http://ex.org/Person"))
        }
    }

    /** An aborted transaction undoes the model's additions and deletions in its copy too. */
    @Test fun an_aborted_transaction_leaves_the_model_as_the_dataset_is() {
        SparklesDatasets.memory().use { ds ->
            a1(ds)
            val m = SparklesOnt.model(ds, "http://ex.org/onto")
            val before = ds.headCommit().seq
            ds.begin(ReadWrite.WRITE)
            try {
                m.createOntClass("urn:X")
                m.getOntClass("http://ex.org/Course")!!.removeProperties()
                assertNotNull(m.getOntClass("urn:X"), "the transaction sees its own writes")
                ds.abort()
            } finally {
                ds.end()
            }
            assertEquals(before, ds.headCommit().seq)
            assertNull(m.getOntClass("urn:X"))
            assertNotNull(m.getOntClass("http://ex.org/Course"))
            assertEquals(SparklesOnt.graph(ds, "http://ex.org/onto").size(), m.graph.size())
            // a committed transaction keeps its writes
            ds.begin(ReadWrite.WRITE)
            try {
                m.createOntClass("urn:Y")
                ds.commit()
            } finally {
                ds.end()
            }
            assertNotNull(m.getOntClass("urn:Y"))
            assertNotNull(SparklesOnt.model(ds, "http://ex.org/onto").getOntClass("urn:Y"))
        }
    }

    /** A read on another thread during a transaction keeps the transaction's writes, which then commit. */
    @Test fun a_read_on_another_thread_keeps_an_open_transactions_writes() {
        SparklesDatasets.memory().use { ds ->
            a1(ds)
            val m = SparklesOnt.model(ds, "http://ex.org/onto")
            ds.begin(ReadWrite.WRITE)
            try {
                m.createOntClass("urn:X")
                val other = Thread { m.classes().count() }
                other.start()
                other.join()
                ds.commit()
            } finally {
                ds.end()
            }
            assertNotNull(m.getOntClass("urn:X"))
            assertNotNull(SparklesOnt.model(ds, "http://ex.org/onto").getOntClass("urn:X"))
        }
    }

    /**
     * A write on another thread that waits for a transaction which then aborts leaves the
     * model with that write: an addition stays, and a removal stays removed.
     */
    @Test fun a_write_that_waits_for_an_aborted_transaction_stays() {
        val t = org.apache.jena.graph.Triple.create(
            org.apache.jena.graph.NodeFactory.createURI("urn:s"),
            org.apache.jena.vocabulary.RDFS.label.asNode(),
            org.apache.jena.graph.NodeFactory.createLiteralString("x"),
        )
        for (adding in listOf(true, false)) {
            SparklesDatasets.memory(SparklesOptions.builder().autocommit(true).build()).use { ds ->
                a1(ds)
                val m = SparklesOnt.model(ds, "http://ex.org/onto")
                val g = m.graph
                if (!adding) g.add(t)
                ds.begin(ReadWrite.WRITE)
                val other = Thread { if (adding) g.add(t) else g.delete(t) }
                try {
                    if (adding) g.add(t) else g.delete(t)
                    other.start()
                    awaitWriterWait(other)
                } finally {
                    ds.abort()
                    ds.end()
                }
                other.join()
                val stored = SparklesOnt.graph(ds, "http://ex.org/onto").contains(t)
                assertEquals(adding, stored, "the dataset after the other thread's write")
                assertEquals(stored, g.contains(t), "the model keeps the committed write")
            }
        }
    }

    /**
     * Wait until `thread` is in the native start of its own write transaction, which waits
     * for the writer lock that this thread's transaction holds.
     */
    private fun awaitWriterWait(thread: Thread) {
        val until = System.nanoTime() + 10_000_000_000L
        while (thread.stackTrace.none { it.methodName.startsWith("uniffi_sparkles_ffi_fn_method_ffidataset_begin_write") }) {
            assertTrue(System.nanoTime() < until) {
                "the other thread never waited for the writer lock: " +
                    thread.stackTrace.joinToString { "${it.className}.${it.methodName}" }
            }
            Thread.sleep(5)
        }
    }

    /**
     * A transaction that follows a committed one without a read in between, and aborts,
     * leaves the model with the committed state, for an addition, a deletion and a
     * removal by pattern.
     */
    @Test fun successive_transactions_keep_the_committed_state() {
        val s = org.apache.jena.graph.NodeFactory.createURI("urn:s")
        val label = org.apache.jena.vocabulary.RDFS.label.asNode()
        val t = org.apache.jena.graph.Triple.create(s, label, org.apache.jena.graph.NodeFactory.createLiteralString("x"))
        for (op in listOf("add", "delete", "remove")) {
            SparklesDatasets.memory().use { ds ->
                a1(ds)
                val m = SparklesOnt.model(ds, "http://ex.org/onto")
                val g = m.graph
                fun txn(commit: Boolean, write: () -> Unit) {
                    ds.begin(ReadWrite.WRITE)
                    try {
                        write()
                        if (commit) ds.commit() else ds.abort()
                    } finally {
                        ds.end()
                    }
                }
                // the committed transactions set the state the last one changes
                txn(true) { g.add(t) }
                if (op == "add") txn(true) { g.delete(t) }
                txn(false) {
                    when (op) {
                        "add" -> g.add(t)
                        "delete" -> g.delete(t)
                        else -> g.remove(s, null, null)
                    }
                }
                val stored = SparklesOnt.graph(ds, "http://ex.org/onto").contains(t)
                assertEquals(op != "add", stored, op)
                assertEquals(stored, g.contains(t), op)
            }
        }
    }

    /** The copy holds a larger ontology in full: it is filled by one native read, not by batches. */
    @Test fun the_model_copies_a_large_graph_in_one_read() {
        SparklesDatasets.memory().use { ds ->
            val body = StringBuilder()
            for (n in 0 until 10_000) body.append(":C$n a owl:Class . :C$n rdfs:subClassOf :C${n + 1} .\n")
            UpdateAction.parseExecute("$prefixes INSERT DATA { GRAPH <http://ex.org/big> { $body } }", ds)
            val g = SparklesOnt.graph(ds, "http://ex.org/big")
            assertEquals(20_000, g.size())
            val m = SparklesOnt.model(ds, "http://ex.org/big")
            assertEquals(10_000L, m.classes().count())
        }
    }

    @Test fun the_native_handle_reads_checks_edits_and_diffs(@TempDir dir: java.nio.file.Path) {
        // on disk, so that the diff can read the earlier commit
        SparklesDatasets.open(dir.resolve("db")).use { ds ->
            a1(ds)
            val read = OntologyRead(graph = "http://ex.org/onto")
            val onto = ds.ontology()
            assertEquals("http://ex.org/onto", onto.summary(read).get("header").asObject.getString("iri"))
            val page = SparklesOnt.axioms(ds, "http://ex.org/onto", AxiomQuery(types = listOf("SubClassOf")))
            assertEquals(1, page.getNumber("total").toInt())
            val axiom = page.get("axioms").asArray[0].asObject.get("axiom")
            val check = SparklesOnt.check(ds, "http://ex.org/onto", listOf("el", "ql"))
            assertTrue(check.getBoolean("conforms"))
            assertEquals(2, check.get("reports").asArray.size)
            // roadmap item 540: the entity accessors
            val classes = SparklesOnt.entities(ds, "http://ex.org/onto", listOf("Class"))
            assertEquals(2, classes.getNumber("total").toInt())
            val prof = SparklesOnt.entity(ds, "http://ex.org/Professor", "http://ex.org/onto")
            val sup = prof.get("class").asObject.get("superClasses").asArray[0].asObject
            assertEquals("ObjectSomeValuesFrom", sup.get("expression").asObject.getString("type"))
            assertThrows(SparklesNotFoundException::class.java) { onto.entity("http://ex.org/nothing", read) }
            // roadmap item 616: the entity search, by the local name here
            val found = SparklesOnt.search(ds, "prof", "http://ex.org/onto")
            assertEquals("http://ex.org/Professor", found.get("results").asArray[0].asObject.getString("iri"))
            val typo = onto.search("profesor", read, kinds = listOf("class")).get("results").asArray[0].asObject
            assertEquals("http://ex.org/Professor", typo.getString("iri"))
            assertEquals("fuzzy", typo.get("match").asObject.getString("kind"))
            // the browser's reads: one hierarchy level and one entity
            val roots = SparklesOnt.hierarchy(ds, null, "http://ex.org/onto")
            assertTrue(roots.get("children").asArray.size > 0)
            val tree = onto.hierarchy("http://ex.org/Professor", read, ancestors = true)
            assertEquals("http://ex.org/Professor", tree.get("node").asObject.getString("iri"))
            val term = SparklesOnt.term(ds, "http://ex.org/Professor", "http://ex.org/onto")
            assertEquals(listOf("class"), term.get("kinds").asArray.map { it.asString.value() })
            assertTrue(term.get("axioms").asArray.any { it.asObject.getString("type") == "SubClassOf" })
            val before = ds.headCommit().seq
            val done = SparklesOnt.edit(
                ds,
                AxiomChange(add = listOf("SubClassOf(<http://ex.org/Course> owl:Thing)"), remove = listOf(axiom)),
                "http://ex.org/onto",
            )
            assertEquals(1, done.getNumber("removed").toInt())
            assertEquals(1, done.getNumber("added").toInt())
            val diff = SparklesOnt.diff(ds, "commit:$before", null, "http://ex.org/onto")
            assertEquals(1, diff.getNumber("addedCount").toInt())
            assertEquals(1, diff.getNumber("removedCount").toInt())
            assertTrue(onto.removeEntity("http://ex.org/Course", read).getNumber("removed").toInt() >= 1)
            assertThrows(SparklesInvalidException::class.java) { onto.edit(AxiomChange(), read) }
            ds.begin(ReadWrite.WRITE)
            try {
                assertThrows(RuntimeException::class.java) { onto.edit(AxiomChange(add = listOf("Declaration(Class(<http://ex.org/X>))")), read) }
            } finally {
                ds.abort()
                ds.end()
            }
        }
    }

    @Test fun individual_pages_preserve_graph_cursor_and_revision(@TempDir dir: java.nio.file.Path) {
        SparklesDatasets.open(dir.resolve("individual-pages")).use { ds ->
            val graph = "http://ex.org/individuals"
            UpdateAction.parseExecute("""$prefixes INSERT DATA { GRAPH <$graph> {
              :Person a owl:Class . :loose a owl:NamedIndividual .
              :a a :Person . :b a :Person . :c a :Person .
            } GRAPH :hidden { :hidden a :Person } }""", ds)
            val onto = ds.ontology()
            val roots = SparklesOnt.individuals(ds, graph, limit = 1)
            assertTrue(roots.get("groups").asArray[0].asObject.get("type").isNull)
            assertEquals("", roots.getString("next"))
            val commit = roots.getNumber("commit").toLong()
            val read = OntologyRead(graphs = listOf(graph), imports = false, at = "commit:$commit")
            val types = onto.individuals(read, after = roots.getString("next"), limit = 1)
            assertEquals("http://ex.org/Person", types.get("groups").asArray[0].asObject.get("type").asObject.getString("iri"))
            assertTrue(types.get("next").isNull)
            val first = onto.individuals(read, type = "http://ex.org/Person", limit = 2)
            assertEquals(listOf("http://ex.org/a", "http://ex.org/b"), first.get("individuals").asArray.map { it.asObject.getString("iri") })
            assertEquals(3, first.getNumber("total").toInt())
            assertEquals("http://ex.org/b", first.getString("next"))
            UpdateAction.parseExecute("$prefixes INSERT DATA { GRAPH <$graph> { :d a :Person } }", ds)
            val last = onto.individuals(read, type = "http://ex.org/Person", after = first.getString("next"), limit = 2)
            assertEquals(commit, last.getNumber("commit").toLong())
            assertEquals(listOf("http://ex.org/c"), last.get("individuals").asArray.map { it.asObject.getString("iri") })
            assertTrue(last.get("next").isNull)
            val located = onto.individuals(read, iri = "http://ex.org/c")
            assertEquals("http://ex.org/Person", located.get("individuals").asArray[0].asObject.get("types").asArray[0].asObject.getString("iri"))
        }
    }

    /** Roadmap item 580: the OWL 2 EL classification of a graph, and its taxonomy written to another. */
    @Test fun the_native_handle_classifies_and_writes_the_taxonomy() {
        SparklesDatasets.memory().use { ds ->
            a1(ds)
            UpdateAction.parseExecute(
                """$prefixes
                INSERT DATA { GRAPH <http://ex.org/onto> {
                  :Teacher a owl:Class ;
                    owl:equivalentClass [ a owl:Restriction ; owl:onProperty :teaches ; owl:someValuesFrom :Course ] .
                } }""",
                ds,
            )
            val r = SparklesOnt.classify(ds, "http://ex.org/onto", ClassifyQuery(about = "http://ex.org/Professor"))
            assertTrue(r.getBoolean("consistent"))
            assertTrue(r.getBoolean("complete"))
            val sups = r.get("class").asObject.get("superClasses").asArray.map { it.asString.value() }
            assertTrue("http://ex.org/Teacher" in sups, sups.toString())
            assertTrue(SparklesOnt.classify(ds, "http://ex.org/onto").getBoolean("reused"))
            assertThrows(SparklesNotFoundException::class.java) {
                SparklesOnt.classify(ds, "http://ex.org/onto", ClassifyQuery(about = "http://ex.org/Nobody"))
            }
            val before = ds.headCommit().seq
            val w = SparklesOnt.classify(ds, "http://ex.org/onto", ClassifyQuery(target = "http://ex.org/taxonomy"))
            assertTrue(w.get("written").asObject.getBoolean("committed"))
            assertEquals(before + 1, ds.headCommit().seq)
            val tax = SparklesOnt.axioms(ds, "http://ex.org/taxonomy", AxiomQuery(types = listOf("SubClassOf")))
            assertTrue(tax.getNumber("total").toInt() >= 1)
        }
    }

    @Test fun kept_classification_reads_pinned_pages_and_accepts_native_frame_defaults() {
        SparklesDatasets.memory().use { ds ->
            val onto = ds.ontology()
            assertEquals("unavailable", SparklesOnt.keptClassification(ds).getString("status"))
            UpdateAction.parseExecute("""$prefixes INSERT DATA {
              :A a owl:Class ; owl:equivalentClass :B, :C . :B a owl:Class . :C a owl:Class .
            }""", ds)
            val base = ClassifyQuery(about = "http://ex.org/A", projection = "frame")
            for (invalid in listOf(base.copy(projection = "unknown"), base.copy(about = null), base.copy(about = "relative"), base.copy(limit = 1001), base.copy(nodes = true), base.copy(offset = 1), base.copy(target = "urn:out"))) {
                assertThrows(SparklesInvalidException::class.java) { onto.classify(query = invalid) }
                assertEquals("unavailable", onto.keptClassification().getString("status"))
            }
            assertThrows(IllegalArgumentException::class.java) { base.copy(limit = 0) }
            SparklesOperation().use { operation ->
                operation.cancel()
                assertThrows(org.apache.jena.query.QueryCancelledException::class.java) {
                    onto.keptClassification(OntologyRead(), KeptClassificationQuery(), operation)
                }
            }
            // ClassifyQuery emits its defaults, assertions true and false/zero values
            // otherwise. They must keep their meaning with the optional frame projection
            // too, and assertions without logical content leave the run kept.
            val projected = onto.classify(query = ClassifyQuery(about = "http://ex.org/A", projection = "frame", limit = 1))
            assertFalse(projected.hasKey("class"))
            assertFalse(projected.hasKey("nodes"))
            val frame = projected.get("frame").asObject
            assertTrue(frame.get("equivalents").asObject.getBoolean("truncated"))
            assertTrue(frame.get("retention").asObject.getBoolean("kept"))
            assertEquals("unavailable", onto.keptClassification().getString("status"))
            val status = onto.keptClassification(query = KeptClassificationQuery(about = "http://ex.org/A", assertions = true))
            assertEquals("available", status.getString("status"))
            val id = status.get("result").asObject.getString("resultId")
            val read = OntologyRead(at = "commit:${status.getNumber("commit").toLong()}")
            val query = KeptClassificationQuery(part = "equivalents", about = "http://ex.org/A", limit = 1, resultId = id, assertions = true)
            val first = onto.keptClassification(read, query)
            SparklesOperation().use { operation ->
                val next = first.get("page").asObject.getNumber("nextOffset").toLong()
                val last = onto.keptClassification(read, query.copy(offset = next), operation)
                assertEquals("http://ex.org/B", first.get("page").asObject.get("items").asArray[0].asObject.getString("iri"))
                assertEquals("http://ex.org/C", last.get("page").asObject.get("items").asArray[0].asObject.getString("iri"))
                assertEquals(status.get("result"), last.get("result"))
            }
        }
    }

    @Test fun kept_conveniences_on_a_pinned_dataset_answer_at_its_own_commit() {
        SparklesDatasets.memory().use { ds ->
            a1(ds)
            val read = OntologyRead(graph = "http://ex.org/onto")
            val projected = ds.ontology().classify(read, ClassifyQuery(about = "http://ex.org/Professor", projection = "frame", assertions = false))
            val id = projected.get("frame").asObject.get("result").asObject.getString("resultId")
            val old = ds.headCommit().seq
            ds.at(old).use { pinned ->
                UpdateAction.parseExecute("$prefixes INSERT DATA { GRAPH <http://ex.org/onto> { :OnlyAtHead a owl:Class } }", ds)
                assertTrue(ds.headCommit().seq > old)
                // the live head has moved on, and a memory dataset keeps no older commit
                assertEquals("mismatch", ds.ontology().keptClassification(read).getString("status"))
                val status = pinned.ontology().keptClassification(read, KeptClassificationQuery(about = "http://ex.org/Professor"))
                assertEquals("available", status.getString("status"))
                assertEquals(old, status.getNumber("commit").toLong())
                assertEquals(id, status.get("result").asObject.getString("resultId"))
                // a continuation needs only the result, and the pin's own commit is accepted
                val pinnedPage = pinned.ontology().keptClassification(read.copy(at = "commit:$old"), KeptClassificationQuery(part = "roots", offset = 1, resultId = id))
                assertEquals("available", pinnedPage.getString("status"))
                assertEquals("available", pinned.ontology().keptClassification(read, KeptClassificationQuery(part = "roots", offset = 1, resultId = id)).getString("status"))
                assertThrows(SparklesInvalidException::class.java) { pinned.ontology().keptClassification(read.copy(at = "commit:${old + 1}")) }
                val axioms = pinned.ontology().keptAxioms(read)
                assertEquals("available", axioms.getString("status"))
                assertTrue(axioms.getNumber("total").toInt() >= 1)
                assertFalse(axioms.toString().contains("OnlyAtHead"))
                val entity = pinned.ontology().keptEntity("http://ex.org/Professor", read)
                assertEquals("available", entity.get("classification").asObject.getString("status"))
                assertEquals(old, entity.get("classification").asObject.getNumber("commit").toLong())
                val frame = pinned.ontology().classify(read, ClassifyQuery(about = "http://ex.org/Professor", projection = "frame", assertions = false))
                assertEquals(old, frame.get("frame").asObject.get("result").asObject.getNumber("classifiedCommit").toLong())
                // materialized reads reach the native read at the pin, which reports that the
                // dataset has no materialization instead of the binding refusing the wrapper
                for (call in listOf<() -> Unit>(
                    { pinned.ontology().hierarchy(read = read.copy(inferences = true)) },
                    { pinned.ontology().individuals(read.copy(inferences = true)) },
                    { pinned.ontology().term("http://ex.org/Professor", read.copy(inferences = true)) },
                )) {
                    // not the refusal of a read without an exact commit, which the pin names
                    val e = assertThrows(SparklesNotFoundException::class.java) { call() }
                    assertTrue(e.engineMessage.contains("materialization"), "the native read answers: $e")
                }
                // the head's live reads are unchanged
                assertEquals("unavailable", ds.ontology().keptAxioms(read.copy(graphs = listOf("http://ex.org/other"))).getString("status"))
            }
        }
    }

    @Test fun kept_conveniences_answer_a_read_transaction_at_its_commit_and_refuse_writes_without_flushing() {
        SparklesDatasets.memory().use { ds ->
            a1(ds)
            val read = OntologyRead(graph = "http://ex.org/onto")
            ds.ontology().classify(read, ClassifyQuery(about = "http://ex.org/Professor", projection = "frame", assertions = false))
            val classified = ds.headCommit().seq
            ds.begin(ReadWrite.READ)
            try {
                // a commit through another thread after the transaction began
                val writer = Thread { UpdateAction.parseExecute("$prefixes INSERT DATA { GRAPH <http://ex.org/onto> { :Later a owl:Class } }", ds) }
                writer.start()
                writer.join()
                assertTrue(ds.headCommit().seq > classified)
                val status = ds.ontology().keptClassification(read)
                assertEquals("available", status.getString("status"))
                assertEquals(classified, status.getNumber("commit").toLong())
                assertEquals("available", ds.ontology().keptAxioms(read).getString("status"))
                assertEquals("available", ds.ontology().keptEntity("http://ex.org/Professor", read).get("classification").asObject.getString("status"))
                assertTrue(ds.isInTransaction())
            } finally {
                ds.end()
            }
            assertEquals("mismatch", ds.ontology().keptClassification(read).getString("status"))
            val head = ds.headCommit().seq
            ds.begin(ReadWrite.WRITE)
            try {
                ds.defaultGraph.add(org.apache.jena.graph.Triple.create(
                    org.apache.jena.graph.NodeFactory.createURI("urn:uncommitted"),
                    org.apache.jena.vocabulary.RDF.type.asNode(), org.apache.jena.vocabulary.OWL.Class.asNode(),
                ))
                val before = ds.txn()!!.ops
                assertAll(
                    { assertThrows(org.apache.jena.sparql.JenaTransactionException::class.java) { ds.ontology().keptClassification(read) } },
                    { assertThrows(org.apache.jena.sparql.JenaTransactionException::class.java) { ds.ontology().keptAxioms(read) } },
                    { assertThrows(org.apache.jena.sparql.JenaTransactionException::class.java) { ds.ontology().keptEntity("http://ex.org/Professor", read) } },
                    { assertThrows(org.apache.jena.sparql.JenaTransactionException::class.java) { ds.ontology().hierarchy(read = read.copy(inferences = true, at = "commit:$head")) } },
                    { assertThrows(org.apache.jena.sparql.JenaTransactionException::class.java) { ds.ontology().individuals(read.copy(inferences = true, at = "commit:$head")) } },
                    { assertThrows(org.apache.jena.sparql.JenaTransactionException::class.java) { ds.ontology().term("http://ex.org/A", read.copy(inferences = true, at = "commit:$head")) } },
                    { assertThrows(org.apache.jena.sparql.JenaTransactionException::class.java) { ds.ontology().classify(read, ClassifyQuery(about = "http://ex.org/Professor", projection = "frame", assertions = false)) } },
                    { assertEquals(before, ds.txn()!!.ops, "the guard must not flush pending writes") },
                    { assertTrue(ds.isInTransaction()) },
                )
            } finally {
                ds.abort()
                ds.end()
            }
            assertEquals(head, ds.headCommit().seq)
        }
    }

    @Test fun kept_reads_on_live_datasets_pin_retained_branch_history_and_options(@TempDir dir: java.nio.file.Path) {
        SparklesDatasets.open(dir.resolve("kept-branch")).use { main ->
            a1(main)
            val info = main.branches().create("kept-dev")
            main.branch("kept-dev").use { branch ->
                val old = branch.headCommit().seq
                branch.snapshots().create("kept-before")
                val read = OntologyRead(graphs = listOf("http://ex.org/onto"), imports = false, mode = "strict")
                val query = ClassifyQuery(about = "http://ex.org/Professor", projection = "frame", assertions = true)
                val kept = branch.ontology().classify(read, query).get("frame").asObject.get("result").asObject
                UpdateAction.parseExecute("$prefixes INSERT DATA { GRAPH <http://ex.org/onto> { :OnlyAtHead a owl:Class } }", branch)
                val pinned = read.copy(at = "commit:$old")
                val projected = branch.ontology().classify(pinned, query)
                val result = projected.get("frame").asObject.get("result").asObject
                assertEquals(kept.getString("resultId"), result.getString("resultId"))
                assertEquals(old, result.getNumber("classifiedCommit").toLong())
                assertEquals(info.id, result.getString("boundStoreId"))
                val status = branch.ontology().keptClassification(pinned, KeptClassificationQuery(about = "http://ex.org/OnlyAtHead", resultId = result.getString("resultId"), assertions = true))
                assertEquals("available", status.getString("status"))
                assertFalse(status.get("entity").asObject.getBoolean("present"))
                assertEquals("strict", status.get("result").asObject.getString("mode"))
                assertEquals("none", status.get("result").asObject.getString("imports"))
                assertEquals("mismatch", branch.ontology().keptClassification(read, KeptClassificationQuery(assertions = true)).getString("status"))
                assertEquals("unavailable", main.ontology().keptClassification(pinned, KeptClassificationQuery(assertions = true)).getString("status"))
            }
        }
    }

    /** Item 603's cases, as the Rust tests write them: a classification the disjunctive rules take. */
    private fun cases(n: Int, inconsistent: Boolean): String {
        fun some(p: String, c: String) = "[ a owl:Restriction ; owl:onProperty $p ; owl:someValuesFrom $c ]"
        val out = StringBuilder(":r a owl:ObjectProperty . :s a owl:ObjectProperty .\n")
        for (i in 0 until n) {
            val b = (7 * i + 3) % n
            val d = (13 * i + 5) % n
            out.append(
                """:C$i a owl:Class ; rdfs:subClassOf [ owl:unionOf ( :B$i :E$i ) ] .
                :B$i rdfs:subClassOf :K$i , :C$b . :E$i rdfs:subClassOf :K$i .
                :K$i rdfs:subClassOf ${some(":r", ":C$d")} .
                :E$i rdfs:subClassOf [ a owl:Restriction ;
                  owl:onProperty [ owl:inverseOf :r ] ; owl:allValuesFrom :F$d ] .
                ${some(":r", ":F$i")} rdfs:subClassOf :G$b .
                """,
            )
        }
        if (inconsistent) {
            out.append(
                """owl:Thing rdfs:subClassOf ${some(":s", "[ owl:unionOf ( :N1 :N2 ) ]")} .
                :N1 rdfs:subClassOf owl:Nothing . :N2 rdfs:subClassOf :N3 . :N3 owl:disjointWith :N2 .""",
            )
        }
        return "$prefixes\nINSERT DATA { $out }"
    }

    /**
     * Classifies the cases under deadlines that find the saturation, and returns the partial answers' consistencies. The
     * deadlines rise by a few percent from a short one until one gives an answer instead of a timeout, which has run out in
     * the saturation, since that is the first part of a run that can stop with an answer. The step may be longer than the
     * saturation, so the milliseconds between the last timeout and that answer are halved until they are one apart. The
     * deadlines go on until twenty have answered. A ladder fixed from the time of a full run misses a saturation of some
     * milliseconds on a loaded machine.
     */
    private fun partialAnswers(inconsistent: Boolean): List<String> {
        val body = cases(300, inconsistent)
        val want = if (inconsistent) "inconsistent" else "consistent"
        val query = ClassifyQuery(partial = true, threads = 1, limit = 10000)
        val (full, took) = SparklesDatasets.memory().use { ds ->
            UpdateAction.parseExecute(body, ds)
            val start = System.nanoTime()
            val r = ds.ontology().classify(OntologyRead(), query)
            r to (System.nanoTime() - start) / 1_000_000.0
        }
        assertTrue(full.getBoolean("complete"))
        assertFalse(full.getBoolean("partial"))
        assertEquals(want, full.getString("consistency"))
        assertEquals("disjunctive", full.getString("tier"))
        val seen = mutableListOf<String>()
        var answered = 0
        // whether the classification under a deadline of `ms` milliseconds answered instead of timing out
        fun answers(ms: Long): Boolean {
            // a dataset of its own, whose read of the ontology takes as long as the full run's
            return SparklesDatasets.memory().use { ds ->
                UpdateAction.parseExecute(body, ds)
                val r = try {
                    SparklesOperation(ms).use { ds.ontology().classify(OntologyRead(), query, it) }
                } catch (e: org.apache.jena.query.QueryCancelledException) {
                    return@use false
                }
                answered++
                assertEquals(full.getNumber("classes"), r.getNumber("classes"))
                if (!r.getBoolean("partial")) {
                    if (r.get("stats").asObject.getBoolean("coverageStopped")) {
                        assertFalse(r.getBoolean("complete"))
                        assertEquals("unknown", r.getString("consistency"))
                        return@use true
                    }
                    assertTrue(r.getBoolean("complete"))
                    assertEquals(want, r.getString("consistency"))
                    return@use true
                }
                assertFalse(r.getBoolean("complete"), "a partial answer is presented as complete")
                val open = r.get("incomplete").asArray
                assertEquals(open.size, r.getNumber("incompleteCount").toInt())
                val c = r.getString("consistency")
                assertTrue(c == want || c == "unknown", c)
                if (c == "unknown") assertTrue(open.size + 2 >= r.getNumber("classes").toInt())
                seen.add(c)
                return@use true
            }
        }
        fun after(ms: Long) = ms + maxOf(1L, Math.round(0.08 * ms))
        val limit = (20 * took).toLong()
        var lo = 0L
        var ms = 2L
        while (ms < limit && !answers(ms)) {
            lo = ms
            ms = after(ms)
        }
        var hi = ms
        while (hi - lo > 1) {
            val mid = (lo + hi) / 2
            if (answers(mid)) hi = mid else lo = mid
        }
        while (answered < 20 && ms < limit) {
            ms = after(ms)
            answers(ms)
        }
        return seen
    }

    /** Item 603 phase 7: a classification answers in part under a deadline, with its open classes and consistency. */
    @Test fun the_native_handle_answers_a_classification_in_part() {
        assertTrue(partialAnswers(false).isNotEmpty(), "no deadline gave a partial answer")
        assertTrue("unknown" in partialAnswers(true))
        SparklesDatasets.memory().use { ds ->
            a1(ds)
            val r = SparklesOnt.classify(ds, "http://ex.org/onto", ClassifyQuery(partial = true, expansion = "eager"))
            assertTrue(r.getBoolean("complete"))
            assertFalse(r.getBoolean("partial"))
            assertEquals("consistent", r.getString("consistency"))
            assertEquals("el", r.getString("tier"))
            assertEquals(0, r.get("incomplete").asArray.size)
            assertThrows(IllegalArgumentException::class.java) { ClassifyQuery(expansion = "greedy") }
            assertThrows(SparklesInvalidException::class.java) {
                SparklesOnt.classify(ds, "http://ex.org/onto", ClassifyQuery(partial = true, target = "http://ex.org/taxonomy"))
            }
        }
    }

    /** Item 603 phase 7: cancelling a classification mid-run with `partial = true` returns a sound partial answer. */
    @Test fun the_native_handle_answers_a_classification_in_part_when_cancelled() {
        val body = cases(300, false)
        val query = ClassifyQuery(partial = true, threads = 1, limit = 10000)
        val (full, took) = SparklesDatasets.memory().use { ds ->
            UpdateAction.parseExecute(body, ds)
            val start = System.nanoTime()
            val r = ds.ontology().classify(OntologyRead(), query)
            r to (System.nanoTime() - start) / 1_000_000.0
        }
        assertTrue(full.getBoolean("complete"))
        var partialCount = 0
        var answered = 0
        fun answers(ms: Long): Boolean {
            return SparklesDatasets.memory().use { ds ->
                UpdateAction.parseExecute(body, ds)
                SparklesOperation().use { op ->
                    val canceller = Thread {
                        try {
                            Thread.sleep(ms)
                            op.cancel()
                        } catch (_: InterruptedException) {
                        }
                    }
                    canceller.isDaemon = true
                    canceller.start()
                    val r = try {
                        ds.ontology().classify(OntologyRead(), query, op)
                    } catch (_: org.apache.jena.query.QueryCancelledException) {
                        return@use false
                    } finally {
                        canceller.interrupt()
                        canceller.join()
                    }
                    answered++
                    assertEquals(full.getNumber("classes"), r.getNumber("classes"))
                    if (!r.getBoolean("partial")) {
                        if (r.get("stats").asObject.getBoolean("coverageStopped")) {
                            assertFalse(r.getBoolean("complete"))
                            assertEquals("unknown", r.getString("consistency"))
                            return@use true
                        }
                        assertTrue(r.getBoolean("complete"))
                        assertEquals("consistent", r.getString("consistency"))
                        return@use true
                    }
                    assertFalse(r.getBoolean("complete"), "a partial answer is presented as complete")
                    val open = r.get("incomplete").asArray
                    assertEquals(open.size, r.getNumber("incompleteCount").toInt())
                    val c = r.getString("consistency")
                    assertTrue(c == "consistent" || c == "unknown", c)
                    if (c == "unknown") assertTrue(open.size + 2 >= r.getNumber("classes").toInt())
                    partialCount++
                    return@use true
                }
            }
        }
        fun after(ms: Long) = ms + maxOf(1L, Math.round(0.08 * ms))
        val limit = maxOf(2000L, (20 * took).toLong())
        var lo = 0L
        var ms = 2L
        while (ms < limit && !answers(ms)) {
            lo = ms
            ms = after(ms)
        }
        var hi = ms
        while (hi - lo > 1) {
            val mid = (lo + hi) / 2
            if (answers(mid)) hi = mid else lo = mid
        }
        while (answered < 20 && ms < limit) {
            ms = after(ms)
            answers(ms)
        }
        assertTrue(partialCount > 0, "no cancellation gave a partial answer")
    }

    /** Items 608 and 457: Manchester text read against the graph, and a DL query of it. */
    @Test fun the_native_handle_reads_manchester_and_answers_dl_queries() {
        SparklesDatasets.memory().use { ds ->
            a1(ds)
            UpdateAction.parseExecute(
                """$prefixes
                INSERT DATA { GRAPH <http://ex.org/onto> { :ann a :Professor . :Course rdfs:label "Course unit" } }""",
                ds,
            )
            val p = SparklesOnt.parse(ds, "teaches some 'Course unit'", graphIri = "http://ex.org/onto")
            assertEquals("http://ex.org/Course", p.get("value").asObject.getString("class"))
            val e = assertThrows(RuntimeException::class.java) {
                SparklesOnt.parse(ds, "teaches some Lecture", graphIri = "http://ex.org/onto")
            }
            assertTrue(e is SparklesError && "Lecture" in e.engineMessage, e.toString())
            val r = SparklesOnt.dlQuery(
                ds,
                DlQuery("teaches some Course", answers = listOf("subclasses", "instances")),
                "http://ex.org/onto",
            )
            assertEquals("el", r.get("reasoning").asObject.getString("engine"))
            assertEquals(listOf("http://ex.org/Professor"), r.get("subclasses").asArray.map { it.asString.value() })
            assertEquals(listOf("http://ex.org/ann"), r.get("instances").asArray.map { it.asString.value() })
        }
    }

    @Test fun el_only_classifies_queries_and_caches_separately_from_default() {
        SparklesDatasets.memory().use { ds ->
            UpdateAction.parseExecute(
                """PREFIX : <http://ex.org/>
                   PREFIX owl: <http://www.w3.org/2002/07/owl#>
                   PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
                   INSERT DATA {
                     :o a owl:Ontology .
                     :A a owl:Class . :B a owl:Class . :C a owl:Class . :D a owl:Class . :BC a owl:Class .
                     :r a owl:ObjectProperty .
                     :A rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :B ] ,
                                        [ a owl:Restriction ; owl:onProperty :r ; owl:allValuesFrom :C ] .
                     :BC owl:equivalentClass [ a owl:Class ; owl:intersectionOf ( :B :C ) ] .
                     [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :BC ] rdfs:subClassOf :D .
                   }""",
                ds,
            )
            val onto = ds.ontology()

            val full = onto.classify(query = ClassifyQuery(about = "http://ex.org/A"))
            assertFalse(full.getBoolean("reused"))
            assertEquals("horn", full.getString("tier"))
            assertTrue(full.getBoolean("complete"))
            assertFalse(full.get("classificationSource").asObject.get("producer").asObject.getBoolean("elOnly"))
            assertTrue(full.get("class").asObject.get("superClasses").asArray.map { it.asString.value() }.contains("http://ex.org/D"))

            val elk = onto.classify(query = ClassifyQuery(about = "http://ex.org/A", elOnly = true))
            assertFalse(elk.getBoolean("reused"))
            assertEquals("horn", elk.getString("tier"))
            assertFalse(elk.getBoolean("complete"))
            assertTrue(elk.getBoolean("completeForTaken"))
            assertEquals(1L, elk.get("excludedCount").asNumber.value().toLong())
            assertTrue(elk.get("classificationSource").asObject.get("producer").asObject.getBoolean("elOnly"))
            assertFalse(elk.get("class").asObject.get("superClasses").asArray.map { it.asString.value() }.contains("http://ex.org/D"))

            val full2 = onto.classify(query = ClassifyQuery(about = "http://ex.org/A"))
            assertTrue(full2.getBoolean("reused"))
            assertEquals(full.getString("resultId"), full2.getString("resultId"))

            val elk2 = onto.classify(query = ClassifyQuery(about = "http://ex.org/A", elOnly = true))
            assertTrue(elk2.getBoolean("reused"))
            assertEquals(elk.getString("resultId"), elk2.getString("resultId"))

            val keptFull = onto.keptClassification(query = KeptClassificationQuery(assertions = true))
            assertEquals("available", keptFull.getString("status"))
            assertFalse(keptFull.get("result").asObject.getBoolean("elOnly"))
            assertEquals(full.getString("resultId"), keptFull.get("result").asObject.getString("resultId"))

            val keptElk = onto.keptClassification(query = KeptClassificationQuery(elOnly = true, assertions = true))
            assertEquals("available", keptElk.getString("status"))
            assertTrue(keptElk.get("result").asObject.getBoolean("elOnly"))
            assertEquals(elk.getString("resultId"), keptElk.get("result").asObject.getString("resultId"))

            val qHorn = onto.dlQuery(DlQuery("r some (B and C)", reasoning = "el", answers = listOf("subclasses")))
            assertEquals("el", qHorn.get("reasoning").asObject.getString("engine"))
            assertFalse(qHorn.get("reasoning").asObject.getBoolean("elOnly"))
            assertEquals(listOf("http://ex.org/A"), qHorn.get("subclasses").asArray.map { it.asString.value() })

            val qElk = onto.dlQuery(DlQuery("r some (B and C)", answers = listOf("subclasses"), elOnly = true))
            assertEquals("el", qElk.get("reasoning").asObject.getString("engine"))
            assertTrue(qElk.get("reasoning").asObject.getBoolean("elOnly"))
            assertFalse(qElk.get("reasoning").asObject.getBoolean("complete"))
            assertTrue(qElk.get("subclasses").asArray.isEmpty())

            assertThrows(SparklesInvalidException::class.java) {
                onto.dlQuery(DlQuery("r some (B and C)", reasoning = "rl", elOnly = true))
            }

            // Copy preserves elOnly across the legacy copy overload and allows toggling it.
            val qBase = DlQuery("r some (B and C)", elOnly = true)
            assertTrue(qBase.copy(limit = 20).elOnly)
            assertFalse(qBase.copy(limit = 20, elOnly = false).elOnly)
            val cBase = ClassifyQuery(about = "http://ex.org/A", elOnly = true)
            assertTrue(cBase.copy(limit = 20).elOnly)
            assertFalse(cBase.copy(limit = 20, elOnly = false).elOnly)
            val kBase = KeptClassificationQuery(part = "roots", elOnly = true)
            assertTrue(kBase.copy(limit = 20).elOnly)
            assertFalse(kBase.copy(limit = 20, elOnly = false).elOnly)
        }
    }

    /**
     * Regression guard for M1: previously compiled Kotlin callers link against the pre-694
     * synthetic default-argument constructors and `copy` / `copy$default` descriptors.
     */
    @Test fun query_classes_preserve_legacy_kotlin_binary_descriptors() {
        val marker = Class.forName("kotlin.jvm.internal.DefaultConstructorMarker")

        // DlQuery: 6-arg primary, synthetic default constructor, copy, and copy$default
        assertNotNull(
            DlQuery::class.java.getDeclaredConstructor(
                String::class.java,
                String::class.java,
                String::class.java,
                List::class.java,
                Int::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                marker,
            ),
        )
        assertNotNull(
            DlQuery::class.java.getDeclaredMethod(
                "copy",
                String::class.java,
                String::class.java,
                String::class.java,
                List::class.java,
                Int::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
            ),
        )
        assertNotNull(
            DlQuery::class.java.getDeclaredMethod(
                "copy\$default",
                DlQuery::class.java,
                String::class.java,
                String::class.java,
                String::class.java,
                List::class.java,
                Int::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                Any::class.java,
            ),
        )

        // ClassifyQuery: 13-arg synthetic default constructor, copy, and copy$default
        val legacyClassify =
            ClassifyQuery::class.java.getDeclaredConstructor(
                Boolean::class.javaPrimitiveType,
                String::class.java,
                Boolean::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                Long::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                String::class.java,
                String::class.java,
                Boolean::class.javaPrimitiveType,
                String::class.java,
                String::class.java,
                List::class.java,
                Boolean::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                marker,
            )
        // a pre-elOnly caller that omitted every argument reads the assertions, as the
        // primary constructor's default does, and one that passed false keeps it
        val omitted =
            legacyClassify.newInstance(false, null, false, 0, 0L, 0, null, null, false, null, null, null, false, 0x1FFF, null)
        assertEquals(ClassifyQuery(), omitted)
        assertTrue(omitted.assertions)
        val terminology =
            legacyClassify.newInstance(false, null, false, 100, 0L, 0, null, null, false, null, null, emptyList<String>(), false, 0, null)
        assertEquals(ClassifyQuery(assertions = false), terminology)
        val provided =
            legacyClassify.newInstance(true, null, false, 0, 0L, 0, null, null, false, null, null, null, false, 0x1FFE, null)
        assertTrue(provided.assertions)
        assertNotNull(
            ClassifyQuery::class.java.getDeclaredConstructor(
                Boolean::class.javaPrimitiveType,
                String::class.java,
                Boolean::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                Long::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                String::class.java,
                String::class.java,
                Boolean::class.javaPrimitiveType,
                String::class.java,
                String::class.java,
                List::class.java,
                Boolean::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                marker,
            ),
        )
        assertNotNull(
            ClassifyQuery::class.java.getDeclaredMethod(
                "copy",
                Boolean::class.javaPrimitiveType,
                String::class.java,
                Boolean::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                Long::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                String::class.java,
                String::class.java,
                Boolean::class.javaPrimitiveType,
                String::class.java,
                String::class.java,
                List::class.java,
                Boolean::class.javaPrimitiveType,
            ),
        )
        assertNotNull(
            ClassifyQuery::class.java.getDeclaredMethod(
                "copy\$default",
                ClassifyQuery::class.java,
                Boolean::class.javaPrimitiveType,
                String::class.java,
                Boolean::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                Long::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                String::class.java,
                String::class.java,
                Boolean::class.javaPrimitiveType,
                String::class.java,
                String::class.java,
                List::class.java,
                Boolean::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                Any::class.java,
            ),
        )

        // KeptClassificationQuery: 6-arg synthetic default constructor, copy, and copy$default
        assertNotNull(
            KeptClassificationQuery::class.java.getDeclaredConstructor(
                String::class.java,
                String::class.java,
                Long::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                String::class.java,
                List::class.java,
                Int::class.javaPrimitiveType,
                marker,
            ),
        )
        assertNotNull(
            KeptClassificationQuery::class.java.getDeclaredMethod(
                "copy",
                String::class.java,
                String::class.java,
                Long::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                String::class.java,
                List::class.java,
            ),
        )
        assertNotNull(
            KeptClassificationQuery::class.java.getDeclaredMethod(
                "copy\$default",
                KeptClassificationQuery::class.java,
                String::class.java,
                String::class.java,
                Long::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                String::class.java,
                List::class.java,
                Int::class.javaPrimitiveType,
                Any::class.java,
            ),
        )

        val keptParameters = arrayOf(
            String::class.java,
            String::class.java,
            Long::class.javaPrimitiveType,
            Int::class.javaPrimitiveType,
            String::class.java,
            List::class.java,
            Boolean::class.javaPrimitiveType,
        )
        val keptClass = KeptClassificationQuery::class.java
        assertFalse(keptClass.getDeclaredConstructor(*keptParameters).isSynthetic)
        val legacyKept = keptClass.getDeclaredConstructor(*keptParameters, Int::class.javaPrimitiveType, marker)
        assertEquals(KeptClassificationQuery(), legacyKept.newInstance(null, null, 0L, 0, null, null, true, 0x7F, null))
        val legacyCopy = keptClass.getDeclaredMethod("copy", *keptParameters)
        val kept = KeptClassificationQuery(assertions = true)
        val copied = legacyCopy.invoke(kept, "roots", null, 0L, 100, null, emptyList<String>(), true)
        assertEquals(kept.copy(part = "roots", elOnly = true), copied)
        assertNotNull(
            keptClass.getDeclaredMethod(
                "copy\$default", keptClass, *keptParameters, Int::class.javaPrimitiveType, Any::class.java,
            ),
        )

        // Pre-694 Java constructor overloads remain public and non-synthetic.
        assertFalse(DlQuery::class.java.getDeclaredConstructor(String::class.java).isSynthetic)
        assertFalse(
            DlQuery::class.java.getDeclaredConstructor(
                String::class.java,
                String::class.java,
                String::class.java,
                List::class.java,
                Int::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
            ).isSynthetic,
        )
        assertFalse(ClassifyQuery::class.java.getDeclaredConstructor().isSynthetic)
        assertFalse(KeptClassificationQuery::class.java.getDeclaredConstructor().isSynthetic)
    }

    /**
     * Regression guard for round-2 P2: untyped and adapted Kotlin callable references to
     * constructors and `copy` resolve unambiguously with no overload conflict.
     */
    @Test fun query_classes_preserve_unambiguous_kotlin_callable_references() {
        val makeDl = ::DlQuery
        val copyDl = DlQuery("http://ex.org/A")::copy
        val makeDl1: (String) -> DlQuery = ::DlQuery
        val makeDl6: (String, String, String, List<String>, Int, Int) -> DlQuery = ::DlQuery
        val makeDl7: (String, String, String, List<String>, Int, Int, Boolean) -> DlQuery = ::DlQuery
        val copyDl1: (String) -> DlQuery = DlQuery("http://ex.org/A", elOnly = true)::copy
        val copyDl6: (String, String, String, List<String>, Int, Int) -> DlQuery =
            DlQuery("http://ex.org/A", elOnly = true)::copy
        val copyDl7: (String, String, String, List<String>, Int, Int, Boolean) -> DlQuery =
            DlQuery("http://ex.org/A", elOnly = true)::copy
        assertNotNull(makeDl)
        assertNotNull(copyDl)
        assertFalse(makeDl1("http://ex.org/A").elOnly)
        assertFalse(makeDl6("http://ex.org/A", "manchester", "auto", emptyList(), 1000, 0).elOnly)
        assertTrue(makeDl7("http://ex.org/A", "manchester", "auto", emptyList(), 1000, 0, true).elOnly)
        assertTrue(copyDl1("http://ex.org/B").elOnly)
        assertTrue(copyDl6("http://ex.org/B", "manchester", "auto", emptyList(), 1000, 0).elOnly)
        assertFalse(copyDl7("http://ex.org/B", "manchester", "auto", emptyList(), 1000, 0, false).elOnly)

        val makeClassify = ::ClassifyQuery
        val copyClassify = ClassifyQuery()::copy
        val makeClassify0: () -> ClassifyQuery = ::ClassifyQuery
        val copyClassify0: () -> ClassifyQuery = ClassifyQuery(elOnly = true)::copy
        assertNotNull(makeClassify)
        assertNotNull(copyClassify)
        assertFalse(makeClassify0().elOnly)
        assertTrue(copyClassify0().elOnly)

        val makeKept = ::KeptClassificationQuery
        val copyKept = KeptClassificationQuery()::copy
        val makeKept0: () -> KeptClassificationQuery = ::KeptClassificationQuery
        val copyKept0: () -> KeptClassificationQuery = KeptClassificationQuery(elOnly = true)::copy
        assertNotNull(makeKept)
        assertNotNull(copyKept)
        assertFalse(makeKept0().elOnly)
        assertTrue(copyKept0().elOnly)
    }
}
