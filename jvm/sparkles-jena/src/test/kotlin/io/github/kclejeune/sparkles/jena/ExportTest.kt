package io.github.kclejeune.sparkles.jena

import org.apache.jena.graph.NodeFactory
import org.apache.jena.riot.Lang
import org.junit.jupiter.api.Assertions.*
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.io.TempDir
import java.io.IOException
import java.io.OutputStream
import java.nio.file.Files
import java.nio.file.Path
import java.util.zip.GZIPInputStream

class ExportTest {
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
