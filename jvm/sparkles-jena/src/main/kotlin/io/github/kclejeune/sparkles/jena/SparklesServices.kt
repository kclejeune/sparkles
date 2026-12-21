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
