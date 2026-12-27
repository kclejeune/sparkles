import io.github.kclejeune.sparkles.jena.SparklesDatasets
import org.apache.jena.fuseki.main.FusekiServer
import org.apache.jena.query.DatasetFactory
import org.apache.jena.rdf.model.ModelFactory
import org.apache.jena.rdfconnection.RDFConnection
import org.apache.jena.riot.Lang
import org.apache.jena.riot.RDFParser
import org.apache.jena.sparql.core.DatasetGraph
import org.apache.jena.sparql.core.DatasetGraphFactory
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test

/**
 * The protocol checks of testsuite/jena-clients/JenaClients.java, which `mise run
 * test:jena-clients` runs against the Sparkles server, here against Jena's Fuseki over a
 * Sparkles dataset and over Jena's own. JenaClients is a single source file in the
 * default package, so this class is in it too.
 */
class JenaClientsTest {
    private val endpoints = """
        fuseki:endpoint [ fuseki:operation fuseki:query ] ;
        fuseki:endpoint [ fuseki:operation fuseki:update ] ;
        fuseki:endpoint [ fuseki:operation fuseki:gsp-rw ] ;
        fuseki:endpoint [ fuseki:operation fuseki:query ; fuseki:name "sparql" ] ;
        fuseki:endpoint [ fuseki:operation fuseki:query ; fuseki:name "query" ] ;
        fuseki:endpoint [ fuseki:operation fuseki:update ; fuseki:name "update" ] ;
        fuseki:endpoint [ fuseki:operation fuseki:gsp-rw ; fuseki:name "data" ] ;
        fuseki:endpoint [ fuseki:operation fuseki:gsp-r ; fuseki:name "get" ] ;
        fuseki:endpoint [ fuseki:operation fuseki:upload ; fuseki:name "upload" ]
    """

    private fun fuseki(dataset: String): Int {
        val model = ModelFactory.createDefaultModel()
        RDFParser.fromString(
            """
            PREFIX fuseki: <http://jena.apache.org/fuseki#>
            PREFIX ja: <http://jena.hpl.hp.com/2005/11/Assembler#>
            PREFIX s: <urn:x-sparkles:assembler#>
            <urn:service> a fuseki:Service ; fuseki:name "jc" ; fuseki:dataset <urn:dataset> ; $endpoints .
            <urn:dataset> $dataset .
            """,
            Lang.TURTLE,
        ).parse(model)
        val server = FusekiServer.create().port(0).parseConfig(model).build()
        try {
            server.start()
            val base = "http://localhost:${server.port}"
            JenaClients.reset(base)
            JenaClients.protocols("$base/jc", JenaClients.Server.FUSEKI)
            assertTrue(JenaClients.failures.isEmpty(), "$dataset\n" + JenaClients.failures.joinToString("\n"))
            return JenaClients.passed
        } finally {
            server.stop()
        }
    }

    @Test fun fuseki_over_sparkles_answers_the_clients_as_fuseki_over_jena_does() {
        val jena = fuseki("a ja:DatasetTxnMem")
        val sparkles = fuseki("a s:DatasetSparkles ; s:memory true")
        assertEquals(jena, sparkles)
    }

    @Test fun an_embedded_connection_does_what_the_remote_ones_do() {
        val stores = listOf<() -> DatasetGraph>(DatasetGraphFactory::createTxnMem, { SparklesDatasets.memory() })
        for (open in stores) {
            val dataset = DatasetFactory.wrap(open())
            try {
                RDFConnection.connect(dataset).use(JenaClients::exerciseConnection)
            } finally {
                dataset.close()
            }
        }
    }
}
