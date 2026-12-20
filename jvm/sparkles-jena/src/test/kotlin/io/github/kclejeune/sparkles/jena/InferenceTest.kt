package io.github.kclejeune.sparkles.jena

import org.apache.jena.riot.Lang
import org.apache.jena.sparql.exec.QueryExec
import org.apache.jena.sparql.util.Context
import org.apache.jena.system.Txn
import org.apache.jena.sparql.core.Quad
import org.apache.jena.graph.NodeFactory
import org.apache.jena.vocabulary.RDF
import org.junit.jupiter.api.Assertions.*
import org.junit.jupiter.api.Test

class InferenceTest {
    private val data = """
        <urn:Student> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:Person> .
        <urn:a> a <urn:Student> .
    """.trimIndent()
    private val people = "SELECT ?x WHERE { ?x a <urn:Person> }"

    private fun rows(ds: DatasetGraphSparkles, ctx: Context): List<String> =
        QueryExec.dataset(ds).query(people).context(ctx).build().use { q ->
            q.select().asSequence().map { it.get("x").uri }.sorted().toList()
        }

    private fun answers(ds: DatasetGraphSparkles, expected: List<String>, include: Boolean? = null, inference: InferenceOverrides? = null) {
        for (stream in listOf(false, true)) {
            val ctx = Context().set(Sparkles.STREAMING_EXECUTION, stream).set(Sparkles.FALLBACK, SparklesFallback.NEVER)
            include?.let { ctx.set(Sparkles.INCLUDE_INFERRED, it) }
            inference?.let { ctx.set(Sparkles.INFERENCE, it) }
            assertEquals(expected, rows(ds, ctx))
        }
        ds.prepare(people, includeInferred = include, inference = inference).use { plan ->
            assertEquals(expected, plan.executeSelect().map { it.get("x").uri }.sorted())
        }
    }

    @Test
    fun materializedAndOnRead() {
        SparklesDatasets.memory().use { ds ->
            ds.load(data.byteInputStream(), Lang.TURTLE)
            ds.reasoning().run(ReasonOptions(ReasonProfile.RDFS_SIMPLE))
            answers(ds, emptyList())
            answers(ds, listOf("urn:a"), include = true)
            ds.reasoning().setQuerySetting(InferencePolicy(InferenceMode.MATERIALIZED))
            answers(ds, listOf("urn:a"))
            answers(ds, emptyList(), include = false)
            ds.reasoning().setQuerySetting(null)
            ds.reasoning().rdfs().set("default")
            answers(ds, listOf("urn:a"))
            answers(ds, emptyList(), include = false)
            answers(ds, emptyList(), inference = InferenceOverrides(InferenceMode.OFF))
        }
    }

    @Test
    fun autoDerivesFromUncommittedChanges() {
        SparklesDatasets.memory().use { ds ->
            ds.load(data.byteInputStream(), Lang.TURTLE)
            ds.reasoning().run(ReasonOptions(ReasonProfile.RDFS_SIMPLE))
            ds.reasoning().setQuerySetting(InferencePolicy(InferenceMode.AUTO, InferenceProfile.RDFS_SIMPLE))
            ds.prepare(people).use { plan ->
                Txn.executeWrite(ds) {
                    ds.add(Quad.defaultGraphIRI, NodeFactory.createURI("urn:b"), RDF.type.asNode(), NodeFactory.createURI("urn:Student"))
                    val expected = listOf("urn:a", "urn:b")
                    assertEquals(expected, rows(ds, Context()))
                    assertEquals(expected, plan.executeSelect().map { it.get("x").uri }.sorted())
                    assertEquals(emptyList<String>(), rows(ds, Context().set(Sparkles.INCLUDE_INFERRED, false)))
                }
            }
        }
    }

    @Test
    fun queryAutoLeavesClassificationToTheOntology() {
        SparklesDatasets.memory().use { ds ->
            ds.load(data.byteInputStream(), Lang.TURTLE)
            ds.reasoning().setQuerySetting(InferencePolicy(InferenceMode.AUTO, InferenceProfile.RDFS_SIMPLE))
            answers(ds, listOf("urn:a"))
            assertEquals(StalePolicy.DERIVE, ds.reasoning().effective().stale)
            val report = ds.ontology().classify(query = ClassifyQuery(about = "urn:Student"))
            assertTrue(report.getObj("class").get("superClasses").asArray.any { it.asString.value() == "urn:Person" })
        }
    }

    @Test
    fun queryAndExplainResolveTheSameSparsePolicyAtTheSelectedCommit() {
        SparklesDatasets.memory().use { ds ->
            ds.load(data.byteInputStream(), Lang.TURTLE)
            ds.snapshots().create("before")
            ds.prepare(people).use { plan ->
                assertTrue(plan.executeSelect().isEmpty())
                val policy = InferencePolicy(InferenceMode.DEMAND, InferenceProfile.RDFS_SIMPLE, maxDerived = 100, maxUnion = 64)
                ds.reasoning().setQuerySetting(policy)
                assertEquals(policy, ds.reasoning().querySetting())
                assertEquals(1, plan.executeSelect().size)
                ds.load("<urn:b> a <urn:Student> .".byteInputStream(), Lang.TURTLE)
                answers(ds, listOf("urn:a", "urn:b"))
                assertEquals(listOf("urn:a", "urn:b"), rows(ds, Context()))
                assertEquals("rdfs-simple", ds.reasoning().effective(InferenceOverrides(InferenceMode.AUTO)).profile)
                assertEquals(InferenceMode.DEMAND, ds.reasoning().effective(InferenceOverrides(profile = InferenceProfile.AUTO)).mode)
                ds.at("snapshot:before").use { view ->
                    val ql = InferenceOverrides(profile = InferenceProfile.OWL_QL)
                    answers(view, listOf("urn:a"), inference = ql)
                    answers(view, emptyList(), include = false)
                    val effective = view.explain(people, ql).get("inference").asObject
                    assertEquals("owl-ql", effective.getString("profile"))
                    assertEquals(100L, effective.getNumber("maxDerived").toLong())
                    assertEquals(64L, effective.getNumber("maxUnion").toLong())
                    assertEquals("off", view.explain(people, includeInferred = false).get("inference").asObject.getString("mode"))
                    for (invalid in listOf(
                        InferenceOverrides(maxDerived = 0),
                        InferenceOverrides(InferenceMode.OFF, InferenceProfile.OWL_QL),
                        InferenceOverrides(InferenceMode.MATERIALIZED, maxDerived = 1),
                    )) {
                        assertThrows(SparklesInvalidException::class.java) { view.explain(people, invalid) }
                        assertThrows(SparklesInvalidException::class.java) { view.prepare(people, inference = invalid).use { it.executeSelect() } }
                    }
                    val describe = "DESCRIBE <urn:a>"
                    val graph = QueryExec.dataset(view).query(describe).describe()
                    assertTrue(graph.contains(NodeFactory.createURI("urn:a"), RDF.type.asNode(), NodeFactory.createURI("urn:Person")))
                    val inference = view.explain(describe).get("inference").asObject
                    assertEquals("demand", inference.getString("mode"))
                    assertEquals("rdfs-simple", inference.getString("profile"))
                }
                ds.reasoning().setQuerySetting(null)
                assertNull(ds.reasoning().querySetting())
                assertTrue(plan.executeSelect().isEmpty())
            }
        }
    }
}
