package io.github.kclejeune.sparkles.jena.internal

import org.apache.jena.graph.Node
import org.apache.jena.sparql.core.Quad

/**
 * The engine's ids of the terms a thread probed last, so that a `contains` whose terms are
 * all known crosses as four numbers instead of the terms' text.
 *
 * An id is kept with the unique number of the index generation that gave it. The engine
 * compares that number with the generation it reads and refuses the ids of another one,
 * so an entry is never wrong, only out of date. A term the engine did not know is kept
 * with the number of terms that commits had added by then, which the engine compares too.
 * Membership itself is never remembered.
 *
 * Only IRIs and literals without a language are kept. A blank node's label depends on the
 * dataset's labels, and Jena may compare language tags without regard to case. A slot
 * keeps its node reachable, so a longer term than [MAX_CHARS] is not kept. That bounds a
 * thread's table at about 1 MiB, and with terms of 50 characters it takes about 150 KiB.
 */
internal class NodeIds private constructor() {
    private val nodes = arrayOfNulls<Node>(SLOTS)
    private val uids = LongArray(SLOTS)
    private val ids = LongArray(SLOTS)
    private val added = LongArray(SLOTS)
    private val out = LongArray(6)

    private fun slot(n: Node): Int = (n.hashCode() * -0x61c88647) ushr SHIFT

    /** The slot that holds `n`, or -1. */
    private fun find(n: Node): Int {
        val i = slot(n)
        val held = nodes[i]
        return if (held === n || (held != null && held == n)) i else -1
    }

    private fun keep(n: Node, id: Long) {
        val short = when {
            n.isURI -> n.uri.length <= MAX_CHARS
            n.isLiteral -> n.literalLanguage.isNullOrEmpty() &&
                n.literalLexicalForm.length + (n.literalDatatypeURI?.length ?: 0) <= MAX_CHARS
            else -> false
        }
        if (!short) return
        val i = slot(n)
        nodes[i] = n
        uids[i] = out[0]
        added[i] = out[1]
        ids[i] = id
    }

    /** The answer by ids: 1 or 0, or -1 when a term or its id is not known here. */
    private fun probe(src: Source, g: Node?, s: Node, p: Node, o: Node): Int {
        val si = find(s)
        if (si < 0) return -1
        val pi = find(p)
        if (pi < 0) return -1
        val oi = find(o)
        if (oi < 0) return -1
        val uid = uids[si]
        if (uids[pi] != uid || uids[oi] != uid) return -1
        var terms = -1L
        var gid = DEFAULT_GRAPH
        if (g != null) {
            val gi = find(g)
            if (gi < 0 || uids[gi] != uid) return -1
            gid = ids[gi]
            if (gid == ABSENT) terms = added[gi]
        }
        // any one unknown term decides the answer, if it is still unknown
        if (ids[si] == ABSENT) terms = maxOf(terms, added[si])
        if (ids[pi] == ABSENT) terms = maxOf(terms, added[pi])
        if (ids[oi] == ABSENT) terms = maxOf(terms, added[oi])
        return src.containsTerms(uid, terms, ids[si], ids[pi], ids[oi], gid)
    }

    private fun contains(src: Source, g: Node?, s: Node, p: Node, o: Node): Boolean {
        val named = if (g == null || Quad.isDefaultGraph(g)) null else g
        val known = probe(src, named, s, p, o)
        if (known >= 0) return known != 0
        out[0] = 0
        val found = withPattern(g, s, p, o) { b, n -> src.resolveTerms(b, n, out) }
        if (out[0] != 0L) {
            keep(s, out[2])
            keep(p, out[3])
            keep(o, out[4])
            if (named != null) keep(named, out[5])
        }
        return found
    }

    companion object {
        private const val SLOTS = 1024
        private const val SHIFT = 22
        private const val MAX_CHARS = 256

        /** The id of the default graph, and what stands for a term the engine does not know. */
        private const val DEFAULT_GRAPH = 1L shl 60
        private const val ABSENT = -1L

        private val TABLE: ThreadLocal<NodeIds> = ThreadLocal.withInitial { NodeIds() }

        /** Whether a quad matches the pattern on `src`, by ids where the four terms allow it. */
        fun contains(src: Source, g: Node?, s: Node?, p: Node?, o: Node?): Boolean {
            if (src.namesTerms && g != null && s != null && p != null && o != null &&
                g.isConcrete && s.isConcrete && p.isConcrete && o.isConcrete && !Quad.isUnionGraph(g)
            ) {
                return TABLE.get().contains(src, g, s, p, o)
            }
            return withPattern(g, s, p, o) { b, n -> src.contains(b, n) }
        }
    }
}
