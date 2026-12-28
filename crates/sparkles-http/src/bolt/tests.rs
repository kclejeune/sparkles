//! Raw clients against a listener with a real server state, for the acceptance examples of
//! spec F29 §13 (`B1` to `B21`).

use super::*;
use serde_json::{Value as J, json};
use sparkles::io::Source;
use sparkles::store::StoreOptions;
use sparkles_bolt::Value;
use sparkles_bolt::backend::Deadline;
use sparkles_bolt::message::message;
use sparkles_bolt::packstream::{Structure, decode_message};
use sparkles_runtime::obs::Phase;
use sparkles_runtime::state::DbType;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

mod access;
mod wire;

/// The data of F01 §14.
const DATA: &str = r#"
PREFIX ex: <http://example.org/>
ex:alice a ex:Person ; ex:name "Alice" ; ex:age 34 .
ex:bob   a ex:Person ; ex:name "Bob" , "Robert" ; ex:age 41 .
ex:carol a ex:Person , ex:Manager ; ex:name "Carol" .
ex:dave  a ex:Person ; ex:name "Dave" .
ex:acme  a ex:Company ; ex:name "ACME"@en , "ACME GmbH"@de .
ex:alice ex:KNOWS ex:bob {| ex:since 2019 |} .
ex:bob   ex:KNOWS ex:carol .
ex:carol ex:KNOWS ex:dave .
ex:carol ex:WORKS_FOR ex:acme ~ ex:job1 {| ex:role "Engineer" |} .
ex:carol ex:WORKS_FOR ex:acme ~ ex:job2 {| ex:role "Advisor" |} .
"#;

/// A query that takes far longer than any test.
const ENDLESS: &str = "UNWIND range(1, 100000) AS a UNWIND range(1, 100000) AS b \
    UNWIND range(1, 100000) AS c RETURN count(*) AS n";

const NONE: [(&str, Value); 0] = [];

struct Bolt {
    st: Arc<AppState>,
    at: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
    _dir: Option<tempfile::TempDir>,
}

fn config(st: &AppState) -> Config {
    Config {
        max_connections: 16,
        idle_timeout: Duration::from_secs(60),
        transaction_idle_timeout: Duration::from_secs(60),
        timeout: Some(st.default_timeout),
        max_timeout: st.limits.max_timeout,
        write_timeout: Some(Duration::from_secs(20)),
        max_message: 1 << 20,
        shutdown_grace: Duration::from_millis(200),
        advertised_address: None,
        version: "1.2.3".into(),
    }
}

/// The names of the databases that a bearer token sees, or the code of its refused `LOGON`.
#[cfg(feature = "auth")]
pub(crate) async fn databases_of(st: Arc<AppState>, token: &str) -> Result<Vec<J>, String> {
    let s = Bolt::over(st, None, None, Transport::Plain).await;
    let mut c = s.greeted().await;
    let r = c
        .ask(0x6A, vec![auth("bearer", &[("credentials", token)])])
        .await;
    if let Reply::Failure(_) = r {
        return Err(r.code().into());
    }
    let (rows, _) = c.all("SHOW DATABASES YIELD name").await;
    Ok(rows)
}

impl Bolt {
    async fn over(
        st: Arc<AppState>,
        dir: Option<tempfile::TempDir>,
        default: Option<&str>,
        transport: Transport,
    ) -> Bolt {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel();
        let config = config(&st);
        let task = tokio::spawn(serve(
            st.clone(),
            listener,
            transport,
            default.map(Into::into),
            config,
            async {
                let _ = stopped.await;
            },
        ));
        Bolt {
            st,
            at,
            stop: Some(stop),
            task: Some(task),
            _dir: dir,
        }
    }

    /// A server with the dataset `t`.
    async fn with(configure: impl FnOnce(&mut AppState)) -> Bolt {
        let dir = tempfile::tempdir().unwrap();
        let mut st = AppState::new(
            dir.path(),
            StoreOptions::default(),
            Duration::from_secs(120),
        )
        .unwrap();
        configure(&mut st);
        let st = Arc::new(st);
        load(&st.attach("t", DbType::Mem, None).unwrap(), DATA);
        st.set_phase(Phase::Ready);
        Bolt::over(st, Some(dir), Some("t"), Transport::Plain).await
    }

    async fn new() -> Bolt {
        Bolt::with(|_| {}).await
    }

    /// A client that has said `HELLO` and `LOGON` over 5.8.
    async fn client(&self) -> Client {
        let mut c = self.greeted().await;
        c.ask(0x6A, vec![auth("none", &[])]).await.success();
        c
    }

    /// A client before its `LOGON`.
    async fn greeted(&self) -> Client {
        let mut c = Client::open(Box::new(TcpStream::connect(self.at).await.unwrap())).await;
        c.hello().await;
        c
    }

    async fn login(&self, user: &str, password: &str) -> Client {
        let mut c = self.greeted().await;
        c.ask(0x6A, vec![basic(user, password)]).await.success();
        c
    }

    fn update(&self, text: &str) {
        self.dataset("t").dataset.update(text).unwrap();
    }

    fn dataset(&self, name: &str) -> Arc<Dataset> {
        match self.st.lookup(name) {
            Lookup::Open(ds) => ds,
            _ => panic!("{name} is not open"),
        }
    }

