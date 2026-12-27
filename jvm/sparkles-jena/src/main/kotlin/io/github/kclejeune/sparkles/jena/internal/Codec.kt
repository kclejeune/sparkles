package io.github.kclejeune.sparkles.jena.internal

import org.apache.jena.datatypes.BaseDatatype
import org.apache.jena.datatypes.TypeMapper
import org.apache.jena.graph.Node
import org.apache.jena.graph.NodeFactory
import org.apache.jena.graph.TextDirection
import org.apache.jena.graph.Triple
import org.apache.jena.sparql.core.Quad
import java.nio.charset.StandardCharsets

/**
 * The batch encoding of P04 §2.4, the Kotlin half of `crates/sparkles-ffi/src/encode.rs`.
 * Terms go to Rust as tagged byte strings, and results come back as row batches whose
 * cells index a term table that both sides build once per result.
 */
internal object Tag {
    const val NONE = 0
    const val IRI = 1
    const val BNODE = 2
    const val STRING = 3
    const val LANG = 4
    const val DIR_LANG = 5
    const val COMMON = 6
    const val TYPED = 7
    const val TRIPLE = 8
    const val DEFAULT_GRAPH = 9
    const val UNION_GRAPH = 10
    const val REPEAT = 11

    const val OP_ADD = 1
    const val OP_DELETE = 2

    const val FLAG_RESTART = 1
}

/** The version of the encoding this library speaks. */
internal const val ENCODING_VERSION: Int = 1

private const val XSD = "http://www.w3.org/2001/XMLSchema#"

/** The datatypes of tag 6, by index; the Rust side has the same table. */
internal val DATATYPES: Array<String> = arrayOf(
    XSD + "integer",
    XSD + "decimal",
    XSD + "double",
    XSD + "float",
    XSD + "boolean",
    XSD + "dateTime",
    XSD + "date",
    XSD + "time",
    XSD + "duration",
    XSD + "dayTimeDuration",
    XSD + "yearMonthDuration",
    XSD + "long",
    XSD + "int",
    XSD + "short",
    XSD + "byte",
    XSD + "nonNegativeInteger",
    XSD + "positiveInteger",
    XSD + "nonPositiveInteger",
    XSD + "negativeInteger",
    XSD + "unsignedLong",
    XSD + "unsignedInt",
    XSD + "gYear",
    XSD + "anyURI",
    "http://www.w3.org/1999/02/22-rdf-syntax-ns#JSON",
)

private val DATATYPE_INDEX: Map<String, Int> = DATATYPES.withIndex().associate { it.value to it.index }
private val XSD_STRING = XSD + "string"

/** A growable byte buffer with the encoding's primitives. */
internal class ByteBuf(initial: Int = 256) {
    private var buf = ByteArray(initial)
    var size: Int = 0
        private set

    private fun ensure(n: Int) {
        if (size + n > buf.size) {
            buf = buf.copyOf(maxOf(buf.size * 2, size + n))
        }
    }

    fun put(b: Int) {
        ensure(1)
        buf[size++] = b.toByte()
    }

    fun putLen(value: Int) {
        var n = value
        ensure(5)
        while (true) {
            val b = n and 0x7f
            n = n ushr 7
            if (n == 0) {
                buf[size++] = b.toByte()
                return
            }
            buf[size++] = (b or 0x80).toByte()
        }
    }

    fun putString(s: String) {
        // ASCII is written in place in one pass. A string with anything else is written
        // again from the start through the UTF-8 encoder.
        val n = s.length
        val start = size
        putLen(n)
        ensure(n)
        val b = buf
        val at = size
        for (i in 0 until n) {
            val c = s[i].code
            if (c >= 0x80) {
                size = start
                val bytes = s.toByteArray(StandardCharsets.UTF_8)
                putLen(bytes.size)
                ensure(bytes.size)
                System.arraycopy(bytes, 0, buf, size, bytes.size)
                size += bytes.size
                return
            }
            b[at + i] = c.toByte()
        }
        size = at + n
    }

    fun toByteArray(): ByteArray = buf.copyOf(size)

