package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.internal.ffi
import io.github.kclejeune.sparkles.jena.internal.toInfo

public class SparklesHistory internal constructor(private val owner: DatasetGraphSparkles) {
    public fun status(): org.apache.jena.atlas.json.JsonObject { owner.checkOpen(); return document(ffi { owner.handle.ffi.historyStatus() }).asObject }
    public fun commit(reference: String): org.apache.jena.atlas.json.JsonObject? { owner.checkOpen(); return ffi { owner.handle.ffi.historyCommit(reference) }?.let { document(it).asObject } }
    @JvmOverloads public fun diff(from: String, to: String = "head", maxQuads: Long = 0): org.apache.jena.atlas.json.JsonObject = SparklesOperation().use { diff(from, to, maxQuads, it) }
    public fun diff(from: String, to: String, maxQuads: Long, operation: SparklesOperation): org.apache.jena.atlas.json.JsonObject { owner.checkOpen(); require(maxQuads >= 0); return document(ffi { owner.handle.ffi.historyDiff(from, to, maxQuads.toULong(), operation.native) }).asObject }
    @JvmOverloads public fun changes(after: Long, maxCommits: Int = 100, maxQuads: Long = 0): org.apache.jena.atlas.json.JsonObject = SparklesOperation().use { changes(after, maxCommits, maxQuads, it) }
    public fun changes(after: Long, maxCommits: Int, maxQuads: Long, operation: SparklesOperation): org.apache.jena.atlas.json.JsonObject { owner.checkOpen(); require(after >= 0 && maxCommits > 0 && maxQuads >= 0); return document(ffi { owner.handle.ffi.historyChanges(after.toULong(), maxCommits.toUInt(), maxQuads.toULong(), operation.native) }).asObject }
    @JvmOverloads public fun query(graph: org.apache.jena.graph.Node? = null, subject: org.apache.jena.graph.Node? = null, predicate: org.apache.jena.graph.Node? = null, value: org.apache.jena.graph.Node? = null, from: String? = null, to: String? = null, limit: Int = 1000, descending: Boolean = false): org.apache.jena.atlas.json.JsonObject = SparklesOperation().use { operation -> owner.checkOpen(); require(limit >= 0); document(ffi { owner.handle.ffi.historyQuery(io.github.kclejeune.sparkles.jena.internal.encodePattern(graph, subject, predicate, value), from, to, limit.toUInt(), descending, operation.native) }).asObject }
    public fun prune(): Long { owner.checkNoTxn("history.prune"); return ffi { owner.handle.ffi.historyPrune() }.toLong() }
    public fun tick(): org.apache.jena.atlas.json.JsonObject { owner.checkNoTxn("history.tick"); return document(ffi { owner.handle.ffi.historyTick() }).asObject }
    public fun waitForCommit(after: Long, timeoutMillis: Long): Long? { owner.checkOpen(); require(after >= 0 && timeoutMillis >= 0); return ffi { owner.handle.ffi.historyWait(after.toULong(), timeoutMillis.toULong()) }?.toLong() }
    @JvmOverloads
    public fun commits(limit: Int = 100): List<CommitInfo> = page("latest", null, limit)
    @JvmOverloads
    public fun before(commit: Long, limit: Int = 100): List<CommitInfo> = page("before", commit, limit)
    @JvmOverloads
    public fun after(commit: Long, limit: Int = 100): List<CommitInfo> = page("after", commit, limit)
    private fun page(direction: String, cursor: Long?, limit: Int): List<CommitInfo> {
        owner.checkOpen(); require(limit >= 0); require(cursor == null || cursor >= 0)
        return ffi { owner.handle.ffi.commits(direction, cursor?.toULong(), limit.toUInt()) }.map { it.toInfo() }
    }
}