    /// The running queries, as `/api/v1/server/queries` lists them.
    async fn running(&self) -> Vec<J> {
        use tower::ServiceExt;
        let req = axum::extract::Request::get("/api/v1/server/queries")
            .header(header::HOST, "localhost")
            .extension(ConnectInfo(Peer::Tcp("127.0.0.1:1".parse().unwrap())))
            .body(Body::empty())
            .unwrap();
        let r = crate::router(self.st.clone()).oneshot(req).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let body = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
        let body: J = serde_json::from_slice(&body).unwrap();
        let list = body.as_array().or_else(|| body["queries"].as_array());
        list.unwrap_or_else(|| panic!("{body}")).clone()
    }

    /// Wait until `n` queries run.
    async fn until_running(&self, n: usize) -> Vec<J> {
        for _ in 0..1000 {
            let list = self.running().await;
            if list.len() == n {
                return list;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{} queries run, not {n}", self.running().await.len());
    }

    async fn close(mut self) {
        let _ = self.stop.take().unwrap().send(());
        let end = tokio::time::timeout(Duration::from_secs(10), self.task.take().unwrap());
        end.await.expect("the listener stops").unwrap();
    }
}

fn load(ds: &Dataset, turtle: &str) {
    let source = Source::from_bytes(turtle.as_bytes().to_vec(), oxrdfio::RdfFormat::Turtle, None);
    ds.store.load(&[source]).unwrap();
}

trait Wire: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Wire for T {}

/// A connection, and the bytes of the `RECORD` messages that it has read.
struct Client(Box<dyn Wire>, u64);

/// An answer as JSON. A structure is an object with its tag as the key.
#[derive(Clone, Debug, PartialEq)]
enum Reply {
    Success(J),
    Failure(J),
    Ignored,
    Record(J),
}

impl Reply {
    #[track_caller]
    fn success(self) -> J {
        match self {
            Reply::Success(j) => j,
            r => panic!("not a success: {r:?}"),
        }
    }

    /// The Neo4j code of a failure.
    #[track_caller]
    fn code(&self) -> &str {
        let Reply::Failure(j) = self else {
            panic!("not a failure: {self:?}");
        };
        let code = j["neo4j_code"].as_str().or(j["code"].as_str()).unwrap();
        code.rsplit('.').next().unwrap()
    }

    fn message(&self) -> String {
        match self {
            Reply::Failure(j) => j["message"].as_str().unwrap().into(),
            r => panic!("not a failure: {r:?}"),
        }
    }
}

fn shown(v: &Value) -> J {
    match v {
        Value::Null => J::Null,
        Value::Boolean(b) => json!(b),
        Value::Integer(n) => json!(n),
        Value::Float(x) => json!(x),
        Value::Bytes(b) => json!({ "bytes": b }),
        Value::String(s) => json!(&**s),
        Value::List(l) => l.iter().map(shown).collect(),
        Value::Dictionary(d) => {
            J::Object(d.iter().map(|(k, v)| ((**k).into(), shown(v))).collect())
        }
        Value::Structure(s) => {
            json!({ format!("{:02X}", s.tag): s.fields.iter().map(shown).collect::<J>() })
        }
    }
}

fn dict<K: AsRef<str>>(entries: impl IntoIterator<Item = (K, Value)>) -> Value {
    let entries = entries.into_iter();
    Value::Dictionary(entries.map(|(k, v)| (k.as_ref().into(), v)).collect())
}

fn text(s: &str) -> Value {
    Value::string(s)
}

fn int(n: i64) -> Value {
    Value::Integer(n)
}

fn structure(tag: u8, fields: Vec<Value>) -> Value {
    Value::Structure(Structure { tag, fields })
}

fn auth(scheme: &str, more: &[(&str, &str)]) -> Value {
    let more = more.iter().map(|(k, v)| (*k, text(v)));
    dict([("scheme", text(scheme))].into_iter().chain(more))
}

fn basic(user: &str, password: &str) -> Value {
    auth("basic", &[("principal", user), ("credentials", password)])
}

fn db(name: &str) -> Value {
    dict([("db", text(name))])
}

impl Client {
    async fn open(io: Box<dyn Wire>) -> Client {
        let mut c = Client(io, 0);
        assert_eq!(c.offer([0, 8, 8, 5]).await, [0, 0, 8, 5]);
        c
    }

    async fn offer(&mut self, version: [u8; 4]) -> [u8; 4] {
        let mut hello = vec![0x60, 0x60, 0xB0, 0x17];
        hello.extend(version);
        hello.extend([0; 12]);
        self.0.write_all(&hello).await.unwrap();
        let mut chosen = [0; 4];
        self.0.read_exact(&mut chosen).await.unwrap();
        chosen
    }

    async fn hello(&mut self) -> J {
        let agent = dict([("product", text("test/1"))]);
        let extra = dict([("user_agent", text("test/1")), ("bolt_agent", agent)]);
        self.ask(0x01, vec![extra]).await.success()
    }

    async fn send(&mut self, tag: u8, fields: Vec<Value>) {
        let bytes = message(&Structure { tag, fields });
        self.0.write_all(&bytes).await.unwrap();
    }

    async fn reply(&mut self) -> Reply {
        let read = tokio::time::timeout(Duration::from_secs(60), self.read());
        read.await.expect("an answer in time")
    }

    async fn read(&mut self) -> Reply {
        let mut body = Vec::new();
        let mut size = 0;
        loop {
            let n = self.0.read_u16().await.expect("the connection is open");
            size += 2 + u64::from(n);
            if n == 0 && !body.is_empty() {
                break;
            }
            let at = body.len();
            body.resize(at + usize::from(n), 0);
            self.0.read_exact(&mut body[at..]).await.unwrap();
        }
        let mut s = decode_message(&body, &mut |_| true).unwrap();
        let mut first = || shown(&s.fields.remove(0));
        match s.tag {
            0x70 => Reply::Success(first()),
            0x71 => {
                self.1 += size;
                Reply::Record(first())
            }
            0x7E => Reply::Ignored,
            0x7F => Reply::Failure(first()),
            tag => panic!("{tag:02X}"),
        }
    }

    async fn ask(&mut self, tag: u8, fields: Vec<Value>) -> Reply {
        self.send(tag, fields).await;
        self.reply().await
    }

    async fn run_with<K: AsRef<str>>(
        &mut self,
        query: &str,
        parameters: impl IntoIterator<Item = (K, Value)>,
        extra: Value,
    ) -> Reply {
        self.ask(0x10, vec![text(query), dict(parameters), extra])
            .await
    }

    async fn run(&mut self, query: &str) -> Reply {
        self.run_with(query, NONE, dict(NONE)).await
    }

    /// The rows of a `PULL` or `DISCARD` and its summary.
    async fn rows(&mut self, tag: u8, n: i64) -> (Vec<J>, Reply) {
        self.send(tag, vec![dict([("n", int(n))])]).await;
        let mut rows = Vec::new();
        loop {
            match self.reply().await {
                Reply::Record(row) => rows.push(row),
                end => return (rows, end),
            }
        }
    }

    async fn pull(&mut self, n: i64) -> (Vec<J>, Reply) {
        self.rows(0x3F, n).await
    }

    async fn discard(&mut self, n: i64) -> Reply {
        let (rows, end) = self.rows(0x2F, n).await;
        assert!(rows.is_empty());
        end
    }

    /// The rows and the summary of a query.
    async fn all_with<K: AsRef<str>>(
        &mut self,
        query: &str,
        parameters: impl IntoIterator<Item = (K, Value)>,
        extra: Value,
    ) -> (Vec<J>, J) {
        let r = self.run_with(query, parameters, extra).await;
        assert!(matches!(r, Reply::Success(_)), "{query}: {r:?}");
        let (rows, end) = self.pull(-1).await;
        assert!(matches!(end, Reply::Success(_)), "{query}: {end:?}");
        (rows, end.success())
    }

    async fn all(&mut self, query: &str) -> (Vec<J>, J) {
        self.all_with(query, NONE, dict(NONE)).await
    }

    async fn one(&mut self, query: &str) -> J {
        let (rows, _) = self.all(query).await;
        assert_eq!(rows.len(), 1, "{query}");
        rows[0][0].clone()
    }

    async fn begin(&mut self, extra: Value) -> Reply {
        self.ask(0x11, vec![extra]).await
    }

    async fn commit(&mut self) -> Reply {
        self.ask(0x12, vec![]).await
    }

    async fn reset(&mut self) {
        assert_eq!(self.ask(0x0F, vec![]).await, Reply::Success(json!({})));
    }

    /// Whether the server has closed the connection.
    async fn closed(&mut self) -> bool {
        let mut rest = Vec::new();
        let read = tokio::time::timeout(Duration::from_secs(20), self.0.read_to_end(&mut rest));
        read.await.is_ok()
    }
}

fn person_count() -> &'static str {
    "MATCH (p:Person) RETURN count(p) AS n"
}

const ADD: &str = "INSERT DATA { <http://example.org/eve> a <http://example.org/Person> }";

/// The codes of `statuses`.
fn statuses(end: &J) -> Vec<&str> {
    let list = end["statuses"].as_array().unwrap();
    list.iter()
        .map(|s| s["gql_status"].as_str().unwrap())
        .collect()
}

/// B3.
#[tokio::test]
async fn a_node_has_its_labels_and_properties() {
    let s = Bolt::new().await;
    let mut c = s.client().await;
    let query = "MATCH (p:Person) WHERE p.age > $min RETURN p";
    let r = c.run_with(query, [("min", int(35))], dict(NONE)).await;
    let opened = r.success();
    assert_eq!(opened["fields"], json!(["p"]));
    assert_eq!(opened["db"], "t");
    assert!(opened["t_first"].is_i64());
    let (rows, end) = c.pull(1000).await;
    let end = end.success();
    let node = &rows[0][0]["4E"];
    assert_eq!(rows.len(), 1);
    assert_eq!(node[1], json!(["Person"]));
    assert_eq!(node[2], json!({ "name": ["Bob", "Robert"], "age": 41 }));
    assert_eq!(node[3], "http://example.org/bob");
    assert_eq!((&end["type"], &end["db"]), (&json!("r"), &json!("t")));
    assert!(end["bookmark"].as_str().unwrap().starts_with("sparkles:t:"));
    s.close().await;
}

/// B4.
#[tokio::test]
async fn element_ids_are_distinct_and_find_their_entity() {
    let s = Bolt::new().await;
    s.update(
        "PREFIX ex: <http://example.org/> INSERT DATA { ex:carol ex:LEADS ex:acme . \
         ex:job1 <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( ex:carol ex:LEADS ex:acme )>> }",
    );
    let mut c = s.client().await;
    let (rows, _) = c
        .all("MATCH p = (:Person {name: 'Carol'})-[:WORKS_FOR]->(c) RETURN p")
        .await;
    assert_eq!(rows.len(), 2);
    let paths: Vec<_> = rows.iter().map(|r| &r[0]["50"]).collect();
    for p in &paths {
        assert_eq!(p[2], json!([1, 1]));
        assert_eq!(p[0].as_array().unwrap().len(), 2);
    }
    assert_ne!(paths[0][1][0]["72"][3], paths[1][1][0]["72"][3]);

    c.begin(dict(NONE)).await.success();
    let (rows, _) = c
        .all("MATCH (:Person {name: 'Carol'})-[r:WORKS_FOR|LEADS]->() RETURN r")
        .await;
    let mut ids: Vec<String> = rows
        .iter()
        .map(|r| r[0]["52"][5].as_str().unwrap().into())
        .collect();
    assert_eq!(ids.len(), 3);
    for id in &ids {
        let query = "MATCH ()-[r]->() WHERE elementId(r) = $id RETURN elementId(r)";
        let (rows, _) = c.all_with(query, [("id", text(id))], dict(NONE)).await;
        assert_eq!(rows, [json!([id])]);
    }
    let job = c
        .one("MATCH (n {role: 'Engineer'}) RETURN elementId(n)")
        .await;
    assert_eq!(job, "http://example.org/job1");
    ids.push(job.as_str().unwrap().into());
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 4);
    c.commit().await.success();
}

