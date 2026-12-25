package io.github.kclejeune.sparkles.jena.engine

import io.github.kclejeune.sparkles.jena.DatasetGraphSparkles
import io.github.kclejeune.sparkles.jena.SparklesFallback
import io.github.kclejeune.sparkles.jena.internal.GraphViewSparkles
import org.apache.jena.datatypes.xsd.XSDDatatype
import org.apache.jena.graph.Node
import org.apache.jena.graph.NodeFactory
import org.apache.jena.graph.Triple
import org.apache.jena.query.Query
import org.apache.jena.query.Syntax
import org.apache.jena.sparql.JenaTransactionException
import org.apache.jena.sparql.core.BasicPattern
import org.apache.jena.sparql.core.Quad
import org.apache.jena.sparql.core.Var
import org.apache.jena.sparql.engine.ExecutionContext
import org.apache.jena.sparql.engine.QueryIterator
import org.apache.jena.sparql.engine.binding.Binding
import org.apache.jena.sparql.engine.binding.BindingFactory
import org.apache.jena.sparql.engine.iterator.QueryIter1
import org.apache.jena.sparql.engine.iterator.QueryIterPlainWrapper
import org.apache.jena.sparql.engine.main.StageBuilder
import org.apache.jena.sparql.engine.main.StageGenerator
import org.apache.jena.sparql.syntax.ElementData
import org.apache.jena.sparql.syntax.ElementGroup
import org.apache.jena.sparql.syntax.ElementNamedGraph
import org.apache.jena.sparql.syntax.ElementTriplesBlock
import org.apache.jena.sparql.util.Context
import java.util.concurrent.atomic.AtomicInteger

/**
 * The basic graph patterns of a query that falls back to ARQ, run in Sparkles. ARQ keeps
 * everything around them, such as filters, Java functions and property functions. A pattern
 * whose input is one empty solution runs as one query. A pattern with an input of several
 * solutions runs as one query for each chunk of them, which carries the solutions in a
 * `VALUES` block. Everything else goes to the stage generator the request already had.
 */
internal class StageBatching(private val dsg: DatasetGraphSparkles, private val original: Context) : StageGenerator {
    private val standard: StageGenerator = StageBuilder.chooseStageGenerator(original)
    private val namedGraphs = AtomicInteger()

    override fun execute(pattern: BasicPattern, input: QueryIterator, exec: ExecutionContext): QueryIterator {
        val graph = exec.activeGraph as? GraphViewSparkles
        if (graph == null || graph.dataset !== dsg || pattern.isEmpty) return standard.execute(pattern, input, exec)
        val stage = stage(pattern, graph.graphName) ?: return standard.execute(pattern, input, exec)
        if (input.isJoinIdentity) {
            if (!stage.whole()) return standard.execute(pattern, input, exec)
            input.close()
            return stage.run(exec)
        }
        return BatchedStage(stage, input, exec)
    }

    private fun stage(pattern: BasicPattern, name: Node?): Stage? {
        val union = Quad.isUnionGraph(name)
        val graph = if (union || name == null || Quad.isDefaultGraph(name)) null else name
        if (graph != null && !(graph.isURI && plainIri(graph.uri))) return null
        val properties = knownOf(dsg, original).propertyFunctions
        val vars = LinkedHashMap<Var, Var>()
        // The variables get names of their own, since those ARQ makes up for blank nodes and
        // scopes cannot be written in a query.
        fun term(n: Node): Node? = when {
            n.isVariable -> vars.getOrPut(Var.alloc(n)) { Var.alloc("v${vars.size}") }
            plain(n) -> n
            else -> null
        }
        val renamed = BasicPattern()
        for (t in pattern.list) {
            // A property function that reaches a stage was turned off in the context, so its
            // predicate matches triples. Sparkles would call the function.
            if (t.predicate.isURI && t.predicate.uri in properties) return null
            renamed.add(Triple.create(term(t.subject) ?: return null, term(t.predicate) ?: return null, term(t.`object`) ?: return null))
        }
        return Stage(pattern, renamed, vars, graph, union)
    }

