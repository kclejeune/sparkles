package io.github.kclejeune.sparkles.jena

import org.apache.jena.graph.NodeFactory
import org.apache.jena.query.QueryCancelledException
import org.apache.jena.query.TxnType
import org.apache.jena.riot.Lang
import org.apache.jena.sparql.JenaTransactionException
import org.apache.jena.sparql.core.Quad
import org.junit.jupiter.api.Assertions.*
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.Timeout
import java.io.ByteArrayInputStream
import java.io.IOException
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit

@Timeout(30)
class LoadBoundariesTest {
    private val data = (1..6000).joinToString("\n") { "<urn:s$it> <urn:p> <urn:o> ." }.toByteArray()

    private class Producer(data: ByteArray, val step: (Int) -> Unit) : ByteArrayInputStream(data) {
        var closed = false
        var largest = 0
        val stagingBuffers = mutableSetOf<ByteArray>()
        override fun readAllBytes(): ByteArray = error("unbounded read")
        override fun read(b: ByteArray, off: Int, len: Int): Int {
            if (pos >= 65536) stagingBuffers.add(b)
            step(pos)
            largest = maxOf(largest, len)
            return super.read(b, off, len)
        }
        override fun close() { closed = true }
    }

    @Test fun closing_owner_during_finish_publishes_all_batches_or_none() {
        val graph = Quad.defaultGraphIRI
        val p = NodeFactory.createURI("urn:p")
        val first = Quad.create(graph, NodeFactory.createURI("urn:first"), p,
            NodeFactory.createLiteralString("x".repeat(1 shl 20)))
        val tail = Quad.create(graph, NodeFactory.createURI("urn:last"), p, NodeFactory.createURI("urn:o"))
        repeat(6) {
            SparklesDatasets.memory().use { ds ->
                ds.branch("main").use { observer ->
                    val sink = ds.bulkSink()
                    sink.start()
                    sink.quad(first) // Forces a flush before the final pending quad.
                    sink.quad(tail)
                    val start = java.util.concurrent.CyclicBarrier(2)
                    val closer = CompletableFuture.runAsync {
                        start.await(5, TimeUnit.SECONDS)
                        ds.close()
                    }
                    start.await(5, TimeUnit.SECONDS)
                    val result = runCatching { sink.finish() }
                    closer.get(5, TimeUnit.SECONDS)
                    val committed = sink.receipt() != null
                    assertEquals(committed, result.isSuccess)
                    assertEquals(if (committed) 2L else 0L, observer.headCommit().quads)
                    assertEquals(committed, observer.contains(tail))
                    observer.begin(TxnType.WRITE)
                    observer.abort()
                }
            }
        }
    }

    @Test fun staged_load_does_not_occupy_writer_during_input_and_respects_exact_limit() {
        SparklesDatasets.memory().use { ds ->
            var wrote = false
            val input = Producer(data) { pos ->
                if (!wrote && pos >= 65536) {
                    wrote = true
                    CompletableFuture.runAsync {
                        ds.load("<urn:other> <urn:p> <urn:o> .".byteInputStream(), Lang.NTRIPLES)
                    }.get(5, TimeUnit.SECONDS)
                }
            }
            val receipt = SparklesOperation().use { ds.load(input, Lang.NTRIPLES, null, it, data.size.toLong()) }
            assertTrue(wrote)
            assertFalse(input.closed)
            assertTrue(input.largest <= 65536)
            assertEquals(1, input.stagingBuffers.size, "one transfer buffer for all staged reads")
            assertEquals(6000L, receipt.commit.inserted)
            assertEquals(6001L, receipt.commit.quads)
            assertEquals(receipt, ds.lastReceipt())
        }
    }