    /** The backing array, whose first [size] bytes are the buffer's, for the calls that take an array and a length. */
    val array: ByteArray get() = buf

    fun clear() {
        size = 0
        if (buf.size > (4 shl 20)) buf = ByteArray(256)
    }
}

/**
 * Writes terms into a batch. A term already written at the top level of the batch is
 * sent as a repeat of its position (tag 11), so a batch of quads sends each shared IRI once.
 */
internal class TermWriter(
    val buf: ByteBuf = ByteBuf(),
    repeats: Boolean = true,
    private val cacheLimit: Int = Int.MAX_VALUE,
) {
    /** `null` when every term is written in full, which suits a pattern of a few terms */
    private val positions: HashMap<Node, Int>? = if (repeats) HashMap() else null
    private var next = 0

    fun reset() {
        buf.clear()
        positions?.clear()
        next = 0
    }

    fun wildcard() = buf.put(Tag.NONE)

    /** A graph position: wildcard, the default graph, the union graph or a term. */
    fun graph(g: Node?) {
        when {
            g == null || g === Node.ANY || g.isVariable -> wildcard()
            Quad.isDefaultGraph(g) || g === Quad.tripleInQuad -> buf.put(Tag.DEFAULT_GRAPH)
            Quad.isUnionGraph(g) -> buf.put(Tag.UNION_GRAPH)
            else -> term(g)
        }
    }

    /** A subject, predicate or object position of a pattern: `null`, ANY and variables match anything. */
    fun slot(n: Node?) {
        if (n == null || n === Node.ANY || n.isVariable) wildcard() else term(n)
    }

    fun term(n: Node) {
        val positions = positions
        if (positions == null) {
            raw(n)
            return
        }
        val pos = positions[n]
        if (pos != null) {
            buf.put(Tag.REPEAT)
            buf.putLen(pos)
            return
        }
        raw(n)
        if (positions.size < cacheLimit) positions[n] = next
        next++
    }

    private fun raw(n: Node) {
        when {
            n.isURI -> {
                buf.put(Tag.IRI)
                buf.putString(n.uri)
            }
            n.isBlank -> {
                buf.put(Tag.BNODE)
                buf.putString(n.blankNodeLabel)
            }
            n.isLiteral -> literal(n)
            n.isTripleTerm -> {
                val t = n.triple
                buf.put(Tag.TRIPLE)
                raw(t.subject)
                raw(t.predicate)
                raw(t.`object`)
            }
            else -> throw IllegalArgumentException("not an RDF term: $n")
        }
    }

    private fun literal(n: Node) {
        val lang = n.literalLanguage
        if (!lang.isNullOrEmpty()) {
            val dir = n.literalBaseDirection
            if (dir != null) {
                buf.put(Tag.DIR_LANG)
                buf.putString(n.literalLexicalForm)
                buf.putString(lang)
                buf.put(if (dir == TextDirection.RTL) 1 else 0)
            } else {
                buf.put(Tag.LANG)
                buf.putString(n.literalLexicalForm)
                buf.putString(lang)
            }
            return
        }
        val dt = n.literalDatatypeURI
        if (dt == null || dt == XSD_STRING) {
            buf.put(Tag.STRING)
            buf.putString(n.literalLexicalForm)
            return
        }
        val i = DATATYPE_INDEX[dt]
        if (i != null) {
            buf.put(Tag.COMMON)
            buf.putString(n.literalLexicalForm)
            buf.put(i)
        } else {
            buf.put(Tag.TYPED)
            buf.putString(n.literalLexicalForm)
            buf.putString(dt)
        }
    }
}

/** The encoding of one quad pattern (graph, subject, predicate, object). */
internal fun encodePattern(g: Node?, s: Node?, p: Node?, o: Node?): ByteArray {
    val w = TermWriter(ByteBuf(128), repeats = false)
    w.graph(g)
    w.slot(s)
    w.slot(p)
    w.slot(o)
    return w.buf.toByteArray()
}

/** Each thread's cached writer for the pattern of a `contains`, `count` or `find`. */
private val PATTERN: ThreadLocal<TermWriter?> = ThreadLocal()

private const val MAX_RETAINED_PATTERN_BYTES = 64 * 1024

