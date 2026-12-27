package io.github.kclejeune.sparkles.jena.contract

import io.github.kclejeune.sparkles.jena.DatasetGraphSparkles
import io.github.kclejeune.sparkles.jena.SparklesDatasets
import io.github.kclejeune.sparkles.jena.SparklesOptions
import junit.framework.Test
import junit.framework.TestCase
import junit.framework.TestResult
import org.apache.jena.graph.Graph
import org.apache.jena.graph.test.AbstractTestReifier
import org.apache.jena.rdf.model.Model
import org.apache.jena.rdf.model.ModelFactory
import org.apache.jena.rdf.model.RDFList
import org.apache.jena.rdf.model.test.AbstractTestModel
import org.apache.jena.rdf.model.test.AbstractTestPackage
import org.apache.jena.rdf.model.test.helpers.TestingModelFactory
import org.apache.jena.shared.PrefixMapping
import org.apache.jena.vocabulary.RDF
import org.junit.internal.runners.JUnit38ClassRunner
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertThrows
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.runner.RunWith
import org.junit.jupiter.api.Test as JupiterTest

/*
 * jena-core's Model and reification contracts (JUnit 3 suites) on the default graph of a
 * Sparkles dataset with autocommit, since the suites write outside transactions.
 */

private val opened = ArrayList<DatasetGraphSparkles>()

private fun newGraph(): Graph =
    SparklesDatasets.memory(SparklesOptions.builder().autocommit(true).build()).also { opened.add(it) }.defaultGraph

private fun closeAll() {
    opened.forEach { it.close() }
    opened.clear()
}

class TestModelSparkles(name: String) : AbstractTestModel(name) {
    override fun getModel(): Model = ModelFactory.createModelForGraph(newGraph())

    override fun tearDown() {
        super.tearDown()
        closeAll()
    }
}

class TestReifierSparkles(name: String) : AbstractTestReifier(name) {
    override fun getGraph(): Graph = newGraph()

    override fun tearDown() {
        super.tearDown()
        closeAll()
    }
}

private object SparklesModels : TestingModelFactory {
    override fun createModel(): Model = ModelFactory.createModelForGraph(newGraph())

    override fun createModel(base: Graph): Model = ModelFactory.createModelForGraph(base)

    override fun getPrefixMapping(): PrefixMapping = createModel().graph.prefixMapping
}

/** The two tests left out of [SparklesModelPackage]. [ModelPackageExclusionsTest] covers them. */
private val EXCLUDED = setOf(
    // It removes statements through the iterator of a read. A statement iterator reads a
    // snapshot, as TDB2's does, and both throw the UnsupportedOperationException that
    // Jena's iterators declare.
    "TestIterators.testIteratorRemove",
    // It reads list0.rdf to list5.rdf into one model, where the root then has several
    // lists, and expects getProperty to return the newest of them. Jena's contract is
    // that any of them may be returned.
    "TestList.testTail",
)

/** The suite that Jena runs on each of its own Model implementations. */
private class SparklesModelPackage : AbstractTestPackage("Model on Sparkles", SparklesModels) {
    // the constructor of the superclass calls this
    override fun addTest(test: Test) {
        val name = (test as? TestCase)?.let { "${it.javaClass.simpleName}.${it.name}" }
        if (name !in EXCLUDED) super.addTest(test)
    }

    override fun runTest(test: Test, result: TestResult) {
        try {
            super.runTest(test, result)
        } finally {
            closeAll()
        }
    }
}

/** Runs the suite, since JUnit finds a static `suite()` twice in a Kotlin class. */
class ModelPackageRunner(@Suppress("UNUSED_PARAMETER") type: Class<*>) : JUnit38ClassRunner(SparklesModelPackage())

@RunWith(ModelPackageRunner::class)
class TestModelPackageSparkles

/** What Sparkles does in the cases of the excluded upstream tests. */
class ModelPackageExclusionsTest {
    @AfterEach
    fun after() = closeAll()

    @JupiterTest
    fun aStatementIteratorRefusesRemoval() {
        val model = SparklesModels.createModel()
        model.createResource("http://ex/s").addProperty(RDF.type, RDF.List)
        val it = model.listStatements()
        it.next()
        assertThrows(UnsupportedOperationException::class.java) { it.remove() }
        it.close()
        assertEquals(1, model.size())
    }

    @JupiterTest
    fun theTailsOfAListEndInNil() {
        for (length in 0..5) {
            val model = SparklesModels.createModel()
            model.read(javaClass.getResource("/ontology/list$length.rdf")!!.toString())
            val ns = "uri:urn:x-rdf:test#"
            val head = model.getResource(ns + "root").getRequiredProperty(model.getProperty(ns, "p"))
            var list = head.resource.`as`(RDFList::class.java)
            repeat(length) { list = list.tail }
            assertTrue(list.isEmpty, "list$length.rdf")
        }
    }

    @JupiterTest
    fun aJavaObjectStoredAsALiteralKeepsItsLexicalForm() {
        val model = SparklesModels.createModel()
        val literal = model.createTypedLiteral(StringBuilder("text"))
        val s = model.createResource("http://ex/s").addLiteral(RDF.value, literal)
        val read = s.getProperty(RDF.value).literal
        assertEquals("text", read.lexicalForm)
        assertEquals(literal.datatypeURI, read.datatypeURI)
        assertTrue(model.contains(s, RDF.value, read))
    }
}
