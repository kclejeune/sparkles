package io.github.kclejeune.sparkles.jena.contract

import io.github.kclejeune.sparkles.jena.DatasetGraphSparkles
import io.github.kclejeune.sparkles.jena.SparklesDatasets
import io.github.kclejeune.sparkles.jena.SparklesOptions
import org.apache.jena.graph.Graph
import org.apache.jena.graph.GraphUtil
import org.apache.jena.graph.test.AbstractTestGraph
import org.apache.jena.shared.JenaException

/**
 * jena-core's Graph contract (a JUnit 3 suite) on the default graph of a Sparkles dataset
 * with autocommit, since the suite writes outside transactions.
 */
class TestGraphSparkles(name: String) : AbstractTestGraph(name) {
    private val opened = ArrayList<DatasetGraphSparkles>()

    override fun getNewGraph(): Graph {
        val dsg = SparklesDatasets.memory(SparklesOptions.builder().autocommit(true).build())
        opened.add(dsg)
        return dsg.defaultGraph
    }

    override fun tearDown() {
        opened.forEach { it.close() }
        opened.clear()
        super.tearDown()
    }

    // The upstream versions of these two add generalized triples, whose predicate is a blank
    // node or a literal. Sparkles stores RDF triples only and refuses them, where TDB2
    // stores them. The overrides keep every upstream assertion on RDF triples, with IRI
    // predicates in place of `_R`, `_Q` and `11`, and check the refusal.

    override fun testContainsConcrete() {
        val g = getGraphWith("s P o; _x R _y; x S 0")
        for (t in listOf("s P o", "_x R _y", "x S 0")) assertTrue(t, g.contains(triple(t)))
        for (t in listOf("s P Oh", "S P O", "s p o", "_x r _y", "x S 1")) {
            assertFalse(t, g.contains(triple(t)))
        }
        assertRefused(g, "_x _R _y")
    }

    override fun testContainsNode() {
        val g = getNewGraph()
        graphAdd(g, "a P b; _c Q _d; a R 12")
        for (n in listOf("a", "P", "b", "_c", "Q", "_d", "R", "12")) {
            assertTrue(n, GraphUtil.containsNode(g, node(n)))
        }
        for (n in listOf("x", "_y", "99")) assertFalse(n, GraphUtil.containsNode(g, node(n)))
        assertRefused(g, "a 11 12")
    }

    private fun assertRefused(g: Graph, generalized: String) {
        val before = g.size()
        try {
            g.add(triple(generalized))
        } catch (_: JenaException) {
            assertEquals(before, g.size())
            return
        }
        fail("the generalized triple $generalized was stored")
    }
}