/**
 * Encode one quad pattern as [encodePattern] does into a leased thread-local pattern
 * buffer, and pass its array and length to `call`, which must be done with them before
 * it returns. Reentrant calls receive a fresh writer so nested probes cannot clobber an
 * outer pattern, and oversized buffers are released when the call ends.
 */
internal inline fun <R> withPattern(g: Node?, s: Node?, p: Node?, o: Node?, call: (ByteArray, Int) -> R): R {
    val leased = borrowPatternWriter()
    val w = leased ?: TermWriter(ByteBuf(128), repeats = false)
    try {
        w.graph(g)
        w.slot(s)
        w.slot(p)
        w.slot(o)
        return call(w.buf.array, w.buf.size)
    } finally {
        if (leased != null || w.buf.array.size <= MAX_RETAINED_PATTERN_BYTES) {
            returnPatternWriter(w)
        }
    }
}

@PublishedApi
internal fun borrowPatternWriter(): TermWriter? {
    val w = PATTERN.get() ?: return null
    PATTERN.set(null)
    w.reset()
    return w
}

@PublishedApi
internal fun returnPatternWriter(w: TermWriter) {
    if (w.buf.array.size <= MAX_RETAINED_PATTERN_BYTES && PATTERN.get() == null) {
        w.reset()
        PATTERN.set(w)
    }
}

/**
 * Writes the patterns of a batch of probes one after another, each as [encodePattern]
 * writes it. A term that an earlier pattern of the batch wrote is sent as a repeat.
 */
internal class PatternBatch(quads: Int, cacheLimit: Int = Int.MAX_VALUE) {
    private val w = TermWriter(ByteBuf(maxOf(128, 16 * minOf(quads, WRITE_BATCH_OPS))), cacheLimit = cacheLimit)
    val full: Boolean get() = w.buf.size >= WRITE_BATCH_BYTES

    fun add(g: Node?, s: Node?, p: Node?, o: Node?) {
        w.graph(g)
        w.slot(s)
        w.slot(p)
        w.slot(o)
    }

    fun toByteArray(): ByteArray = w.buf.toByteArray()
}

/** A batch of terms in the given order, `null` as tag 0. */
internal fun encodeTerms(nodes: List<Node?>): ByteArray {
    val w = TermWriter(ByteBuf(64))
    for (n in nodes) if (n == null) w.wildcard() else w.term(n)
    return w.buf.toByteArray()
}

/** Reads the terms of a batch. */
internal class ByteReader(private val b: ByteArray, var pos: Int = 0, private val direct: java.nio.ByteBuffer? = null) {
    private var scratch = ByteArray(0)
    private fun byte(i: Int): Byte = direct?.get(i) ?: b[i]
    fun u8(): Int = byte(pos++).toInt() and 0xff

    fun u16(): Int {
        val v = (byte(pos).toInt() and 0xff) or ((byte(pos + 1).toInt() and 0xff) shl 8)
        pos += 2
        return v
    }

    fun u32(): Int {
        val v = (byte(pos).toInt() and 0xff) or
            ((byte(pos + 1).toInt() and 0xff) shl 8) or
            ((byte(pos + 2).toInt() and 0xff) shl 16) or
            ((byte(pos + 3).toInt() and 0xff) shl 24)
        pos += 4
        return v
    }

    fun len(): Int {
        var n = 0
        var shift = 0
        while (true) {
            val x = u8()
            n = n or ((x and 0x7f) shl shift)
            if (x and 0x80 == 0) return n
            shift += 7
        }
    }

    fun string(): String {
        val n = len()
        val s = if (direct == null) String(b, pos, n, StandardCharsets.UTF_8) else {
            if (scratch.size < n) scratch = ByteArray(maxOf(n, 128))
            direct.get(pos, scratch, 0, n)
            String(scratch, 0, n, StandardCharsets.UTF_8)
        }
        pos += n
        return s
    }

    /** A term; the graph tags give Jena's default graph and union graph nodes. */
    fun term(): Node? = termOf(u8())

