use super::*;
use std::time::Duration;

fn state(dir: &std::path::Path, pool: u64) -> crate::state::AppState {
    crate::state::AppState::with_memory(
        dir,
        Default::default(),
        Duration::from_secs(30),
        Some(pool),
    )
    .unwrap()
}

/// The wait for a view's own grant ends with the request's deadline as a timeout, and
/// with the admission wait as a refusal for memory.
#[test]
fn a_view_waits_for_its_grant_no_longer_than_the_request() {
    let dir = tempfile::tempdir().unwrap();
    let mut st = state(dir.path(), 8 << 20);
    st.admission.wait = Duration::from_secs(60);
    let pool = st.catalog.pool().unwrap().clone();
    let busy = pool.try_grant(8 << 20).unwrap();
    let started = Instant::now();
    let ctl = sparkles::task::Control {
        deadline: Some(started + Duration::from_millis(50)),
        ..Default::default()
    };
    let late = view_preparation(&st, None, ctl).err().unwrap();
    assert!(matches!(late, sparkles::Error::Timeout), "{late:?}");
    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(
        view_error(late).into_response().status(),
        StatusCode::REQUEST_TIMEOUT
    );

    st.admission.wait = Duration::ZERO;
    let ctl = sparkles::task::Control {
        deadline: Some(Instant::now() + Duration::from_secs(60)),
        ..Default::default()
    };
    let refused = view_preparation(&st, None, ctl).err().unwrap();
    assert_eq!(
        view_error(refused).into_response().status(),
        StatusCode::INSUFFICIENT_STORAGE
    );
    assert_eq!(pool.stats().waiting, 0);
    drop(busy);
    assert_eq!(pool.granted(), 0);
}

/// Reading a projection's file ends with the request: a deadline answers a timeout, a
/// cancellation is passed on, and neither keeps anything in memory or touches the file.
#[test]
fn a_reload_ends_with_its_request() {
    let dir = tempfile::tempdir().unwrap();
    let st = state(dir.path(), 512 << 20);
    let kind = crate::state::DbType::Persistent;
    let ds = st.attach("d", kind, None).unwrap();
    let text = "<http://ex/a> <http://ex/emb> \"[1, 0, 0]\"^^<urn:x-sparkles:vector> .\n\
                    <http://ex/b> <http://ex/emb> \"[0, 1, 0]\"^^<urn:x-sparkles:vector> .\n\
                    <http://ex/c> <http://ex/emb> \"[0, 0, 1]\"^^<urn:x-sparkles:vector> .\n";
    let nt = oxrdfio::RdfFormat::NTriples;
    let source = sparkles::io::Source::from_bytes(text.as_bytes().to_vec(), nt, None);
    ds.store.load(&[source]).unwrap();
    let cfg = sparkles::vector::VectorIndexConfig::new("http://ex/emb", 3);
    ds.store.create_vector_index("e", cfg).unwrap();
    assert_eq!(ds.store.wait_vector_index("e").unwrap().state, "ready");
    let p = ds
        .store
        .vector_projection(
            "e",
            &ProjectionConfig::default(),
            &|_| Ok(()),
            &|| Ok(()),
            &|_| {},
        )
        .unwrap();
    assert!(ds.store.save_vector_projection(&p).unwrap());
    drop(p);
    let pool = st.catalog.pool().unwrap().clone();
    let before = pool.granted();

    let status = |ctl: &sparkles::task::Control| {
        let refused = reload(&st, &ds, "e", None, None, ctl).err().unwrap();
        assert_eq!(kept(&st).0, 0);
        refused.into_response().status()
    };
    let late = sparkles::task::Control {
        deadline: Some(Instant::now()),
        ..Default::default()
    };
    assert_eq!(status(&late), StatusCode::REQUEST_TIMEOUT);
    let cancelled = sparkles::task::Control::default();
    cancelled.cancel.cancel();
    assert!(!status(&cancelled).is_success());
    assert_eq!(pool.granted(), before);

    let free = sparkles::task::Control::default();
    let read = reload(&st, &ds, "e", None, None, &free).ok().flatten();
    assert_eq!(read.expect("the file is whole").projection.len(), 3);
    assert_eq!(kept(&st).0, 1);
}

/// Kept projections leave the pool room for the initial grant of a request.
#[test]
fn kept_projections_leave_room_for_an_admission() {
    let dir = tempfile::tempdir().unwrap();
    for (pool, limit) in [(8u64 << 20, 0), (16 << 20, 0), (20 << 20, 4 << 20)] {
        assert_eq!(
            keep_limit(&state(&dir.path().join(pool.to_string()), pool)),
            limit
        );
    }
    let mut st = state(&dir.path().join("small"), 8 << 20);
    st.limits.query_memory_bytes = Some(1 << 20);
    assert_eq!(keep_limit(&st), 4 << 20);
}