/// B5 for the values of a client that writes them itself.
#[tokio::test]
async fn values_come_back_through_return() {
    let s = Bolt::new().await;
    let mut c = s.client().await;
    let ints = |tag, f: &[i64]| structure(tag, f.iter().copied().map(int).collect());
    for v in [
        Value::Null,
        Value::Boolean(false),
        int(i64::MIN),
        int(i64::MAX),
        Value::Float(-0.5),
        Value::Float(1e300),
        text(""),
        text("a \"quoted\" \u{1F600}\n line"),
        Value::List(vec![int(1), text("x"), Value::Null]),
        dict([("a", Value::List(vec![])), ("b", dict([("c", int(2))]))]),
        ints(0x44, &[-1]),
        ints(0x74, &[86_399_999_999_999]),
        ints(0x64, &[-1, 500_000_000]),
        ints(0x54, &[3_600_000_000_000, 50_400]),
        ints(0x49, &[1_700_000_000, 1, -50_400]),
        ints(0x45, &[14, 3, 5, 7]),
    ] {
        let (rows, _) = c
            .all_with("RETURN $v AS v", [("v", v.clone())], dict(NONE))
            .await;
        assert_eq!(rows, [json!([shown(&v)])]);
    }
    // forms that XSD does not keep
    for (sent, back) in [
        (ints(0x45, &[0, 0, 90_000, 0]), ints(0x45, &[0, 1, 3600, 0])),
        (
            ints(0x45, &[1, 1, -3600, 0]),
            ints(0x45, &[1, 0, 82_800, 0]),
        ),
        (
            structure(
                0x69,
                vec![int(1_700_000_000), int(0), text("Europe/Berlin")],
            ),
            ints(0x49, &[1_700_000_000, 0, 0]),
        ),
    ] {
        let (rows, _) = c
            .all_with("RETURN $v AS v", [("v", sent)], dict(NONE))
            .await;
        assert_eq!(rows, [json!([shown(&back)])]);
    }
    for v in [
        Value::Bytes(vec![1, 2]),
        ints(0x54, &[0, 50_460]),
        ints(0x54, &[0, -64_800]),
        ints(0x54, &[0, 3630]),
        ints(0x45, &[1, -1, 0, 0]),
        structure(0x58, vec![int(4326), Value::Float(1.), Value::Float(2.)]),
    ] {
        let r = c
            .run_with("RETURN $odd AS v", [("odd", v)], dict(NONE))
            .await;
        assert_eq!(r.code(), "TypeError");
        assert!(r.message().contains("$odd"), "{r:?}");
        c.reset().await;
    }
    s.update(
        "INSERT DATA { <http://example.org/big> a <http://example.org/Big> ; \
         <http://example.org/n> 9223372036854775808 ; <http://example.org/d> 0.1 }",
    );
    let (rows, end) = c.all("MATCH (b:Big) RETURN b.n, b.d").await;
    assert_eq!(rows, [json!(["9223372036854775808", 0.1])]);
    assert_eq!(statuses(&end), ["00000", "03N42"]);
}

