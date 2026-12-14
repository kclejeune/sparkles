// Ontop CLI's query command writes CSV, which loses RDF term types. Use the
// same release's RDF4J repository and write SPARQL Results JSON instead.
import it.unibz.inf.ontop.injection.OntopSQLOWLAPIConfiguration;
import it.unibz.inf.ontop.rdf4j.repository.OntopRepository;
import java.io.*;
import java.nio.file.*;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.SQLException;
import java.util.*;
import org.eclipse.rdf4j.model.*;
import org.eclipse.rdf4j.model.vocabulary.OWL;
import org.eclipse.rdf4j.model.vocabulary.RDF;
import org.eclipse.rdf4j.query.resultio.sparqljson.SPARQLResultsJSONWriter;
import org.eclipse.rdf4j.rio.*;
import org.eclipse.rdf4j.rio.helpers.AbstractRDFHandler;
import org.semanticweb.owlapi.apibinding.OWLManager;
import org.semanticweb.owlapi.profiles.OWL2QLProfile;

public final class OntopQL {
    static void query(String mapping, String query, String output) throws Exception {
        var builder = OntopSQLOWLAPIConfiguration.defaultBuilder()
            .propertyFile("db.properties").ontologyFile("schema.owl");
        if (mapping.endsWith(".obda")) builder.nativeOntopMappingFile(mapping);
        else builder.r2rmlMappingFile(mapping);
        try (var repo = OntopRepository.defaultRepository(builder.build())) {
            repo.init();
            try (var connection = repo.getConnection();
                 var out = new BufferedOutputStream(new FileOutputStream(output))) {
                connection.prepareTupleQuery(Files.readString(Path.of(query)))
                    .evaluate(new SPARQLResultsJSONWriter(out));
            }
        }
    }

    // Use the same profile projection for both engines, including the RL check.
    static void lubm(String input) throws Exception {
        var manager = OWLManager.createOWLOntologyManager();
        var ontology = manager.loadOntologyFromOntologyDocument(new File(input));
        var profile = new OWL2QLProfile();
        var report = profile.checkOntology(ontology);
        for (var violation : report.getViolations()) {
            System.err.println(violation);
            ontology.remove(Objects.requireNonNull(violation.getAxiom()));
        }
        if (!profile.checkOntology(ontology).isInProfile())
            throw new IllegalArgumentException("LUBM projection outside OWL 2 QL");
        try (var out = new FileOutputStream("schema.owl")) {
            manager.saveOntology(ontology, out);
        }
    }

    // A separate table per class or property and object type. rr:column
    // preserves complete IRIs without the percent encoding of rr:template.
    static class Loader extends AbstractRDFHandler {
        final Connection db;
        final RDFWriter nt;
        final PrintWriter mapping;
        final Map<String, PreparedStatement> inserts = new LinkedHashMap<>();
        int pending;

        Loader(Connection db, RDFWriter nt, PrintWriter mapping) {
            this.db = db;
            this.nt = nt;
            this.mapping = mapping;
        }

        @Override public void handleStatement(Statement st) {
            var pred = st.getPredicate();
            var obj = st.getObject();
            // UBA's file-local ontology headers and imports are not assertions.
            if (pred.equals(OWL.IMPORTS) || obj.equals(OWL.ONTOLOGY)) return;
            if (!(st.getSubject() instanceof IRI) || obj instanceof BNode)
                throw new IllegalArgumentException("Expected named assertions: " + st);
            String target;
            if (pred.equals(RDF.TYPE)) {
                target = "rr:class <" + obj + ">";
            } else {
                String object = "rr:termType rr:IRI";
                if (obj instanceof Literal l) {
                    object = l.getLanguage().map(tag -> "rr:language \"" + tag + "\"")
                        .orElse("rr:datatype <" + l.getDatatype() + ">");
                }
                target = "rr:predicateObjectMap [ rr:predicate <" + pred
                    + ">; rr:objectMap [ rr:column \"O\"; " + object + " ] ]";
            }
            try {
                var insert = inserts.get(target);
                if (insert == null) {
                    String table = "T" + inserts.size();
                    try (var ddl = db.createStatement()) {
                        // UBA repeats some assertions across departments.
                        ddl.execute("CREATE TABLE " + table
                            + " (S VARCHAR, O VARCHAR, PRIMARY KEY (S, O))");
                    }
                    mapping.println("<urn:map:" + table + "> rr:logicalTable [ rr:tableName \"" + table
                        + "\" ]; rr:subjectMap [ rr:column \"S\"; rr:termType rr:IRI"
                        + (pred.equals(RDF.TYPE) ? "; " + target + " ]" : " ]; " + target) + " .");
                    insert = db.prepareStatement("MERGE INTO " + table + " VALUES (?, ?)");
                    inserts.put(target, insert);
                }
                insert.setString(1, st.getSubject().stringValue());
                insert.setString(2, obj.stringValue());
                insert.addBatch();
                if (++pending >= 8192) flush();
                nt.handleStatement(st);
            } catch (SQLException e) {
                throw new IllegalStateException(e);
            }
        }

        void flush() throws SQLException {
            for (var insert : inserts.values()) insert.executeBatch();
            pending = 0;
        }
    }

    static void load(String[] args) throws Exception {
        try (var db = DriverManager.getConnection("jdbc:h2:./db", "sa", "");
             var out = new BufferedOutputStream(new FileOutputStream("asserted.nt"));
             var mapping = new PrintWriter("mapping.ttl", "UTF-8")) {
            db.setAutoCommit(false);
            mapping.println("@prefix rr: <http://www.w3.org/ns/r2rml#> .");
            var nt = Rio.createWriter(RDFFormat.NTRIPLES, out);
            nt.startRDF();
            var loader = new Loader(db, nt, mapping);
            var parser = Rio.createParser(RDFFormat.RDFXML).setRDFHandler(loader);
            for (int i = 1; i < args.length; i++) {
                try (var in = Files.newInputStream(Path.of(args[i]))) {
                    parser.parse(in, "urn:benchmark:");
                }
            }
            loader.flush();
            db.commit();
            nt.endRDF();
            if (mapping.checkError() || loader.inserts.isEmpty())
                throw new IOException("Could not write a nonempty mapping");
        }
    }

    public static void main(String[] args) throws Exception {
        switch (args[0]) {
            case "query" -> query(args[1], args[2], args[3]);
            case "lubm" -> lubm(args[1]);
            case "load" -> load(args);
            case "npd" -> org.h2.tools.RunScript.main("-url", "jdbc:h2:./db;MODE=PostgreSQL",
                "-user", "sa", "-script", "npd.sql");
            default -> throw new IllegalArgumentException(args[0]);
        }
    }
}
