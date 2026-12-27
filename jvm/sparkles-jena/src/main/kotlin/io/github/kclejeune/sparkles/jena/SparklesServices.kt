package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.internal.ffi
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiLiveQuery
import org.apache.jena.atlas.json.JsonArray
import org.apache.jena.atlas.json.JsonObject
import org.apache.jena.atlas.json.JsonValue
import java.util.concurrent.atomic.AtomicBoolean
import java.util.function.Consumer

internal fun DatasetGraphSparkles.operation(op: String, write: Boolean, args: JsonObject): JsonValue {
    if (write) checkNoTxn(op) else checkCapture(op)
    return SparklesOperation().use { call ->
        document(ffi { handle.ffi.datasetOperation(op, args.bytes(), call.native) })
    }
}

private fun args(vararg fields: Pair<String, Any?>): JsonObject = JsonObject().also { obj ->
    fields.forEach { (key, value) ->
        when (value) {
            null -> Unit
            is String -> obj.put(key, value)
            is JsonValue -> obj.put(key, value)
            is Boolean -> obj.put(key, value)
            is Number -> obj.put(key, value.toLong())
            else -> error("Invalid argument $key")
        }
    }
}

private fun strings(values: List<String>): JsonArray = JsonArray().also { a -> values.forEach { a.add(it) } }

/** What a clone made with `jobs` took of its source's job records. */
public data class ClonedJobs(
    /** The runs copied, ended ones included. */
    public val runs: Long,
    /** The copied runs that had not ended, which wait paused in the clone. */
    public val paused: Long,
    /** The outbox deliveries copied. */
    public val deliveries: Long,
    /** The recurring jobs copied, all paused. */
    public val schedules: Long,
    /** The runs of maintained analyses, which are not copied. */
    public val skipped: Long,
)
internal fun io.github.kclejeune.sparkles.jena.internal.ffi.ClonedJobs.toPublic(): ClonedJobs =
    ClonedJobs(runs.toLong(), paused.toLong(), deliveries.toLong(), schedules.toLong(), skipped.toLong())

public class SparklesJobs internal constructor(private val owner: DatasetGraphSparkles) {
    public fun settings(): JsonObject = owner.operation("jobs.settings", false, args()).asObject
    public fun configure(settings: JsonObject): JsonObject =
        owner.operation("jobs.configure", true, args("settings" to settings)).asObject
    @JvmOverloads public fun submit(
        definition: String, payload: JsonValue, idempotencyKey: String,
        checkpoint: String? = null, inputs: JsonArray? = null, message: String? = null,
    ): JsonObject = owner.operation("jobs.submit", true, args(
        "definition" to definition, "payload" to payload, "idempotencyKey" to idempotencyKey,
        "checkpoint" to checkpoint, "inputs" to inputs, "message" to message,
    )).asObject
    @JvmOverloads public fun list(filter: JsonObject = JsonObject()): JsonObject =
        owner.operation("jobs.list", false, filter).asObject
    public fun get(run: String): JsonObject? =
        owner.operation("jobs.get", false, args("run" to run)).takeUnless { it.isNull }?.asObject
    public fun cancel(run: String): JsonObject = owner.operation("jobs.cancel", true, args("run" to run)).asObject
    public fun retry(run: String, idempotencyKey: String): JsonObject =
        owner.operation("jobs.retry", true, args("run" to run, "idempotencyKey" to idempotencyKey)).asObject
    /** Lease one eligible run of a `quads` definition, or return null. The result holds the bearer token. */
    @JvmOverloads public fun claim(definitions: List<String> = emptyList()): JsonObject? =
        owner.operation("jobs.claim", true, args("definitions" to strings(definitions)))
            .takeUnless { it.isNull }?.asObject
    @JvmOverloads public fun renew(
        run: String, token: String, extendMs: Long? = null, expectedVersion: Long? = null,
    ): JsonObject = owner.operation("jobs.renew", true, args(
        "run" to run, "token" to token, "extendMs" to extendMs, "expectedVersion" to expectedVersion,
    )).asObject
    /**
     * Commit a run's N-Quads lines, checkpoint and outbox deliveries. Repeating the call with
     * the same [operation] UUID returns the original receipt.
     */
    @JvmOverloads public fun publish(
        run: String, token: String, operation: String,
        insert: List<String> = emptyList(), delete: List<String> = emptyList(),
        checkpoint: String? = null, message: String? = null, deliveries: JsonArray? = null,
        expectedVersion: Long? = null,
    ): JsonObject = owner.operation("jobs.publish", true, args(
        "run" to run, "token" to token, "operation" to operation,
        "insert" to strings(insert), "delete" to strings(delete),
        "checkpoint" to checkpoint, "message" to message, "deliveries" to deliveries,
        "expectedVersion" to expectedVersion,
    )).asObject
    /** End a leased attempt with a redacted [reason]. A transient failure may be retried. */
    @JvmOverloads public fun fail(
        run: String, token: String, reason: String, transient: Boolean = false,
        retryAfterMs: Long? = null, expectedVersion: Long? = null,
    ): JsonObject = owner.operation("jobs.fail", true, args(
        "run" to run, "token" to token, "reason" to reason, "transient" to transient,
        "retryAfterMs" to retryAfterMs, "expectedVersion" to expectedVersion,
    )).asObject
    /** Resume selected runs that a restore paused, or report the recovery. */
    @JvmOverloads public fun resume(runs: List<String> = emptyList()): JsonObject =
        owner.operation("jobs.resume", true, args("runs" to strings(runs))).asObject
    /** Retry or discard a paused or dead-lettered delivery. */
    public fun resolveDelivery(id: String, discard: Boolean): JsonObject =
        owner.operation("jobs.resolveDelivery", true, args("id" to id, "discard" to discard)).asObject
    @JvmOverloads public fun deliveries(after: String? = null, limit: Int = 100): JsonArray =
        owner.operation("jobs.deliveries", false, args("after" to after, "limit" to limit)).asArray
    public fun recurring(): JsonArray = owner.operation("jobs.recurring", false, args()).asArray
    public fun putRecurring(name: String, definition: JsonObject): JsonObject =
        owner.operation("jobs.putRecurring", true, args("name" to name, "definition" to definition)).asObject
    public fun pauseRecurring(name: String, paused: Boolean): JsonObject =
        owner.operation("jobs.pauseRecurring", true, args("name" to name, "paused" to paused)).asObject
    public fun deleteRecurring(name: String) { owner.operation("jobs.deleteRecurring", true, args("name" to name)) }
}