/// B6.
#[tokio::test]
async fn pulls_stream_and_a_discard_closes() {
    let s = Bolt::new().await;
    let mut c = s.client().await;
    c.run("MATCH (p:Person) RETURN elementId(p) AS id")
        .await
        .success();
    let (rows, end) = c.pull(2).await;
    assert_eq!((rows.len(), end.success()), (2, json!({"has_more": true})));
    assert_eq!(s.running().await.len(), 1);
    // the engine knows that two rows were the last ones
    let (rows, end) = c.pull(2).await;
    assert_eq!(rows.len(), 2);
    assert!(end.success().get("has_more").is_none());
    assert_eq!(s.running().await.len(), 0);

    let long = "UNWIND range(1, 100000) AS a UNWIND range(1, 100000) AS b RETURN a, b";
    c.run(long).await.success();
    let (rows, _) = c.pull(1000).await;
    assert_eq!(rows.len(), 1000);
    let memory = s.until_running(1).await[0]["memoryBytes"].as_u64().unwrap();
    assert!(memory < 64 << 20, "{memory}");
    let end = c.discard(5).await.success();
    assert_eq!(end["has_more"], true);
    let (rows, _) = c.pull(1).await;
    assert_eq!(rows, [json!([1, 1006])]);
    let end = c.discard(-1).await.success();
    assert_eq!(statuses(&end), ["00000"]);
    assert_eq!(s.running().await.len(), 0);
    c.run(long).await.success();
    assert_eq!(statuses(&c.discard(-1).await.success()), ["00001"]);
}