    @Test fun cancellation_interruption_and_producer_errors_preserve_head_and_release_the_writer() {
        SparklesDatasets.memory().use { ds ->
            val before = ds.headCommit()
            SparklesOperation().use { op ->
                val source = Producer(data) { if (it >= 65536) op.cancel() }
                assertThrows(QueryCancelledException::class.java) { ds.load(source, Lang.NTRIPLES, null, op) }
                assertFalse(source.closed)
            }
            val failure = IOException("broken input")
            val broken = Producer(data) { if (it >= 65536) throw failure }
            assertSame(failure, assertThrows(IOException::class.java) { ds.load(broken, Lang.NTRIPLES) })
            assertFalse(broken.closed)
            val interrupted = Producer(data) { if (it >= 65536) Thread.currentThread().interrupt() }
            try {
                assertThrows(QueryCancelledException::class.java) { ds.load(interrupted, Lang.NTRIPLES) }
                assertTrue(Thread.currentThread().isInterrupted)
            } finally {
                Thread.interrupted()
            }
            SparklesOperation().use { op ->
                val e = assertThrows(SparklesBudgetExceededException::class.java) {
                    ds.load(data.inputStream(), Lang.NTRIPLES, null, op, 70000)
                }
                assertEquals("input-bytes", e.budget)
                assertEquals(70001L, e.requested)
            }
            assertEquals(before, ds.headCommit())
            assertNull(ds.lastReceipt())
            ds.begin(TxnType.WRITE)
            ds.abort()
        }
    }

    @Test fun transactional_load_exposes_pending_rows_and_aborts_a_failed_prefix() {
        SparklesDatasets.memory().use { ds ->
            SparklesOperation().use { op ->
                val input = Producer(data) {}
                ds.begin(TxnType.READ)
                assertThrows(JenaTransactionException::class.java) {
                    ds.loadIntoTransaction(input, Lang.NTRIPLES, null, op, Long.MAX_VALUE)
                }
                assertEquals(data.size, input.available())
                ds.end()
                ds.begin(TxnType.WRITE)
                val report = ds.loadIntoTransaction(input, Lang.NTRIPLES, null, op, data.size.toLong())
                assertEquals(TransactionLoadReport(data.size.toLong(), 6000), report)
                assertFalse(input.closed)
                val q = Quad.create(Quad.defaultGraphIRI, NodeFactory.createURI("urn:s1"),
                    NodeFactory.createURI("urn:p"), NodeFactory.createURI("urn:o"))
                assertArrayEquals(booleanArrayOf(true), ds.containsAll(listOf(q)))
                ds.abort()
                assertFalse(ds.contains(q))
                ds.begin(TxnType.WRITE)
                val broken = Producer(data) { if (it > 140000) throw IOException("failed after flush") }
                assertThrows(Exception::class.java) {
                    ds.loadIntoTransaction(broken, Lang.NTRIPLES, null, op, Long.MAX_VALUE)
                }
                assertFalse(ds.isInTransaction)
                assertTrue(ds.isEmpty)
                ds.begin(TxnType.WRITE)
                ds.loadIntoTransaction(data.inputStream(), Lang.NTRIPLES, null, op, Long.MAX_VALUE)
                ds.commit()
                assertTrue(ds.contains(q))
            }
        }
    }

    @Test fun reentrant_commit_cannot_publish_a_partially_flushed_load() {
        SparklesDatasets.memory().use { ds ->
            ds.begin(TxnType.WRITE)
            val input = Producer(data) { if (it > 140000) ds.commit() }
            SparklesOperation().use { op ->
                assertThrows(JenaTransactionException::class.java) {
                    ds.loadIntoTransaction(input, Lang.NTRIPLES, null, op, Long.MAX_VALUE)
                }
            }
            assertFalse(ds.isInTransaction)
            assertTrue(ds.isEmpty)
        }
    }

    @Test fun a_reentrant_producer_cannot_redirect_a_load_into_a_new_transaction() {
        SparklesDatasets.memory().use { ds ->
            val input = Producer(data) { if (it >= 65536) ds.begin(TxnType.WRITE) }
            assertThrows(JenaTransactionException::class.java) { ds.load(input, Lang.NTRIPLES) }
            assertTrue(ds.isInTransaction)
            ds.abort()
            assertTrue(ds.isEmpty)
        }
    }
}