    /** One basic graph pattern over one graph. */
    inner class Stage(
        private val pattern: BasicPattern,
        private val renamed: BasicPattern,
        private val vars: Map<Var, Var>,
        private val graph: Node?,
        private val union: Boolean,
    ) {
        private val originals: Map<String, Var> = vars.entries.associate { (from, to) -> to.varName to from }

        /**
         * Whether the pattern alone is worth a query. One triple pattern is one `find`
         * already. `GRAPH ?g` runs the stage again for every graph, and a dataset can have
         * a great many small ones, so only the first few named graphs of a request count.
         */
        fun whole(): Boolean = pattern.size() >= 2 && (graph == null || namedGraphs.incrementAndGet() <= NAMED_GRAPHS)

        fun standard(rows: List<Binding>, exec: ExecutionContext): QueryIterator =
            standard.execute(pattern, QueryIterPlainWrapper.create(rows.iterator(), exec), exec)

        /** The pattern's own solutions. */
        fun run(exec: ExecutionContext): QueryIterSparkles {
            val group = ElementGroup()
            addPattern(group)
            val q = select(group)
            for (v in vars.values) q.addResultVar(v)
            if (vars.isEmpty()) q.isQueryResultStar = true
            return open(q, exec, listOf(BindingFactory.empty()), noCache = false) { originals[it] ?: Var.alloc(it) }
        }

        /** The solutions of the pattern joined with these, or `null` when a term cannot be written in a query. */
        fun join(rows: List<Binding>, exec: ExecutionContext): Joined? {
            val bound = vars.entries.filter { (from, _) -> rows.any { it.contains(from) } }
            val group = ElementGroup()
            val data = ElementData()
            data.add(ROW)
            for ((_, to) in bound) data.add(to)
            rows.forEachIndexed { i, row ->
                val b = BindingFactory.builder()
                b.add(ROW, NodeFactory.createLiteralDT(i.toString(), XSDDatatype.XSDinteger))
                for ((from, to) in bound) {
                    val n = row.get(from) ?: continue
                    if (!plain(n)) return null
                    b.add(to, n)
                }
                data.add(b.build())
            }
            group.addElement(data)
            addPattern(group)
            val q = select(group)
            q.addResultVar(ROW)
            // a variable that every input solution binds has nothing to bring back
            val news = vars.entries.filter { (from, _) -> rows.any { !it.contains(from) } }
            for ((_, to) in news) q.addResultVar(to)
            // The answer has the original names again, where the query may use `?row` itself.
            val number = numberVar(rows)
            val iter = open(q, exec, rows, noCache = true) { if (it == ROW.varName) number else originals[it] ?: Var.alloc(it) }
            return Joined(iter, rows, number, news.map { it.key })
        }

        /** A variable for the number of the input solution that neither the pattern nor an input solution has. */
        private fun numberVar(rows: List<Binding>): Var {
            var v = ROW
            var i = 0
            while (v in vars || rows.any { it.contains(v) }) v = Var.alloc("row${i++}")
            return v
        }

        private fun addPattern(group: ElementGroup) {
            val block = ElementTriplesBlock(renamed)
            if (graph == null) {
                group.addElement(block)
            } else {
                group.addElement(ElementNamedGraph(graph, ElementGroup().also { it.addElement(block) }))
            }
        }

        private fun open(q: Query, exec: ExecutionContext, rows: List<Binding>, noCache: Boolean, column: (String) -> Var): QueryIterSparkles {
            val base = requestOptions(dsg, original, null)
            val opts = base.copy(unionDefaultGraph = union, noCache = base.noCache || noCache)
            return QueryIterSparkles(
                dsg, q, QueryEngineSparkles.sparklesText(q), opts, BindingFactory.empty(), exec.context,
                SparklesFallback.NEVER, column,
            ) { standard(rows, exec) }
        }
    }

