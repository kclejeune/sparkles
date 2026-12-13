package io.github.kclejeune.sparkles.jena

import org.apache.jena.atlas.json.JsonObject

/** AUTO chooses between materialized and derived answers for a query. */
public enum class InferenceMode { OFF, MATERIALIZED, DEMAND, AUTO }

/** AUTO selects the rule profile for a snapshot, independently of the query mode. */
public enum class InferenceProfile {
    AUTO, RDFS, RDFS_SIMPLE, OWL_RL, OWL_QL, RULES;

    internal val wire: String get() = name.lowercase().replace('_', '-')
}

public enum class StalePolicy { DERIVE, ALLOW }

/** Dataset policy. Input graph selection uses the HTTP reasoning inputs document. */
public data class InferencePolicy @JvmOverloads public constructor(
    public val defaultMode: InferenceMode? = null,
    public val profile: InferenceProfile? = null,
    public val maxDerived: Long? = null,
    public val maxMillis: Long? = null,
    public val maxUnion: Long? = null,
    public val stale: StalePolicy? = null,
    public val rules: String? = null,
    public val inputs: JsonObject? = null,
) {
    internal companion object {
        fun from(j: JsonObject): InferencePolicy {
            fun string(key: String) = j.get(key)?.asString?.value()
            val budget = j.get("budget")?.asObject
            fun limit(key: String) = budget?.get(key)?.asNumber?.value()?.toLong()
            val profile = string("profile") ?: string("requestedProfile")
            return InferencePolicy(
                defaultMode = string("default")?.let {
                    if (it == "false") InferenceMode.OFF else InferenceMode.valueOf(it.uppercase())
                },
                profile = profile?.let { InferenceProfile.valueOf(it.uppercase().replace('-', '_')) },
                maxDerived = limit("maxDerived"),
                maxMillis = limit("maxMillis"),
                maxUnion = limit("maxUnion"),
                stale = string("stale")?.let { StalePolicy.valueOf(it.uppercase()) },
                rules = string("rules"),
                inputs = j.get("inputs")?.asObject,
            )
        }
    }

    internal fun bytes(): ByteArray = JsonObject().also { j ->
        defaultMode?.let { j.put("default", if (it == InferenceMode.OFF) "false" else it.name.lowercase()) }
        profile?.let { j.put("profile", it.wire) }
        rules?.let { j.put("rules", it) }
        inputs?.let { j.put("inputs", it) }
        stale?.let { j.put("stale", it.name.lowercase()) }
        val budget = JsonObject()
        maxDerived?.let { budget.put("maxDerived", it) }
        maxMillis?.let { budget.put("maxMillis", it) }
        maxUnion?.let { budget.put("maxUnion", it) }
        if (!budget.isEmpty) j.put("budget", budget)
    }.bytes()
}

/** Omitted fields inherit the current dataset policy, including on pinned reads. */
public data class InferenceOverrides @JvmOverloads public constructor(
    public val mode: InferenceMode? = null,
    public val profile: InferenceProfile? = null,
    public val maxDerived: Long? = null,
) {
    internal fun bytes(): ByteArray = JsonObject().also { j ->
        mode?.let { j.put("mode", it.name.lowercase()) }
        profile?.let { j.put("profile", it.wire) }
        maxDerived?.let { j.put("maxDerived", it) }
    }.bytes()
}

public data class EffectiveInference(
    public val mode: InferenceMode,
    public val profile: String?,
    public val maxDerived: Long?,
    public val maxMillis: Long?,
    public val maxUnion: Long?,
    public val stale: StalePolicy?,
    public val rdfsOnRead: Boolean,
    public val materialized: Boolean,
) {
    internal companion object {
        fun from(j: JsonObject): EffectiveInference = EffectiveInference(
            InferenceMode.valueOf(j.getString("mode").uppercase()),
            if (j.get("profile").isNull) null else j.getString("profile"),
            if (j.get("maxDerived").isNull) null else j.getNumber("maxDerived").toLong(),
            if (j.get("maxMillis").isNull) null else j.getNumber("maxMillis").toLong(),
            if (j.get("maxUnion").isNull) null else j.getNumber("maxUnion").toLong(),
            if (j.get("stale").isNull) null else StalePolicy.valueOf(j.getString("stale").uppercase()),
            j.getBoolean("rdfsOnRead"),
            j.getBoolean("materialized"),
        )
    }
}
