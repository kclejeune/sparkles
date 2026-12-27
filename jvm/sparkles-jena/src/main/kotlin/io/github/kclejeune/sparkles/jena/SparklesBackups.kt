package io.github.kclejeune.sparkles.jena

import io.github.kclejeune.sparkles.jena.internal.ffi
import io.github.kclejeune.sparkles.jena.internal.ffi.FfiBackupRepository

public data class BackupInfo(public val name: String, public val repository: String, public val datasetId: String, public val commit: Long, public val quads: Long, public val logicalBytes: Long, public val addedBytes: Long, public val note: String?)
private fun io.github.kclejeune.sparkles.jena.internal.ffi.BackupInfo.toInfo(): BackupInfo = BackupInfo(name, repository, datasetId, commit.toLong(), quads.toLong(), logicalBytes.toLong(), addedBytes.toLong(), note)
public class SparklesBackupRepository internal constructor(internal val native: FfiBackupRepository) : AutoCloseable {
    public companion object {
        @JvmStatic @JvmOverloads public fun open(url: String, initialize: Boolean = false): SparklesBackupRepository { io.github.kclejeune.sparkles.jena.internal.NativeLoader.load(); return SparklesBackupRepository(ffi { FfiBackupRepository.open(url, initialize) }) }
    }
    public fun list(): List<BackupInfo> = ffi { native.list() }.map { it.toInfo() }
    public fun test(): RepositoryTest = ffi { native.test() }.let { RepositoryTest(it.ok, it.conditionalWrites) }
    @JvmOverloads public fun verify(names: List<String> = emptyList(), level: VerifyLevel = VerifyLevel.EXISTS): VerifyReport = SparklesOperation().use { verify(names, level, it) }
    public fun verify(names: List<String>, level: VerifyLevel, operation: SparklesOperation): VerifyReport = ffi { native.verify(names, level.name.lowercase(), operation.native) }.toReport()
    @JvmOverloads public fun gc(dryRun: Boolean = true, graceSeconds: Long = 86400): GcReport = SparklesOperation().use { gc(dryRun, graceSeconds, it) }
    public fun gc(dryRun: Boolean, graceSeconds: Long, operation: SparklesOperation): GcReport {
        require(graceSeconds >= 0)
        return ffi { native.gc(dryRun, graceSeconds.toULong(), operation.native) }.let { GcReport(it.dryRun, it.candidates.toLong(), it.deleted.toLong(), it.deletedBytes.toLong(), it.keptYoung.toLong(), it.storedBytesAfter.toLong(), it.millis.toLong()) }
    }
    public fun locks(): List<RepositoryLock> = ffi { native.locks() }.map { RepositoryLock(it.id, it.kind, it.operation, it.host, it.pid.toLong(), it.created, it.stale) }
    public fun breakLock(id: String): Boolean = ffi { native.breakLock(id) }
    override fun close(): Unit = native.close()
}
public class SparklesBackups internal constructor(private val owner: DatasetGraphSparkles, private val repository: SparklesBackupRepository) {
    public fun get(name: String): BackupInfo? { owner.checkOpen(); return ffi { owner.handle.ffi.backupsGet(repository.native, name) }?.toInfo() }
    @JvmOverloads public fun verify(name: String, level: VerifyLevel = VerifyLevel.EXISTS): VerifyReport = SparklesOperation().use { verify(name, level, it) }
    public fun verify(name: String, level: VerifyLevel, operation: SparklesOperation): VerifyReport { owner.checkCapture("backups.verify"); return ffi { owner.handle.ffi.backupsVerify(repository.native, name, level.name.lowercase(), operation.native) }.toReport() }
    public fun list(): List<BackupInfo> { owner.checkOpen(); return ffi { owner.handle.ffi.backupsList(repository.native) }.map { it.toInfo() } }
    @JvmOverloads public fun create(name: String, note: String? = null): BackupInfo = SparklesOperation().use { create(name, note, it) }
    public fun create(name: String, note: String?, operation: SparklesOperation): BackupInfo { owner.checkCapture("backups.create"); return ffi { owner.handle.ffi.backupsCreate(repository.native, name, note, operation.native) }.toInfo() }
    public fun delete(name: String): Boolean { owner.checkOpen(); return ffi { owner.handle.ffi.backupsDelete(repository.native, name) } }
}
public enum class VerifyLevel { EXISTS, DATA, RESTORE }
public data class BackupVerification(public val name: String, public val status: String, public val missing: List<String>, public val corrupt: List<String>)
public data class VerifyReport(public val level: VerifyLevel, public val status: String, public val backups: List<BackupVerification>, public val millis: Long)
private fun io.github.kclejeune.sparkles.jena.internal.ffi.VerifyInfo.toReport(): VerifyReport = VerifyReport(VerifyLevel.valueOf(level.uppercase()), status, backups.map { BackupVerification(it.name, it.status, it.missing, it.corrupt) }, millis.toLong())
public data class RepositoryTest(public val ok: Boolean, public val conditionalWrites: Boolean)
public data class GcReport(public val dryRun: Boolean, public val candidates: Long, public val deleted: Long, public val deletedBytes: Long, public val keptYoung: Long, public val storedBytesAfter: Long, public val millis: Long)
public data class RepositoryLock(public val id: String, public val kind: String, public val operation: String, public val host: String, public val pid: Long, public val created: String, public val stale: Boolean)