/// B7, and the bookmarks between transactions.
#[tokio::test]
async fn a_transaction_reads_one_commit() {
    let s = Bolt::new().await;
    let mut c = s.client().await;
    let begun = c.begin(dict([("mode", text("r"))])).await.success();
    assert_eq!(begun["db"], "t");
    assert_eq!(c.one(person_count()).await, 4);
    s.update(ADD);
    assert_eq!(c.one(person_count()).await, 4);
    let old = c.commit().await.success()["bookmark"].clone();
    let (rows, end) = c.all(person_count()).await;
    assert_eq!(rows, [json!([5])]);
    assert_ne!(old, end["bookmark"]);
    // several results of one transaction
    c.begin(dict(NONE)).await.success();
    for (qid, query) in ["UNWIND [1, 2] AS x RETURN x", "UNWIND [3, 4] AS x RETURN x"]
        .iter()
        .enumerate()
    {
        assert_eq!(c.run(query).await.success()["qid"], json!(qid));
    }
    c.send(0x3F, vec![dict([("n", int(-1)), ("qid", int(0))])])
        .await;
    assert_eq!(c.reply().await, Reply::Record(json!([1])));
    assert_eq!(c.reply().await, Reply::Record(json!([2])));
    c.reply().await.success();
    assert_eq!(c.pull(-1).await.0, [json!([3]), json!([4])]);
    assert_eq!(c.ask(0x13, vec![]).await, Reply::Success(json!({})));
}

/// B8 on a primary, and B9.
#[tokio::test]
async fn bookmarks_wait_for_their_commit() {
    let s = Bolt::new().await;
    let mut c = s.client().await;
    let (_, end) = c.all(person_count()).await;
    let now = end["bookmark"].as_str().unwrap().to_string();
    let (stem, seq) = now.rsplit_once('.').unwrap();
    let next = format!("{stem}.{}", seq.parse::<u64>().unwrap() + 1);
    let extra = |bookmarks: &[&str]| {
        let list = bookmarks.iter().map(|b| text(b)).collect();
        dict([("bookmarks", Value::List(list))])
    };
    c.send(
        0x10,
        vec![text(person_count()), dict(NONE), extra(&[&next])],
    )
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    s.update(ADD);
    c.reply().await.success();
    assert_eq!(c.pull(-1).await.0, [json!([5])]);
    // the wait ends with the time of the query
    let far = format!("{stem}.99999");
    let mut late = extra(&[&far]);
    if let Value::Dictionary(d) = &mut late {
        d.push(("tx_timeout".into(), int(100)));
    }
    let r = c.run_with(person_count(), NONE, late).await;
    assert_eq!(r.code(), "BookmarkTimeout");
    c.reset().await;
    for (bookmark, code) in [
        ("FB:kcwQ", "InvalidBookmark"),
        ("sparkles:t:9", "InvalidBookmark"),
    ] {
        assert_eq!(c.begin(extra(&[bookmark])).await.code(), code);
        c.reset().await;
    }
    let elsewhere = "sparkles:other:3f1c9a2e-7b4d-4c1e-9a55-0c2b8e61d7aa.42";
    let known = c.all_with(person_count(), NONE, extra(&[elsewhere, &now]));
    assert_eq!(known.await.0, [json!([5])]);
    // another dataset with the same name
    s.st.delete("t").unwrap();
    load(&s.st.attach("t", DbType::Mem, None).unwrap(), DATA);
    let r = c.run_with(person_count(), NONE, extra(&[&now])).await;
    assert_eq!(r.code(), "InvalidBookmark");
}

/// B10.
#[tokio::test]
async fn writes_are_refused() {
    let s = Bolt::new().await;
    let mut c = s.client().await;
    let before = s.dataset("t").store.snapshot().commit;
    let create = "CREATE (n:Person {name: 'Eve'})";
    let read = || dict([("mode", text("r"))]);
    assert_eq!(c.run_with(create, NONE, read()).await.code(), "AccessMode");
    c.reset().await;
    assert_eq!(c.run(create).await.code(), "UnsupportedOperationError");
    assert_eq!(c.run("RETURN 1").await, Reply::Ignored);
    c.reset().await;
    for (extra, code) in [
        (read(), "AccessMode"),
        (dict(NONE), "UnsupportedOperationError"),
    ] {
        c.begin(extra).await.success();
        assert_eq!(c.run(create).await.code(), code);
        c.reset().await;
    }
    assert_eq!(s.dataset("t").store.snapshot().commit, before);
    assert_eq!(c.one("RETURN 1").await, 1);
}

