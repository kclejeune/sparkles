package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.internal.ffi
import java.time.Instant

public data class NamedSnapshot(
    public val name: String, public val commit: Long, public val createdAt: Instant,
    public val note: String?, public val expiresAt: Instant?, public val reconstructable: Boolean, public val warm: Boolean,
)

private fun io.github.kclejeune.sparkles.jena.internal.ffi.SnapshotInfo.toSnapshot(): NamedSnapshot =
    NamedSnapshot(name, seq.toLong(), Instant.ofEpochMilli(createdMs), note, expiresMs?.let(Instant::ofEpochMilli), reconstructable, warm)

/** Named snapshot handles retain their owner and reject use after it closes. */
public class SparklesSnapshots internal constructor(private val owner: DatasetGraphSparkles) {
    public fun list(): List<NamedSnapshot> { owner.checkOpen(); return ffi { owner.handle.ffi.snapshotsList() }.map { it.toSnapshot() } }
    public fun get(name: String): NamedSnapshot? { owner.checkOpen(); return ffi { owner.handle.ffi.snapshotsGet(name) }?.toSnapshot() }
    @JvmOverloads
    public fun create(name: String, at: String = "head", note: String? = null, expiresAt: Instant? = null, warm: Boolean = false): NamedSnapshot {
        owner.checkNoTxn("snapshots.create")
        return ffi { owner.handle.ffi.snapshotsCreate(name, at, note, expiresAt?.toEpochMilli(), warm) }.toSnapshot()
    }
    public fun delete(name: String): Boolean { owner.checkNoTxn("snapshots.delete"); return ffi { owner.handle.ffi.snapshotsDelete(name) } }
}
