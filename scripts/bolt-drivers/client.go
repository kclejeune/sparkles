// The checks of client.py with the official Go driver.
// Usage: client URI VERSION
package main

import (
	"context"
	"errors"
	"fmt"
	"os"
	"reflect"
	"strings"
	"time"

	"github.com/neo4j/neo4j-go-driver/v5/neo4j"
	"github.com/neo4j/neo4j-go-driver/v5/neo4j/dbtype"
)

const total = "UNWIND range(1, 5000) AS x RETURN x"

var ctx = context.Background()

func check(ok bool, format string, args ...any) {
	if !ok {
		panic(fmt.Sprintf(format, args...))
	}
}

func must[T any](v T, err error) T {
	check(err == nil, "%v", err)
	return v
}

func fails(code string, err error) {
	var e *neo4j.Neo4jError
	check(errors.As(err, &e) && strings.HasSuffix(e.Code, "."+code), "%v, not %s", err, code)
}

// run reads a query to its end.
func run(s neo4j.SessionWithContext, query string, params map[string]any) ([]*neo4j.Record, neo4j.ResultSummary, error) {
	r, err := s.Run(ctx, query, params)
	if err != nil {
		return nil, nil, err
	}
	records, err := r.Collect(ctx)
	if err != nil {
		return nil, nil, err
	}
	summary, err := r.Consume(ctx)
	return records, summary, err
}