/// B11.
#[tokio::test]
async fn databases_are_datasets_and_branches() {
    let s = Bolt::new().await;
    let t = s.dataset("t");
    t.dataset.create_branch("dev", &Default::default()).unwrap();
    let dev = s.st.branch_dataset(&t, "dev").unwrap();
    dev.dataset.update(ADD).unwrap();
    load(&s.st.attach("u", DbType::Mem, None).unwrap(), "");
    let mut c = s.client().await;
    for (name, count) in [
        ("t", 4),
        ("t@main", 4),
        ("t@dev", 5),
        ("neo4j", 4),
        ("u", 0),
    ] {
        let (rows, end) = c.all_with(person_count(), NONE, db(name)).await;
        assert_eq!(rows, [json!([count])], "{name}");
        let resolved = if ["neo4j", "t@main"].contains(&name) {
            "t"
        } else {
            name
        };
        assert_eq!(end["db"], resolved);
    }
    for name in ["nope", "t@nope", "t/../u"] {
        let r = c.run_with("RETURN 1", NONE, db(name)).await;
        assert_eq!(r.code(), "DatabaseNotFound");
        assert!(r.message().contains(name));
        c.reset().await;
    }
}

/// Let cancellation or the deadline stop `ENDLESS` before a fast CPU hits the row limit.
fn allow_endless(st: &mut AppState) {
    st.limits.max_rows = usize::MAX;
}

/// B14 with the server's own queries.
#[tokio::test]
async fn a_reset_stops_a_query() {
    let s = Bolt::with(allow_endless).await;
    let mut c = s.client().await;
    c.run(ENDLESS).await.success();
    c.send(0x3F, vec![dict([("n", int(-1))])]).await;
    c.send(0x10, vec![text("RETURN 1 AS x"), dict(NONE), dict(NONE)])
        .await;
    c.send(0x3F, vec![dict([("n", int(-1))])]).await;
    s.until_running(1).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    c.send(0x0F, vec![]).await;
    for _ in 0..3 {
        assert_eq!(c.reply().await, Reply::Ignored);
    }
    assert_eq!(c.reply().await, Reply::Success(json!({})));
    assert_eq!(s.running().await.len(), 0);
    assert_eq!(c.one("RETURN 1").await, 1);

    // a closed socket and a stopping server end a query too
    c.run(ENDLESS).await.success();
    c.send(0x3F, vec![dict([("n", int(-1))])]).await;
    s.until_running(1).await;
    drop(c);
    s.until_running(0).await;
    let mut c = s.client().await;
    c.run(ENDLESS).await.success();
    c.send(0x3F, vec![dict([("n", int(-1))])]).await;
    s.until_running(1).await;
    let st = s.st.clone();
    s.close().await;
    assert_eq!(st.running.visible(&Principal::local()).len(), 0);
}

/// B19.
#[tokio::test]
async fn the_server_caps_the_time() {
    let s = Bolt::with(|st| {
        allow_endless(st);
        st.default_timeout = Duration::from_millis(400);
        st.limits.max_timeout = Some(Duration::from_millis(800));
    })
    .await;
    let mut c = s.client().await;
    for asked in [3_600_000, 0] {
        let extra = || dict([("tx_timeout", int(asked))]);
        c.begin(extra()).await.success();
        tokio::time::sleep(Duration::from_millis(900)).await;
        assert_eq!(c.run("RETURN 1").await.code(), "TransactionTimedOut");
        c.reset().await;
        let began = Instant::now();
        c.run_with(ENDLESS, NONE, extra()).await.success();
        let end = c.pull(-1).await.1;
        assert_eq!(end.code(), "TransactionTimedOut", "{end:?}");
        assert!(began.elapsed() >= Duration::from_millis(790));
        c.reset().await;
    }
    let r = c
        .run_with("RETURN 1", NONE, dict([("tx_timeout", int(-1))]))
        .await;
    assert!(matches!(r, Reply::Failure(_)));
}

/// B20.
#[tokio::test]
async fn a_paused_result_ends_at_its_deadline() {
    let s = Bolt::new().await;
    let mut c = s.client().await;
    let short = || dict([("tx_timeout", int(1000))]);
    let long = "UNWIND range(1, 10000) AS x RETURN x";
    for transaction in [false, true] {
        if transaction {
            c.begin(short()).await.success();
            c.run(long).await.success();
        } else {
            c.run_with(long, NONE, short()).await.success();
        }
        let (rows, end) = c.pull(1).await;
        assert_eq!((rows.len(), end.success()), (1, json!({"has_more": true})));
        s.until_running(0).await;
        let next = if transaction {
            c.commit().await
        } else {
            c.pull(1).await.1
        };
        assert_eq!(next.code(), "TransactionTimedOutClientConfiguration");
        c.reset().await;
        assert_eq!(c.one("RETURN 1").await, 1);
    }
}

