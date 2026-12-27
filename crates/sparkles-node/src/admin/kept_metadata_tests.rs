use super::*;
#[test]
fn immutable_and_stale_commits_keep_all_u64_bits() {
    let encoded = meta(
        json!({"result":{"classifiedCommit":u64::MAX},"staleCommit":u64::MAX,"page":{"offset":2}}),
        "",
    );
    assert_eq!(encoded["result"]["classifiedCommit"], u64::MAX.to_string());
    assert_eq!(encoded["staleCommit"], u64::MAX.to_string());
    assert_eq!(encoded["page"]["offset"], 2);
}

#[test]
fn job_payloads_keep_their_own_types() {
    let payload = json!({"limit": "10", "commit": 5, "page": {"seq": 1}});
    let encoded = meta(json!({"version": 3, "payload": payload}), "");
    assert_eq!(encoded["version"], "3");
    assert_eq!(encoded["payload"], payload);
    // an evidence view's payload is typed metadata
    let encoded = evidence_meta(json!({"payload": {"commit": 5}}));
    assert_eq!(encoded["payload"]["commit"], "5");
}

#[test]
fn evidence_metadata_keeps_all_u64_bits_without_altering_settings_or_iris() {
    let encoded = evidence_meta(json!({
        "revision": u64::MAX,
        "number": u64::MAX,
        "commit": u64::MAX,
        "servedBy": u64::MAX,
        "map": { "revision": "urn:ev:map:1", "number": u64::MAX },
        "span": { "start": u64::MAX, "end": u64::MAX },
        "settings": { "policies": { "main": { "version": 2 } } },
    }));
    assert_eq!(encoded["revision"], u64::MAX.to_string());
    assert_eq!(encoded["number"], u64::MAX.to_string());
    assert_eq!(encoded["commit"], u64::MAX.to_string());
    assert_eq!(encoded["servedBy"], u64::MAX.to_string());
    assert_eq!(encoded["map"]["revision"], "urn:ev:map:1");
    assert_eq!(encoded["map"]["number"], u64::MAX.to_string());
    assert_eq!(encoded["span"]["start"], u64::MAX.to_string());
    assert_eq!(encoded["span"]["end"], u64::MAX.to_string());
    assert_eq!(encoded["settings"]["policies"]["main"]["version"], 2);
}