    /** The answer for one chunk, whose rows name the input solution each one extends in `number`. */
    class Joined(
        private val iter: QueryIterSparkles,
        private val rows: List<Binding>,
        private val number: Var,
        private val news: List<Var>,
    ) {
        fun hasNext(): Boolean = iter.hasNext()

        fun next(): Binding {
            val b = iter.nextBinding()
            if (iter.recovered) return b
            val parent = rows[b.get(number).literalLexicalForm.toInt()]
            val out = BindingFactory.builder(parent)
            for (v in news) if (!parent.contains(v)) b.get(v)?.let { out.add(v, it) }
            return out.build()
        }

        fun close() = iter.close()

        fun cancel() = iter.cancel()
    }

    /** A stage with an input, whose chunks grow so that a query that stops early reads little. */
    private inner class BatchedStage(
        private val stage: Stage,
        input: QueryIterator,
        private val exec: ExecutionContext,
    ) : QueryIter1(input, exec) {
        private val txn = dsg.txn()
        private var size = FIRST_CHUNK

        // requestSubCancel reads these from the thread that cancels
        @Volatile private var joined: Joined? = null
        @Volatile private var plain: QueryIterator? = null

        override fun hasNextBinding(): Boolean {
            // the next chunk would otherwise read a later state than the earlier ones
            if (txn != null && !txn.active) throw JenaTransactionException("the transaction of this query has ended")
            while (true) {
                joined?.let { if (it.hasNext()) return true }
                plain?.let { if (it.hasNext()) return true }
                closeSubIterator()
                val rows = ArrayList<Binding>()
                while (rows.size < size && input.hasNext()) rows.add(input.nextBinding())
                if (rows.isEmpty()) return false
                size = minOf(size * 4, LAST_CHUNK)
                open(rows)
            }
        }

        private fun open(rows: List<Binding>) {
            if (rows.size == 1 && rows[0].isEmpty && stage.whole()) {
                plain = stage.run(exec)
                return
            }
            // A few solutions make a pattern selective, and `find` answers it without
            // preparing a query.
            if (rows.size >= MIN_ROWS) joined = stage.join(rows, exec)
            if (joined == null) plain = stage.standard(rows, exec)
        }

        override fun moveToNextBinding(): Binding = joined?.next() ?: plain!!.nextBinding()

        override fun closeSubIterator() {
            joined?.close()
            joined = null
            plain?.close()
            plain = null
        }

        override fun requestSubCancel() {
            joined?.cancel()
            plain?.cancel()
        }
    }

    private companion object {
        /**
         * The column with the number of the input solution. In the query's text the pattern's
         * variables are `v0`, `v1` and so on, so none of them has this name.
         */
        val ROW: Var = Var.alloc("row")
        const val MIN_ROWS = 4
        const val FIRST_CHUNK = 16
        const val LAST_CHUNK = 1024
        const val NAMED_GRAPHS = 16
        val SCHEME = Regex("[A-Za-z][A-Za-z0-9+.-]*:.*")

        /** Whether the term means the same written in a query. A blank node or a triple term does not. */
        fun plain(n: Node): Boolean = when {
            n.isURI -> plainIri(n.uri)
            n.isLiteral -> n.literalDatatypeURI?.let(::plainIri) ?: true
            else -> false
        }

        /**
         * Whether the IRI can be written between angle brackets and read back unchanged. An
         * application can make a node from any string, a relative IRI depends on a base, and
         * a dot segment might be resolved.
         */
        fun plainIri(iri: String): Boolean =
            SCHEME.matches(iri) && !iri.contains("/.") && iri.none { it <= ' ' || it in "<>\"{}|^`\\" }

        fun select(pattern: ElementGroup): Query = Query().apply {
            syntax = Syntax.syntaxARQ
            setQuerySelectType()
            queryPattern = pattern
        }
    }
}