func main() {
	uri, version := os.Args[1], os.Args[2]
	driver := must(neo4j.NewDriverWithContext(uri, neo4j.BasicAuth("reader", "reader-pw", "")))
	defer driver.Close(ctx)
	info := must(driver.GetServerInfo(ctx))
	got := info.ProtocolVersion()
	check(fmt.Sprintf("%d.%d", got.Major, got.Minor) == version, "Bolt %v, not %s", got, version)
	eager := must(neo4j.ExecuteQuery(ctx, driver, "MATCH (p:Person) WHERE p.age > $min RETURN p",
		map[string]any{"min": 35}, neo4j.EagerResultTransformer))
	check(len(eager.Records) == 1, "%d rows", len(eager.Records))
	node := eager.Records[0].Values[0].(neo4j.Node)
	check(node.ElementId == "http://example.org/bob" && reflect.DeepEqual(node.Labels, []string{"Person"}), "%v", node)
	props := map[string]any{"name": []any{"Bob", "Robert"}, "age": int64(41)}
	check(reflect.DeepEqual(node.Props, props), "%v", node.Props)
	check(eager.Summary.Database().Name() == "t", "%v", eager.Summary.Database())

	session := driver.NewSession(ctx, neo4j.SessionConfig{})
	day := time.Date(1969, 12, 31, 0, 0, 0, 0, time.UTC)
	values := []any{
		nil, true, int64(1<<63 - 1), int64(-1 << 63), 1.5, "text \U0001F600", []any{int64(1), "x", nil},
		map[string]any{"a": map[string]any{"b": []any{2.5}}},
		dbtype.Duration{Months: 14, Days: 3, Seconds: 5, Nanos: 7},
	}
	records, _, err := run(session, "RETURN $v AS v", map[string]any{"v": values})
	check(err == nil && reflect.DeepEqual(records[0].Values[0], values), "%v %v", err, records)
	times := []any{
		dbtype.Date(day), time.Date(2024, 2, 29, 12, 0, 0, 5, time.FixedZone("Offset", -14*3600)),
		dbtype.LocalDateTime(time.Date(2024, 2, 29, 12, 0, 0, 5, time.Local)),
	}
	for _, v := range times {
		records, _, err := run(session, "RETURN $v AS v, toString($v) AS s", map[string]any{"v": v})
		check(err == nil, "%v", err)
		var want, back time.Time
		switch v := v.(type) {
		case time.Time:
			want, back = v, records[0].Values[0].(time.Time)
		case dbtype.Date:
			want, back = v.Time(), records[0].Values[0].(dbtype.Date).Time()
		case dbtype.LocalDateTime:
			want, back = v.Time(), records[0].Values[0].(dbtype.LocalDateTime).Time()
		}
		check(want.Equal(back), "%v, not %v", back, want)
	}
	refused := []any{
		[]byte{1}, dbtype.Duration{Months: 1, Days: -1}, dbtype.Point2D{X: 1, Y: 2, SpatialRefId: 4326},
		dbtype.Time(time.Date(0, 1, 1, 1, 0, 0, 0, time.FixedZone("Offset", 14*3600+60))),
	}
	for _, v := range refused {
		_, _, err := run(session, "RETURN $v AS v", map[string]any{"v": v})
		fails("TypeError", err)
	}
	records, _, err = run(session, "MATCH p = (:Person {name: 'Carol'})-[:WORKS_FOR]->(c) RETURN p", nil)
	check(err == nil && len(records) == 2, "%v", err)
	ids := map[string]bool{}
	for _, r := range records {
		ids[r.Values[0].(neo4j.Path).Relationships[0].ElementId] = true
	}
	check(len(ids) == 2, "%v", ids)
	_, _, err = run(session, "CREATE (n)", nil)
	fails("UnsupportedOperationError", err)
	_, _, err = run(session, "MATCH (", nil)
	fails("SyntaxError", err)
	_, summary, err := run(session, "MATCH (n:Nope) RETURN n", nil)
	check(err == nil && len(summary.Notifications()) == 1, "%v", err)
	_, summary, err = run(session, "EXPLAIN MATCH (p:Person) RETURN p", nil)
	check(err == nil && summary.Plan().Operator() != "", "%v", err)
	session.Close(ctx)

	session = driver.NewSession(ctx, neo4j.SessionConfig{
		AccessMode: neo4j.AccessModeRead, DatabaseName: "t", FetchSize: 7,
	})
	records, _, err = run(session, total, nil)
	check(err == nil && len(records) == 5000 && records[4999].Values[0] == int64(5000), "%v", err)
	_, _, err = run(session, "CREATE (n)", nil)
	fails("AccessMode", err)
	count := must(session.ExecuteRead(ctx, func(tx neo4j.ManagedTransaction) (any, error) {
		r, err := tx.Run(ctx, "MATCH (p:Person) RETURN count(p) AS n", nil)
		if err != nil {
			return nil, err
		}
		row, err := r.Single(ctx)
		if err != nil {
			return nil, err
		}
		return row.Values[0], nil
	}))
	check(count == int64(4), "%v", count)
	check(len(session.LastBookmarks()) > 0, "no bookmark")
	tx := must(session.BeginTransaction(ctx, neo4j.WithTxTimeout(30*time.Second),
		neo4j.WithTxMetadata(map[string]any{"job": "test"})))
	first := must(tx.Run(ctx, total, nil))
	second := must(tx.Run(ctx, "RETURN 1 AS x", nil))
	check(len(must(second.Collect(ctx))) == 1 && len(must(first.Collect(ctx))) == 5000, "rows")
	check(tx.Commit(ctx) == nil, "commit")
	session.Close(ctx)
	session = driver.NewSession(ctx, neo4j.SessionConfig{DatabaseName: "nope"})
	_, _, err = run(session, "RETURN 1", nil)
	fails("DatabaseNotFound", err)
	session.Close(ctx)
	session = driver.NewSession(ctx, neo4j.SessionConfig{DatabaseName: "system"})
	records, _, err = run(session, "SHOW DATABASES YIELD name", nil)
	check(err == nil && len(records) == 1 && records[0].Values[0] == "t", "%v", err)
	session.Close(ctx)
	wrong := must(neo4j.NewDriverWithContext(uri, neo4j.BasicAuth("reader", "wrong", "")))
	defer wrong.Close(ctx)
	fails("Unauthorized", wrong.VerifyConnectivity(ctx))
}
