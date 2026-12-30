package io.github.kclejeune.sparkles.jena

import org.apache.jena.atlas.json.JSON
import org.junit.jupiter.api.Assertions.*
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.io.TempDir
import java.nio.file.Path
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.CyclicBarrier
import java.util.concurrent.TimeUnit

class ServicesTest {
    @Test fun viewsAndLiveQueries() {
        SparklesDatasets.memory().use { ds ->
            val query = "SELECT ?s WHERE { ?s <urn:p> ?o }"
            val views = ds.views()
            views.put("people", query)
            views.waitBuilt("people", 5000)
            assertEquals(1, views.list().size)
            assertEquals(0, views.read("people").get("rows").asArray.size)
            assertTrue(views.delete("people"))
            assertNull(views.get("people"))
            ds.live(query).use { live ->
                assertEquals("snapshot", live.next()!!.getString("event"))
                live.close()
                assertNull(live.next())
            }
        }
    }

    @Test fun concurrentCloseEndsLiveReads() {
        SparklesDatasets.memory().use { ds ->
            repeat(32) {
                ds.live("SELECT ?s WHERE { ?s <urn:p> ?o }").use { live ->
                    assertNotNull(live.next())
                    val ready = CyclicBarrier(2)
                    val reader = CompletableFuture.supplyAsync {
                        ready.await(5, TimeUnit.SECONDS)
                        live.next()
                    }
                    ready.await(5, TimeUnit.SECONDS)
                    live.close()
                    assertNull(reader.get(5, TimeUnit.SECONDS))
                }
            }
        }
    }

    @Test fun storedListParametersPreserveDuplicates() {
        SparklesDatasets.memory().use { ds ->
            val queries = ds.queries()
            val params = JSON.parse("""{"s":{"type":"iri","list":true}}""")
            queries.put("subjects", SavedQueryDefinition("SELECT ?s WHERE {} ORDER BY ?s", parameters = params))
            queries.run("subjects", JSON.parse("""{"s":["urn:b","urn:a","urn:b"]}""")).use { execution ->
                val rows = execution.select()
                val values = mutableListOf<String>()
                while (rows.hasNext()) values.add(rows.next().get("s").uri)
                assertEquals(listOf("urn:a", "urn:b", "urn:b"), values)
            }
        }
    }

    /** A dataset with a queued run, a leased one and a cancelled one. */
    private fun seedJobs(ds: DatasetGraphSparkles): List<String> {
        val jobs = ds.jobs()
        jobs.configure(JSON.parse("""{"format":1,"profile":1,"enabled":true,
            "definitions":{"collect":{"kind":"quads","graphs":["urn:g"],"concurrency":4}}}"""))
        val runs = listOf("leased", "queued", "cancelled").map {
            jobs.submit("collect", JSON.parse("""{"key":"$it"}"""), it).getString("run")
        }
        assertEquals(runs[0], jobs.claim()!!.getString("run"))
        jobs.cancel(runs[2])
        return runs
    }

    private fun states(ds: DatasetGraphSparkles): Map<String, String> =
        ds.jobs().list().get("runs").asArray.associate {
            it.asObject.getString("id") to it.asObject.getString("state")
        }

    private fun assertCopied(ds: DatasetGraphSparkles, runs: List<String>) {
        val copied = states(ds)
        assertEquals(listOf("cancelled", "paused", "paused"), copied.values.sorted())
        assertTrue(copied.keys.none { it in runs })
        // Unfinished work waits for an administrator.
        assertNull(ds.jobs().claim())
        val queued = ds.jobs().submit("collect", JSON.parse("""{"key":"queued"}"""), "queued").getString("run")
        ds.jobs().resume(listOf(queued))
        assertEquals(queued, ds.jobs().claim()!!.getString("run"))
    }

    @Test fun clonesStartWithoutJobRecordsByDefault(@TempDir tempDir: Path) {
        val dir = tempDir.toRealPath()
        SparklesDatasets.open(dir.resolve("source")).use { ds ->
            seedJobs(ds)
            ds.cloneTo(dir.resolve("plain"))
            assertNull(ds.cloneTo(dir.resolve("explicit"), false))
            for (name in listOf("plain", "explicit")) SparklesDatasets.open(dir.resolve(name)).use { clone ->
                assertTrue(states(clone).isEmpty())
                assertNull(clone.clonedJobs)
            }
            for (clone in listOf(ds.cloneToMemory(), ds.cloneToMemory(false))) clone.use {
                assertTrue(states(it).isEmpty())
                assertNull(it.clonedJobs)
            }
        }
    }

    @Test fun clonesCopyJobRecordsPausedAndCountThem(@TempDir tempDir: Path) {
        val dir = tempDir.toRealPath()
        val counts = ClonedJobs(runs = 3, paused = 2, deliveries = 0, schedules = 0, skipped = 0)
        SparklesDatasets.open(dir.resolve("source")).use { ds ->
            val runs = seedJobs(ds)
            assertEquals(counts, ds.cloneTo(dir.resolve("clone"), true))
            SparklesDatasets.open(dir.resolve("clone")).use { assertCopied(it, runs) }
            ds.cloneToMemory(true).use { clone ->
                assertEquals(counts, clone.clonedJobs)
                assertCopied(clone, runs)
            }
            // The source keeps its own work and lease.
            assertEquals(listOf("leased", "queued", "cancelled"), runs.map { states(ds)[it] })
            ds.branches().create("topic")
            ds.branch("topic").use { branch ->
                assertThrows(SparklesInvalidException::class.java) { branch.cloneToMemory(true) }
                assertThrows(SparklesInvalidException::class.java) { branch.cloneTo(dir.resolve("refused"), true) }
            }
            assertFalse(java.nio.file.Files.exists(dir.resolve("refused")))
        }
    }