public class SparklesGate internal constructor(private val owner: DatasetGraphSparkles) {
    public fun get(branch: String): JsonArray = owner.operation("gate.get", false, args("branch" to branch)).asArray
    public fun set(branch: String, suites: List<String>): JsonArray =
        owner.operation("gate.set", true, args("branch" to branch, "suites" to JsonArray().also { a -> suites.forEach { a.add(it) } })).asArray
    @JvmOverloads public fun runs(branch: String, after: Long? = null, limit: Int = 50): JsonObject =
        owner.operation("gate.runs", false, args("branch" to branch, "after" to after, "limit" to limit)).asObject
    public fun merge(override: JsonObject): JsonObject = owner.operation("gate.merge", true, override).asObject
}

public class SparklesViews internal constructor(private val owner: DatasetGraphSparkles) {
    public fun list(): JsonArray = owner.operation("views.list", false, args()).asArray
    public fun get(name: String): JsonObject? =
        owner.operation("views.get", false, args("name" to name)).takeUnless { it.isNull }?.asObject
    public fun put(name: String, query: String): JsonObject = put(name, args("query" to query))
    public fun put(name: String, definition: JsonObject): JsonObject =
        owner.operation("views.put", true, args("name" to name, "definition" to definition)).asObject
    public fun delete(name: String): Boolean = owner.operation("views.delete", true, args("name" to name)).asBoolean.value()
    /** Remove a view, and with [dropGraph] also the triples that a graph view wrote. */
    public fun delete(name: String, dropGraph: Boolean): Boolean =
        owner.operation("views.delete", true, args("name" to name, "dropGraph" to dropGraph)).asBoolean.value()
    /** The graphs that views write or wrote, with whether each is marked undeclassified. */
    public fun graphs(): JsonArray = owner.operation("views.graphs", false, args()).asArray
    /** Remove the mark of a graph that a view wrote without `declassify`. */
    public fun declassifyGraph(graph: String): Boolean =
        owner.operation("views.declassifyGraph", true, args("graph" to graph)).asBoolean.value()
    public fun rebuild(name: String) { owner.operation("views.rebuild", true, args("name" to name)) }
    public fun read(name: String): JsonObject = owner.operation("views.read", false, args("name" to name)).asObject
    public fun explain(query: String): JsonObject = owner.operation("views.explain", false, args("query" to query)).asObject
    @JvmOverloads public fun waitBuilt(name: String, timeoutMs: Long = 60000): JsonObject =
        owner.operation("views.waitBuilt", false, args("name" to name, "timeoutMs" to timeoutMs)).asObject
}

/** A single consumer reads events on its own thread. Closing wakes a blocked reader. */
public class LiveQuery internal constructor(
    private val handle: FfiLiveQuery,
    private val remove: (LiveQuery) -> Unit,
) : AutoCloseable {
    private val stopped = AtomicBoolean()
    public fun next(): JsonObject? {
        if (stopped.get()) return null
        // UniFFI may release the handle between the stopped check and entry.
        // Never hold a lock across nextEvent, since stop must wake a waiting reader.
        val event = try {
            ffi { handle.nextEvent() }
        } catch (e: IllegalStateException) {
            if (stopped.get()) return null
            throw e
        }
        return event?.let { document(it).asObject }
    }
    /** Deliver events on the calling thread until the query ends or another thread closes it. */
    public fun listen(listener: Consumer<JsonObject>) {
        use { while (true) listener.accept(next() ?: break) }
    }
    override fun close() {
        if (stopped.compareAndSet(false, true)) {
            try { handle.stop() } finally { handle.close(); remove(this) }
        }
    }
}
