package io.github.kclejeune.sparkles.jena.http;

import java.io.IOException;
import java.io.InputStream;
import java.io.UncheckedIOException;
import java.util.Iterator;
import java.util.List;
import java.util.NoSuchElementException;

/** A response owned by its reader. Close it when stopping before the end of the result. */
public final class HttpRows<T> implements Iterator<T>, AutoCloseable {
    private final List<String> variables;
    private final Iterator<T> rows;
    private final InputStream body;
    private final Runnable release;
    private boolean closed;

    HttpRows(List<String> variables, Iterator<T> rows, InputStream body, Runnable release) {
        this.variables = List.copyOf(variables);
        this.rows = rows;
        this.body = body;
        this.release = release;
    }

    /** SELECT projection in wire order, including columns unbound in every row. */
    public List<String> variables() { return variables; }

    static void finish(InputStream body) throws IOException {
        // A late timeout can abort the transfer even after the last complete row.
        int b;
        while ((b = body.read()) != -1) {
            if (b != ' ' && b != '\t' && b != '\r' && b != '\n') throw new IOException("unexpected trailing response");
        }
    }

    @Override public boolean hasNext() {
        if (closed) return false;
        try {
            if (rows.hasNext()) return true;
            try {
                finish(body);
            } catch (IOException e) {
                throw new UncheckedIOException(e);
            }
            close();
            return false;
        } catch (RuntimeException e) {
            failed(e);
            throw e;
        }
    }

    @Override public T next() {
        if (!hasNext()) throw new NoSuchElementException();
        try {
            return rows.next();
        } catch (RuntimeException e) {
            failed(e);
            throw e;
        }
    }

    private void failed(RuntimeException cause) {
        try { close(); } catch (RuntimeException e) { cause.addSuppressed(e); }
    }

    @Override public void close() {
        if (closed) return;
        closed = true;
        try (body) {
            release.run();
        } catch (IOException e) {
            throw new UncheckedIOException(e);
        }
    }
}