    private fun termOf(tag: Int): Node? = when (tag) {
        Tag.NONE -> null
        Tag.IRI -> NodeFactory.createURI(string())
        Tag.BNODE -> NodeFactory.createBlankNode(string())
        Tag.STRING -> NodeFactory.createLiteralString(string())
        Tag.LANG -> {
            val lex = string()
            NodeFactory.createLiteralLang(lex, string())
        }
        Tag.DIR_LANG -> {
            val lex = string()
            val lang = string()
            val dir = if (u8() == 1) TextDirection.RTL else TextDirection.LTR
            NodeFactory.createLiteralDirLang(lex, lang, dir)
        }
        Tag.COMMON -> {
            val lex = string()
            NodeFactory.createLiteralDT(lex, COMMON_TYPES[u8()])
        }
        Tag.TYPED -> {
            val lex = string()
            typed(lex, string())
        }
        Tag.TRIPLE -> {
            val s = termOf(u8())
            val p = termOf(u8())
            val o = termOf(u8())
            NodeFactory.createTripleTerm(Triple.create(s, p, o))
        }
        Tag.DEFAULT_GRAPH -> Quad.defaultGraphIRI
        Tag.UNION_GRAPH -> Quad.unionGraph
        else -> throw IllegalStateException("unknown term tag $tag")
    }

    /**
     * A literal of an uncommon datatype. Jena registers a datatype for the class of a Java
     * object that a program stores as a literal, and that datatype throws when it parses,
     * where others make an ill-formed literal. The type then keeps only its IRI, so that one
     * such literal does not end the read of a graph.
     */
    private fun typed(lex: String, iri: String): Node = try {
        NodeFactory.createLiteralDT(lex, TypeMapper.getInstance().getSafeTypeByName(iri))
    } catch (_: IllegalArgumentException) {
        NodeFactory.createLiteralDT(lex, BaseDatatype(iri))
    }

    private companion object {
        val COMMON_TYPES = DATATYPES.map { TypeMapper.getInstance().getSafeTypeByName(it) }.toTypedArray()
    }
}

/** One decoded row batch: `cells` holds `rows × columns` indexes into the decoder's table. */
internal class RowBatch(val rows: Int, val columns: Int, val cells: IntArray)

/**
 * Decodes the row batches of one result, keeping the term table across batches so that
 * a term is decoded and allocated once per result.
 */
internal class RowDecoder {
    /**
     * The terms of the table in its first [size] slots. A slot is never written again once
     * it holds a term: the table grows into a new array and restarts in a new array, so an
     * array that [nodes] returned keeps the terms of every batch decoded until then.
     */
    private var table: Array<Node?> = EMPTY
    private var size = 0

    fun clear() {
        table = EMPTY
        size = 0
    }

    fun decode(bytes: ByteArray): RowBatch = decode(ByteReader(bytes))

    fun decode(bytes: java.nio.ByteBuffer): RowBatch = decode(ByteReader(ByteArray(0), direct = bytes))

    private fun decode(r: ByteReader): RowBatch {
        val version = r.u8()
        check(version == ENCODING_VERSION) { "batch encoding $version, expected $ENCODING_VERSION" }
        val flags = r.u8()
        val n = r.u32()
        if (flags and Tag.FLAG_RESTART != 0) {
            table = if (n == 0) EMPTY else arrayOfNulls(n)
            size = 0
        } else if (size + n > table.size) {
            table = table.copyOf(maxOf(size + n, table.size * 2))
        }
        val t = table
        repeat(n) { t[size++] = r.term() ?: Node.ANY }
        val rows = r.u32()
        val cols = r.u16()
        val cells = IntArray(rows * cols)
        for (i in cells.indices) cells[i] = r.u32()
        return RowBatch(rows, cols, cells)
    }

    /**
     * The terms that the cells of the batches decoded so far name, by cell minus one. The
     * array keeps them after later batches, so a row can resolve its cells when it is read.
     */
    fun nodes(): Array<Node?> = table

    /** The node of a cell, or `null` for an unbound one. */
    fun node(cell: Int): Node? = if (cell == 0) null else table[cell - 1]

    private companion object {
        val EMPTY: Array<Node?> = arrayOfNulls(0)
    }
}
