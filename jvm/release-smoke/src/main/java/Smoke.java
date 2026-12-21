import io.github.kclejeune.sparkles.jena.SparklesDatasets;
import org.apache.jena.query.DatasetFactory;
import org.apache.jena.query.QueryExecution;
import org.apache.jena.system.Txn;

public final class Smoke {
    public static void main(String[] args) {
        try (var graph = SparklesDatasets.memory()) {
            var ds = DatasetFactory.wrap(graph);
            Txn.executeWrite(ds, () -> {
                var model = ds.getDefaultModel();
                for (int i = 0; i < 10; i++) {
                    model.createResource("urn:s" + i).addProperty(model.createProperty("urn:p"), "value");
                }
            });
            Txn.executeRead(ds, () -> {
                try (var rows = QueryExecution.dataset(ds).query("SELECT ?s { ?s <urn:p> ?o }").build();
                        var ask = QueryExecution.dataset(ds).query("ASK { <urn:s9> <urn:p> ?o }").build()) {
                    if (rows.execSelect().rewindable().size() != 10 || !ask.execAsk()) {
                        throw new AssertionError("unexpected query result");
                    }
                }
            });
        }
    }
}
