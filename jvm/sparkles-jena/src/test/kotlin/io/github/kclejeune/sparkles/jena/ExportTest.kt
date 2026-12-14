package io.github.kclejeune.sparkles.jena

import org.apache.jena.graph.NodeFactory
import org.apache.jena.query.QueryCancelledException
import org.apache.jena.riot.Lang
import org.junit.jupiter.api.Assertions.*
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.io.TempDir
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.OutputStream
import java.nio.file.FileSystems
import java.nio.file.Files
import java.nio.file.Path
import java.util.zip.GZIPInputStream

class ExportTest {
    @Test
    fun foreignFileSystemCannotRedirectExport(@TempDir dir: Path) {
        val local = Files.writeString(dir.resolve("existing.nt"), "old")
        FileSystems.newFileSystem(dir.resolve("output.zip"), mapOf("create" to "true")).use { zip ->
            val entry = zip.getPath(local.toAbsolutePath().toString())
            SparklesDatasets.memory().use { ds ->
                assertThrows(IllegalArgumentException::class.java) { ds.dump(entry) }
            }
            assertFalse(Files.exists(entry))
            assertEquals("old", Files.readString(local))
        }
    }

    @Test
    fun streamStopsRetainCancellationTypeAndWarnAfterWriting() {
        SparklesDatasets.memory().use { ds ->
            ds.load("<urn:s> <urn:p> 1 .".byteInputStream(), Lang.TURTLE)
            for (deadline in listOf(null, 250L)) {
                SparklesOperation(deadline).use { op ->
                    val sink = object : ByteArrayOutputStream() {
                        override fun write(bytes: ByteArray) {
                            super.write(bytes)
                            if (deadline == null) op.cancel() else Thread.sleep(deadline + 10)
                        }
                    }
                    val error = assertThrows(QueryCancelledException::class.java) { ds.dump(sink, Lang.NQUADS, op) }
                    assertTrue(sink.size() > 0)
                    assertTrue(error.message.orEmpty().contains("partial output"))
                    assertTrue(error.cause is QueryCancelledException)
                }
            }
        }
    }

    @Test
    fun cancellationDuringFirstWriteWarnsAboutPartialOutput() {
        SparklesDatasets.memory().use { ds ->
            ds.load("<urn:s> <urn:p> 1 .".byteInputStream(), Lang.TURTLE)
            val cancelled = QueryCancelledException()
            val sink = object : ByteArrayOutputStream() {
                override fun write(bytes: ByteArray) {
                    super.write(bytes, 0, 1)
                    throw cancelled
                }
            }
            val error = assertThrows(QueryCancelledException::class.java) { ds.dump(sink, Lang.NQUADS) }
            assertEquals(1, sink.size())
            assertTrue(error.message.orEmpty().contains("partial output"))
            assertSame(cancelled, error.cause)
        }
    }

    @Test
    fun rdfJsonGroupsObjectsWithinSelectedGraph(@TempDir dir: Path) {
        SparklesDatasets.memory().use { ds ->
            ds.load("<urn:g> { <urn:a> <urn:p> 1, 2 ; <urn:q> 3 . } <urn:b> <urn:p> 4 .".byteInputStream(), Lang.TRIG)
            val path = dir.resolve("rows.rj")
            ds.dump(path, fromGraph = NodeFactory.createURI("urn:g"))
            val json = org.apache.jena.atlas.json.JSON.parse(Files.readString(path))
            assertEquals(2, json.getObj("urn:a").get("urn:p").asArray.size)
            assertEquals(1, json.getObj("urn:a").get("urn:q").asArray.size)
            assertFalse(json.hasKey("urn:b"))
        }
    }

    @Test
    fun stagedDumpUsesPinnedSnapshotAndIndependentOptions(@TempDir dir: Path) {
        SparklesDatasets.memory().use { ds ->
            ds.load("<urn:g> { <urn:s> <urn:p> 1 . }".byteInputStream(), Lang.TRIG)
            val path = Files.writeString(dir.resolve("data.nq.gz"), "old")
            SparklesOperation().use { op ->
                op.cancel()
                assertThrows(RuntimeException::class.java) { ds.dump(path, null, null, null, op) }
            }
            assertThrows(RuntimeException::class.java) { ds.dump(path, compression = "bad") }
            assertEquals("old", Files.readString(path))
            assertEquals(1L, Files.list(dir).use { it.count() })
            ds.at(ds.headCommit().seq).use { view ->
                ds.load("<urn:later> <urn:p> 2 .".byteInputStream(), Lang.TURTLE)
                view.dump(path, Lang.NTRIPLES, NodeFactory.createURI("urn:g"))
                val text = GZIPInputStream(Files.newInputStream(path)).bufferedReader().use { it.readText() }
                assertTrue(text.contains("<urn:s>"))
                assertFalse(text.contains("<urn:g>"))
                view.dump(path, compression = "none")
                assertTrue(Files.readString(path).contains("<urn:g>"))
                assertFalse(Files.readString(path).contains("<urn:later>"))
            }
            val stream = object : OutputStream() {
                var writes = 0
                var closed = false
                override fun write(b: Int) { if (++writes > 1) throw IOException("full") }
                override fun close() { closed = true }
            }
            val error = assertThrows(IOException::class.java) { ds.dump(stream, Lang.NQUADS) }
            assertTrue(error.message!!.contains("partial output"))
            assertFalse(stream.closed)
        }
    }
}