/// B21.
#[tokio::test]
async fn statuses_have_their_order() {
    let s = Bolt::new().await;
    let mut c = s.client().await;
    for (query, want) in [
        ("MATCH (n:Nope) RETURN n", vec!["02000", "01N50"]),
        ("EXPLAIN MATCH (n:Nope) RETURN n", vec!["01N50", "00001"]),
        (
            "MATCH (p:Person) WHERE p.age > 35 RETURN p.name",
            vec!["00000", "03N42"],
        ),
        (
            "MATCH (p:Person) OPTIONAL MATCH (p)-[:NOPE]->(x) RETURN p.name",
            vec!["01N51", "00000", "03N42"],
        ),
        (
            "MATCH (p:Person) WHERE p.nope = 1 RETURN 1",
            vec!["02000", "01N52"],
        ),
    ] {
        assert_eq!(statuses(&c.all(query).await.1), want, "{query}");
    }
}

#[tokio::test]
async fn plans_show_the_operators() {
    let s = Bolt::new().await;
    let mut c = s.client().await;
    let query = "MATCH (p:Person) RETURN p.name AS n";
    let (rows, end) = c.all(&format!("EXPLAIN {query}")).await;
    assert!(rows.is_empty() && end.get("profile").is_none());
    let plan = &end["plan"];
    assert!(plan["operatorType"].is_string() && plan.get("rows").is_none());
    assert!(plan["args"]["sparql"].as_str().unwrap().contains("SELECT"));
    assert!(plan["args"]["algebra"].is_string());
    let (rows, end) = c.all(&format!("PROFILE {query}")).await;
    assert_eq!((rows.len(), &end["profile"]["rows"]), (4, &json!(4)));
    // a profile that is thrown away has whole counts too
    c.run(&format!("PROFILE {query}")).await.success();
    let end = c.discard(-1).await.success();
    assert_eq!(end["profile"]["rows"], 4);
}

#[tokio::test]
async fn failures_have_their_codes() {
    let s = Bolt::new().await;
    let mut c = s.client().await;
    for (query, code) in [
        ("MATCH (n RETURN n", "SyntaxError"),
        ("RETURN x", "SemanticError"),
        ("RETURN $nope", "ParameterMissing"),
        ("CALL nope.nope()", "ProcedureNotFound"),
        ("SHOW INDEXES", "UnsupportedOperationError"),
        (
            "MATCH ()-[:KNOWS*1..99]->() RETURN 1",
            "UnsupportedOperationError",
        ),
    ] {
        let r = c.run(query).await;
        assert_eq!(r.code(), code, "{query}");
        assert!(r.message().contains("(request "), "{r:?}");
        c.reset().await;
    }
}

#[tokio::test]
async fn budgets_end_the_query_and_not_the_connection() {
    let s = Bolt::with(|st| {
        st.limits.query_memory_bytes = Some(16 << 20);
        st.limits.max_result_bytes = Some(100_000);
    })
    .await;
    let mut c = s.client().await;
    let long = "UNWIND range(1, 1000) AS x UNWIND range(100, 1000) AS y RETURN x * 0 + y AS n";
    let collect =
        "UNWIND range(1, 10000) AS x UNWIND range(1, 1000) AS y RETURN collect(x + y) AS all";
    c.run(collect).await.success();
    let end = c.pull(-1).await.1;
    assert_eq!(end.code(), "TransactionOutOfMemoryError");
    c.reset().await;
    c.run(long).await.success();
    let (rows, end) = c.pull(-1).await;
    assert_eq!(end.code(), "Terminated");
    assert!(!rows.is_empty() && rows.len() < 100_000);
    // no byte beyond the limit was sent
    assert!((50_000..=100_000).contains(&c.1), "{}", c.1);
    c.reset().await;
    // several pulls share the limit
    c.run(long).await.success();
    let mut pulls = 0;
    c.1 = 0;
    let end = loop {
        match c.pull(1000).await.1 {
            Reply::Success(_) => pulls += 1,
            end => break end,
        }
    };
    assert_eq!(end.code(), "Terminated");
    assert!((5..100).contains(&pulls), "{pulls}");
    assert!((50_000..=100_000).contains(&c.1), "{}", c.1);
    c.reset().await;
    assert_eq!(c.one("RETURN 1").await, 1);
}

/// A row that would pass the limit is refused whole, with the ids, labels and keys of a
/// node counted.
#[tokio::test]
async fn a_row_within_the_limit_is_sent() {
    let query = "MATCH (p:Person) WHERE p.age > 35 RETURN p";
    let s = Bolt::new().await;
    let mut c = s.client().await;
    c.all(query).await;
    let size = c.1;
    for (limit, fits) in [(size, true), (size - 1, false)] {
        let s = Bolt::with(|st| st.limits.max_result_bytes = Some(limit)).await;
        let mut c = s.client().await;
        c.run(query).await.success();
        let (rows, end) = c.pull(-1).await;
        assert_eq!(rows.len(), usize::from(fits));
        if fits {
            end.success();
        } else {
            assert_eq!(end.code(), "Terminated");
            assert_eq!(c.1, 0);
        }
    }
}