    @Test fun catalogClonesCopyJobRecordsOnRequest(@TempDir tempDir: Path) {
        val dir = tempDir.toRealPath()
        SparklesCatalog.open(dir).use { catalog ->
            val runs = seedJobs(catalog.create("source"))
            val plain = catalog.cloneDataset("source", "plain")
            assertNull(plain.clonedJobs)
            assertTrue(states(plain).isEmpty())
            for ((name, memory) in listOf("disk" to false, "memory" to true)) {
                val clone = catalog.cloneDataset("source", name, memory, true)
                assertEquals(ClonedJobs(3, 2, 0, 0, 0), clone.clonedJobs)
                assertCopied(clone, runs)
                assertNull(catalog.get(name)!!.clonedJobs)
            }
        }
    }

    @Test fun jobWorkersLeasePublishFailAndResolve(@TempDir dir: Path) {
        SparklesDatasets.open(dir.resolve("jobs")).use { ds ->
            val jobs = ds.jobs()
            jobs.configure(JSON.parse("""{"format":1,"profile":2,"enabled":true,
                "definitions":{"collect":{"kind":"quads","graphs":["urn:g"],"concurrency":4}},
                "destinations":{"sink":{"channel":"webhook","definitions":["collect"],
                    "recipient":"urn:x-sparkles:principal:recipient"}}}"""))
            fun refused(code: String, call: () -> Unit) {
                val e = assertThrows(SparklesTransactionException::class.java) { call() }
                assertEquals(code, e.code)
            }
            assertNull(jobs.claim())
            val run = jobs.submit("collect", JSON.parse("""{"page":1}"""), "one").getString("run")
            val lease = jobs.claim(listOf("collect"))!!
            assertEquals(run, lease.getString("run"))
            assertEquals(1, lease.getObj("payload").getNumber("page").toInt())
            val token = lease.getString("token")
            val version = lease.getNumber("version").toLong()
            val renewed = jobs.renew(run, token, extendMs = 5000, expectedVersion = version)
            assertEquals(version + 1, renewed.getNumber("version").toLong())
            refused("precondition-failed") { jobs.renew(run, token, expectedVersion = version) }
            refused("lease-lost") { jobs.renew(run, "wrong") }

            val operation = UUID.randomUUID().toString()
            val insert = listOf("<urn:s> <urn:p> \"v\" <urn:g> .")
            val deliveries = JSON.parseAny("""[{"destination":"sink","eventType":"collector.changed",
                "schemaVersion":1,"payload":{"page":1}}]""").asArray
            assertThrows(SparklesInvalidException::class.java) {
                jobs.publish(run, token, operation, insert = listOf("not a quad"))
            }
            val receipt = jobs.publish(
                run, token, operation, insert, checkpoint = "page=2", deliveries = deliveries)
            assertFalse(receipt.getBoolean("replayed"))
            val again = jobs.publish(
                run, token, operation, insert, checkpoint = "page=2", deliveries = deliveries)
            assertTrue(again.getBoolean("replayed"))
            refused("publication-conflict") { jobs.publish(run, token, operation) }
            assertEquals("page=2", jobs.get(run)!!.getString("checkpoint"))
            val delivery = jobs.deliveries().get(0).asObject.getString("id")
            refused("conflict") { jobs.resolveDelivery(delivery, discard = true) }

            jobs.submit("collect", JSON.parse("{}"), "two")
            val second = jobs.claim()!!
            val failed = jobs.fail(
                second.getString("run"), second.getString("token"), "source unavailable",
                transient = true, retryAfterMs = 60_000)
            assertEquals("retry-wait", failed.getString("state"))
            refused("lease-lost") {
                jobs.fail(second.getString("run"), second.getString("token"), "again")
            }
            assertTrue(jobs.resume().get("recovery").isNull)
            refused("conflict") { jobs.resume(listOf(second.getString("run"))) }
        }
    }

    @Test fun jobsGateAndStoredUpdates(@TempDir dir: Path) {
        SparklesDatasets.open(dir.resolve("jobs")).use { ds ->
            val jobs = ds.jobs()
            jobs.configure(JSON.parse("""{"format":1,"profile":1,"enabled":true,"definitions":{"collect":{"kind":"quads","graphs":["urn:g"]}}}"""))
            val run = jobs.submit("collect", JSON.parse("""{"secret":1}"""), "key").getString("run")
            assertEquals(1, jobs.list().get("runs").asArray.size)
            assertFalse(jobs.get(run)!!.hasKey("payload"))
            jobs.cancel(run)
            assertEquals(0, jobs.deliveries().size)
            assertEquals(0, ds.gate().set("main", emptyList()).size)
            assertEquals(0, ds.gate().runs("main").get("runs").asArray.size)
            ds.queries().put("add", JSON.parse("""{"kind":"update","query":"INSERT DATA { <urn:a> <urn:p> 1 }"}"""))
            assertEquals(1, ds.queries().update("add").getNumber("inserted").toInt())
        }
    }
}