/// The grant of a query can be the whole pool, which its own message must not hold.
#[tokio::test]
async fn a_query_fits_a_small_pool() {
    let dir = tempfile::tempdir().unwrap();
    let st = AppState::with_memory(
        dir.path(),
        StoreOptions::default(),
        Duration::from_secs(20),
        Some(16 << 20),
    )
    .unwrap();
    let st = Arc::new(st);
    load(&st.attach("t", DbType::Mem, None).unwrap(), DATA);
    st.set_phase(Phase::Ready);
    let s = Bolt::over(st, Some(dir), Some("t"), Transport::Plain).await;
    let mut c = s.client().await;
    assert_eq!(c.one("RETURN 1").await, 1);
    let long = "x".repeat(500_000);
    for transaction in [false, true] {
        if transaction {
            c.begin(dict(NONE)).await.success();
        }
        let (rows, _) = c
            .all_with("RETURN $s AS s", [("s", text(&long))], dict(NONE))
            .await;
        assert_eq!(rows, [json!([long])]);
    }
    c.commit().await.success();
    let pool = s.st.catalog.pool().unwrap();
    assert_eq!(pool.granted(), 0);
    // input has an allowance of its own
    let server = Server {
        st: s.st.clone(),
        default: None,
    };
    let mut input = server.account();
    assert!(input.resize(1 << 20) && input.resize(1000));
    assert!(!input.resize(1 << 40));
    assert_eq!((input.held(), pool.granted()), (1000, 0));
    assert!((4 << 20..=256 << 20).contains(&input.limit()));
}

/// The time of a request covers the steps before its query.
#[tokio::test]
async fn admission_ends_at_the_deadline() {
    let request = |at: Option<Instant>| Request {
        id: "1",
        text: "",
        mode: Default::default(),
        deadline: Deadline { at, client: true },
    };
    let cancel = Cancel::default();
    let stuck = std::future::pending::<Result<(), Refusal>>;
    let soon = Instant::now() + Duration::from_millis(50);
    let late = within(&cancel, request(Some(soon)), stuck()).await;
    assert_eq!(late.unwrap_err().failure.status, Status::TimedOutByClient);
    assert!(Instant::now() >= soon);
    // a deadline that has passed admits nothing
    let late = within(&cancel, request(Some(soon)), async { Ok(()) }).await;
    assert_eq!(late.unwrap_err().failure.status, Status::TimedOutByClient);
    assert!(
        within(&cancel, request(None), async { Ok(()) })
            .await
            .is_ok()
    );
    cancel.cancel();
    let ended = within(&cancel, request(None), stuck()).await;
    assert_eq!(ended.unwrap_err().failure.status, Status::Terminated);
}

#[tokio::test]
async fn the_inventory_shows_the_metadata() {
    let s = Bolt::new().await;
    let mut c = s.client().await;
    let extra = dict([("tx_metadata", dict([("job", text("nightly"))]))]);
    c.run_with("UNWIND range(1, 100000) AS x RETURN x", NONE, extra)
        .await
        .success();
    c.pull(1).await.1.success();
    let list = s.until_running(1).await;
    assert!(list[0]["metadata"].as_str().unwrap().contains("nightly"));
    assert_eq!(list[0]["dataset"], "t");
    c.reset().await;
    let mut out = String::new();
    s.st.bolt_metrics.get().unwrap()(&mut out);
    for line in [
        "sparkles_bolt_connections 1",
        "sparkles_bolt_handshakes_total{result=\"ok\"} 1",
        "sparkles_bolt_messages_total{type=\"run\"} 1",
    ] {
        assert!(out.to_lowercase().contains(line), "{line}\n{out}");
    }
    assert!(!out.contains("nightly"));
    let metrics = sparkles_runtime::obs::render_prometheus(&s.st);
    assert!(metrics.contains("sparkles_bolt_connections 1"));
}

/// B15 without a driver, and the statements that tools send.
#[tokio::test]
async fn clients_find_the_server_and_its_datasets() {
    let s = Bolt::new().await;
    load(&s.st.attach("u", DbType::Mem, None).unwrap(), "");
    let mut c = s.client().await;
    let route = |context: Value, extra: Value| vec![context, Value::List(vec![]), extra];
    let r = c.ask(0x66, route(dict(NONE), dict(NONE))).await.success();
    assert_eq!(r["rt"]["db"], "t");
    let servers = r["rt"]["servers"].as_array().unwrap();
    assert_eq!(servers.len(), 3);
    assert!(
        servers
            .iter()
            .all(|v| v["addresses"] == json!([s.at.to_string()]))
    );
    let context = dict([("address", text("db.example.org:7687"))]);
    let r = c.ask(0x66, route(context, db("u"))).await.success();
    assert_eq!(r["rt"]["db"], "u");
    let r = c.ask(0x66, route(dict(NONE), db("nope"))).await;
    assert_eq!(r.code(), "DatabaseNotFound");
    c.reset().await;

    let (rows, _) = c
        .all("SHOW DATABASES YIELD name, currentStatus, default")
        .await;
    assert_eq!(
        rows,
        [json!(["t", "online", true]), json!(["u", "online", false])]
    );
    let (rows, _) = c
        .all_with("CALL dbms.components()", NONE, db("system"))
        .await;
    assert_eq!(rows[1][0], "Sparkles");
    assert_eq!(rows[1][1], json!(["1.2.3"]));
    let r = c.run_with("RETURN 1", NONE, db("system")).await;
    assert_eq!(r.code(), "UnsupportedOperationError");
    c.reset().await;
    let (rows, _) = c.all("CALL db.labels()").await;
    assert_eq!(
        rows,
        [json!(["Company"]), json!(["Manager"]), json!(["Person"])]
    );
}
