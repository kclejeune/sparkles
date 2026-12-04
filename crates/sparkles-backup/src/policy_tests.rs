use super::*;
use crate::{CommitRef, DatasetRef};

fn t(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().to_utc()
}

fn iso(v: &[DateTime<Utc>]) -> Vec<String> {
    v.iter()
        .map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .collect()
}

fn sched(s: &str) -> Schedule {
    parse_schedule(s).unwrap()
}

#[test]
fn time_zones() {
    assert_eq!(parse_timezone("Europe/Berlin").unwrap(), Tz::Europe__Berlin);
    assert_eq!(parse_timezone("UTC").unwrap(), Tz::UTC);
    assert_eq!(
        parse_timezone("Mars/Base").unwrap_err().code(),
        Code::InvalidSchedule
    );
}

#[test]
fn durations() {
    let d = |s: &str| parse_duration(s).unwrap().as_secs();
    assert_eq!(d("30d"), 30 * 86_400);
    assert_eq!(d("12h"), 12 * 3600);
    assert_eq!(d("1w"), 7 * 86_400);
    assert_eq!(d("90m"), 90 * 60);
    assert_eq!(d("1d 12h"), 36 * 3600);
    assert_eq!(d("1d12h"), 36 * 3600);
    assert_eq!(d(" 2 days "), 2 * 86_400);
    assert_eq!(d("45s"), 45);
    assert_eq!(d("1H 30Min"), 5400);
    for bad in ["", "d", "30", "30x", "1.5h", "-1d", "0d", "1d -", "h1"] {
        let e = parse_duration(bad).unwrap_err();
        assert_eq!(e.code(), Code::InvalidConfig, "{bad:?}");
    }
    assert!(parse_duration("99999999999999999999w").is_err());
}

#[test]
fn schedules_parse() {
    assert!(parse_schedule("30 2 * * *").is_ok());
    assert!(parse_schedule("0 30 2 * * *").is_ok());
    assert!(parse_schedule("*/10 * * * *").is_ok());
    assert!(parse_schedule("0 3 * * sun").is_ok());
    assert!(parse_schedule("0 9 * * MON-FRI").is_ok());
    assert!(parse_schedule("every 6h").is_ok());
    assert!(parse_schedule("Every 1d 12h").is_ok());
    assert_eq!(
        sched("every 90m").interval(),
        Some(Duration::from_secs(5400))
    );
    assert_eq!(sched(" 30 2 * * * ").source(), "30 2 * * *");
    for bad in [
        "",
        "* * * *",
        "0 0 0 * * * 2027",
        "@daily",
        "61 * * * *",
        "* 25 * * *",
        "0 0 31 2 *",
        "every",
        "every 30s",
        "every 0m",
        "every soon",
        "everyday",
        "nonsense words go here ok",
    ] {
        let e = parse_schedule(bad).unwrap_err();
        assert_eq!(e.code(), Code::InvalidSchedule, "{bad:?}");
    }
}

// `*/10` with the clock at 12:05 → 12:10, then 12:20
#[test]
fn every_ten_minutes() {
    let s = sched("*/10 * * * *");
    let now = t("2026-09-30T12:05:00Z");
    assert_eq!(
        iso(&next_runs(&s, Tz::UTC, now, 2)),
        ["2026-09-30T12:10:00Z", "2026-09-30T12:20:00Z"]
    );
    // strictly after: an instant is not its own successor
    assert_eq!(
        iso(&next_runs(&s, Tz::UTC, t("2026-09-30T12:10:00Z"), 1)),
        ["2026-09-30T12:20:00Z"]
    );
    assert_eq!(
        iso(&next_runs(&s, Tz::UTC, t("2026-09-30T12:09:59.999Z"), 1)),
        ["2026-09-30T12:10:00Z"]
    );
    // 12:12, after the 12:10 run: nothing new is due, and the next is 12:20
    let at = t("2026-09-30T12:12:00Z");
    assert_eq!(
        latest_due(&s, Tz::UTC, at, Some(t("2026-09-30T12:10:00Z"))),
        None
    );
    assert_eq!(
        latest_due(&s, Tz::UTC, at, Some(t("2026-09-30T12:00:00Z"))),
        Some(t("2026-09-30T12:10:00Z"))
    );
}

// `30 2 * * *` in Europe/Berlin from 2026-10-24
#[test]
fn berlin_fall_back_runs_once() {
    let s = sched("30 2 * * *");
    let tz = Tz::Europe__Berlin;
    assert_eq!(
        iso(&next_runs(&s, tz, t("2026-10-24T00:00:00Z"), 3)),
        [
            "2026-10-24T00:30:00Z", // 02:30 CEST
            "2026-10-25T00:30:00Z", // 02:30 CEST, the first of the two 02:30s
            "2026-10-26T01:30:00Z", // 02:30 CET
        ]
    );
    // from inside the repeated hour (02:10 CET, the second pass): 02:30 ran already
    assert_eq!(
        iso(&next_runs(&s, tz, t("2026-10-25T01:10:00Z"), 1)),
        ["2026-10-26T01:30:00Z"]
    );
    // from the first pass, before 02:30 CEST
    assert_eq!(
        iso(&next_runs(&s, tz, t("2026-10-25T00:10:00Z"), 1)),
        ["2026-10-25T00:30:00Z"]
    );
}

// 2027-03-28, 02:30 does not exist in Berlin → 03:00 CEST
#[test]
fn berlin_spring_forward_runs_after_the_gap() {
    let s = sched("30 2 * * *");
    let tz = Tz::Europe__Berlin;
    assert_eq!(
        iso(&next_runs(&s, tz, t("2027-03-27T00:00:00Z"), 3)),
        [
            "2027-03-27T01:30:00Z", // 02:30 CET
            "2027-03-28T01:00:00Z", // 03:00 CEST, the first instant after the gap
            "2027-03-29T00:30:00Z", // 02:30 CEST
        ]
    );
    // every 10 minutes: the gap's six times collapse into one run at 03:00 CEST
    let s = sched("*/10 * * * *");
    assert_eq!(
        iso(&next_runs(&s, tz, t("2027-03-28T00:45:00Z"), 4)),
        [
            "2027-03-28T00:50:00Z", // 01:50 CET
            "2027-03-28T01:00:00Z", // 03:00 CEST (02:00 … 02:50 and 03:00)
            "2027-03-28T01:10:00Z",
            "2027-03-28T01:20:00Z",
        ]
    );
    assert_eq!(
        latest_due(&s, tz, t("2027-03-28T01:05:00Z"), None),
        Some(t("2027-03-28T01:00:00Z"))
    );
}

#[test]
fn berlin_repeated_hour_every_ten_minutes() {
    let s = sched("*/10 * * * *");
    let tz = Tz::Europe__Berlin;
    // 02:50 CEST, then the repeated 02:00 … 02:50 CET are skipped, then 03:00 CET
    assert_eq!(
        iso(&next_runs(&s, tz, t("2026-10-25T00:45:00Z"), 3)),
        [
            "2026-10-25T00:50:00Z",
            "2026-10-25T02:00:00Z",
            "2026-10-25T02:10:00Z",
        ]
    );
    // in the second pass, the latest instant is the first pass's 02:50 CEST
    assert_eq!(
        latest_due(&s, tz, t("2026-10-25T01:35:00Z"), None),
        Some(t("2026-10-25T00:50:00Z"))
    );
    // a daily 02:30 seen from the second pass: that day's 02:30 CEST
    let daily = sched("30 2 * * *");
    assert_eq!(
        latest_due(&daily, tz, t("2026-10-25T01:15:00Z"), None),
        Some(t("2026-10-25T00:30:00Z"))
    );
    assert_eq!(
        latest_due(
            &daily,
            tz,
            t("2026-10-25T01:15:00Z"),
            Some(t("2026-10-25T00:30:00Z"))
        ),
        None
    );
}

// America/New_York falls back on 2026-11-01 at 02:00 EDT → 01:00 EST
#[test]
fn new_york_fall_back() {
    let tz = Tz::America__New_York;
    let s = sched("30 1 * * *");
    assert_eq!(
        iso(&next_runs(&s, tz, t("2026-10-31T00:00:00Z"), 3)),
        [
            "2026-10-31T05:30:00Z", // 01:30 EDT
            "2026-11-01T05:30:00Z", // 01:30 EDT, the first of the two
            "2026-11-02T06:30:00Z", // 01:30 EST
        ]
    );
    // hourly: 01:00 EDT runs, 01:00 EST does not, 02:00 EST does
    let s = sched("0 * * * *");
    assert_eq!(
        iso(&next_runs(&s, tz, t("2026-11-01T04:30:00Z"), 3)),
        [
            "2026-11-01T05:00:00Z", // 01:00 EDT
            "2026-11-01T07:00:00Z", // 02:00 EST
            "2026-11-01T08:00:00Z",
        ]
    );
    // daily at 02:30 stays at 02:30 local across the change
    let s = sched("30 2 * * *");
    assert_eq!(
        iso(&next_runs(&s, tz, t("2026-10-31T12:00:00Z"), 2)),
        ["2026-11-01T07:30:00Z", "2026-11-02T07:30:00Z"]
    );
}

// America/New_York springs forward on 2027-03-14 at 02:00 EST → 03:00 EDT
#[test]
fn new_york_spring_forward() {
    let tz = Tz::America__New_York;
    let s = sched("30 2 * * *");
    assert_eq!(
        iso(&next_runs(&s, tz, t("2027-03-13T12:00:00Z"), 3)),
        [
            "2027-03-14T07:00:00Z", // 03:00 EDT, the first instant after the gap
            "2027-03-15T06:30:00Z", // 02:30 EDT
            "2027-03-16T06:30:00Z",
        ]
    );
}

// `every 6h` → 00:00Z, 06:00Z, … whatever the start and zone
#[test]
fn every_six_hours_counts_from_the_epoch() {
    let s = sched("every 6h");
    for tz in [Tz::UTC, Tz::Europe__Berlin, Tz::Asia__Kolkata] {
        assert_eq!(
            iso(&next_runs(&s, tz, t("2026-10-24T13:47:12Z"), 4)),
            [
                "2026-10-24T18:00:00Z",
                "2026-10-25T00:00:00Z",
                "2026-10-25T06:00:00Z",
                "2026-10-25T12:00:00Z",
            ]
        );
    }
    assert_eq!(
        iso(&next_runs(&s, Tz::UTC, t("2026-10-25T06:00:00Z"), 1)),
        ["2026-10-25T12:00:00Z"]
    );
    assert_eq!(
        latest_due(&s, Tz::UTC, t("2026-10-25T06:00:00Z"), None),
        Some(t("2026-10-25T06:00:00Z"))
    );
    assert_eq!(
        latest_due(&s, Tz::UTC, t("2026-10-25T05:59:59Z"), None),
        Some(t("2026-10-25T00:00:00Z"))
    );
}

// an hourly policy, last run 09:00, back at 12:40
#[test]
fn missed_runs() {
    let s = sched("0 * * * *");
    let last = t("2026-09-30T09:00:00Z");
    let since = Some(last);
    let now = t("2026-09-30T12:41:00Z");
    let due = latest_due(&s, Tz::UTC, now, since).unwrap();
    assert_eq!(due, t("2026-09-30T12:00:00Z"));
    assert!(missed_before(&s, Tz::UTC, last, due));
    assert_eq!(
        iso(&next_runs(&s, Tz::UTC, now, 1)),
        ["2026-09-30T13:00:00Z"]
    );
    // the instant right after the last one is a plain scheduled run
    let due = latest_due(&s, Tz::UTC, t("2026-09-30T10:00:30Z"), since).unwrap();
    assert!(!missed_before(&s, Tz::UTC, last, due));
    // a clock that went back never re-runs an instant
    assert_eq!(
        latest_due(&s, Tz::UTC, t("2026-09-30T08:30:00Z"), since),
        None
    );
}

#[test]
fn six_field_cron_has_seconds() {
    let s = sched("15 30 2 * * *");
    assert_eq!(
        iso(&next_runs(&s, Tz::UTC, t("2026-09-30T00:00:00Z"), 1)),
        ["2026-09-30T02:30:15Z"]
    );
    // in a gap, the seconds do not matter: the first instant after it
    assert_eq!(
        iso(&next_runs(
            &s,
            Tz::Europe__Berlin,
            t("2027-03-28T00:00:00Z"),
            1
        )),
        ["2027-03-28T01:00:00Z"]
    );
}

#[test]
fn day_of_month_or_day_of_week() {
    // Vixie cron: both restricted → either matches
    let s = sched("0 0 1 * MON");
    assert_eq!(
        iso(&next_runs(&s, Tz::UTC, t("2026-09-30T12:00:00Z"), 3)),
        [
            "2026-10-01T00:00:00Z",
            "2026-10-05T00:00:00Z",
            "2026-10-12T00:00:00Z"
        ]
    );
}

#[test]
fn descriptions() {
    let d = |s: &str, tz: Tz| describe(&sched(s), tz);
    assert_eq!(
        d("30 2 * * *", Tz::Europe__Berlin),
        "Every day at 02:30 (Europe/Berlin)"
    );
    assert_eq!(d("0 3 * * 0", Tz::UTC), "Every Sunday at 03:00 (UTC)");
    assert_eq!(d("0 9 * * 1-5", Tz::UTC), "At 09:00 on weekdays (UTC)");
    assert_eq!(d("5 * * * *", Tz::UTC), "Every hour at minute 5");
    assert_eq!(d("*/10 * * * *", Tz::UTC), "Every 10 minutes");
    assert_eq!(d("0 30 2 * * *", Tz::UTC), "Every day at 02:30 (UTC)");
    assert_eq!(
        d("every 6h", Tz::UTC),
        "Every 6 hours, counted from 00:00 UTC"
    );
    assert_eq!(d("every 1d", Tz::UTC), "Every day, counted from 00:00 UTC");
    assert_eq!(
        d("every 90m", Tz::UTC),
        "Every 90 minutes, counted from 00:00 UTC"
    );
    let other = d("0 12 1 1 *", Tz::Europe__Berlin);
    assert!(other.ends_with(" (Europe/Berlin)"), "{other}");
    assert!(other.contains("12:00"), "{other}");
}

fn ctx(time: &str) -> NameCtx<'static> {
    NameCtx {
        policy: "nightly",
        dataset: "ds",
        seq: 42,
        run: uuid::Uuid::parse_str("0b6e5c1a-0000-4000-8000-000000000001").unwrap(),
        time: t(time),
        tz: Tz::Europe__Berlin,
    }
}

#[test]
fn name_templates() {
    let c = ctx("2026-09-30T12:10:00Z");
    let r = |tpl: &str| render_name(tpl, &c);
    assert_eq!(
        r("{policy}-{dataset}-{time}").unwrap(),
        "nightly-ds-20260930t121000z"
    );
    // {date:…} is in the policy's zone (14:10 CEST)
    assert_eq!(
        r("{policy}-{dataset}-{date:%Y%m%d-%H%M%S}").unwrap(),
        "nightly-ds-20260930-141000"
    );
    assert_eq!(r("{dataset}.{date:%Y-w%V.%j}").unwrap(), "ds.2026-w40.273");
    assert_eq!(r("{dataset}-{seq}-{run}").unwrap(), "ds-42-0b6e5c1a");
    // an instant late in the UTC day is the next day in Berlin
    let late = ctx("2026-09-30T23:30:00Z");
    assert_eq!(
        render_name("{policy}-{date:%Y%m%d}", &late).unwrap(),
        "nightly-20261001"
    );
    for (bad, why) in [
        ("{policy}-{nope}", "unknown placeholder"),
        ("{policy}-{date:%A}", "unknown date directive"),
        ("{policy}-{date:%}", "end of a date format"),
        ("{policy", "without its '}'"),
        ("policy}", "without its '{'"),
        ("{policy}/{dataset}", "not a valid backup name"),
        ("-{policy}", "not a valid backup name"),
        ("{policy} {dataset}", "not a valid backup name"),
        ("", "not a valid backup name"),
    ] {
        let e = r(bad).unwrap_err();
        assert_eq!(e.code(), Code::InvalidConfig, "{bad:?}");
        assert!(e.message().contains(why), "{bad:?}: {}", e.message());
    }
}

#[test]
fn long_dataset_names_are_shortened() {
    let long = "d".repeat(64);
    let c = NameCtx {
        dataset: &long,
        ..ctx("2026-09-30T12:10:00Z")
    };
    let n = render_name("{policy}-{dataset}-{time}", &c).unwrap();
    assert_eq!(n.len(), 64);
    assert!(n.starts_with("nightly-ddd") && n.ends_with("-20260930t121000z"));
    // characters outside the grammar become '-'
    let c = NameCtx {
        dataset: "a b",
        ..ctx("2026-09-30T12:10:00Z")
    };
    assert_eq!(render_name("{dataset}", &c).unwrap(), "a-b");
    // a long literal part cannot be fixed by shortening
    let tpl = format!("{}-{{dataset}}", "x".repeat(70));
    assert!(render_name(&tpl, &ctx("2026-09-30T12:10:00Z")).is_err());
}

fn policy(v: serde_json::Value) -> PolicyConfig {
    serde_json::from_value(v).unwrap()
}

#[test]
fn policies_are_checked() {
    let ok = policy(serde_json::json!({
        "name": "nightly", "repository": "local", "schedule": "30 2 * * *",
        "timezone": "Europe/Berlin", "nameTemplate": "{policy}-{dataset}-{date:%Y%m%d}",
        "retention": {"expireAfter": "30d", "minCount": 7, "maxCount": 60}
    }));
    let (s, tz) = check_policy(&ok).unwrap();
    assert_eq!(s.source(), "30 2 * * *");
    assert_eq!(tz, Tz::Europe__Berlin);
    let code = |f: &dyn Fn(&mut PolicyConfig)| {
        let mut p = ok.clone();
        f(&mut p);
        check_policy(&p).unwrap_err().code()
    };
    assert_eq!(code(&|p| p.name = "preview".into()), Code::InvalidName);
    assert_eq!(code(&|p| p.name = "Nightly".into()), Code::InvalidName);
    assert_eq!(
        code(&|p| p.schedule = "whenever".into()),
        Code::InvalidSchedule
    );
    assert_eq!(
        code(&|p| p.timezone = "Mars/Base".into()),
        Code::InvalidSchedule
    );
    assert_eq!(
        code(&|p| p.retention.expire_after = Some("soon".into())),
        Code::InvalidConfig
    );
    assert_eq!(
        code(&|p| p.retention.max_count = Some(0)),
        Code::InvalidConfig
    );
    assert_eq!(
        code(&|p| p.name_template = "{x}".into()),
        Code::InvalidConfig
    );
    assert_eq!(
        code(&|p| p.name_template = "{policy}:{dataset}".into()),
        Code::InvalidConfig
    );
    assert_eq!(
        code(&|p| p.datasets = vec!["a/b".into()]),
        Code::InvalidConfig
    );
    assert_eq!(code(&|p| p.datasets = vec!["".into()]), Code::InvalidConfig);
}

fn backup(name: &str, id: u128, policy: Option<&str>, completed: DateTime<Utc>) -> BackupSummary {
    let at = completed.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    BackupSummary {
        name: name.into(),
        repository: "local".into(),
        dataset: DatasetRef {
            branch: None,
            name: "ds".into(),
            id: uuid::Uuid::from_u128(id),
            kind: "persistent".into(),
        },
        commit: CommitRef {
            seq: 1,
            timestamp: at.clone(),
            quads: 1,
            reference: "commit:1".into(),
        },
        created: at.clone(),
        completed: at,
        millis: 1,
        logical_bytes: 1,
        added_bytes: 1,
        policy: policy.map(str::to_string),
        run: None,
        note: None,
        same_lineage: None,
        verified: None,
    }
}

fn names(v: &[BackupSummary]) -> Vec<&str> {
    v.iter().map(|b| b.name.as_str()).collect()
}

// retention by count and age, never touching other backups
#[test]
fn retention_by_count_and_age() {
    let now = t("2026-09-30T12:00:00Z");
    let ago = |days: f64| now - TimeDelta::seconds((days * 86_400.0) as i64);
    let list = vec![
        backup("d3", 1, Some("p"), ago(3.0)),
        backup("d0.5", 1, Some("p"), ago(0.5)),
        backup("d5", 1, Some("p"), ago(5.0)),
        backup("manual", 1, None, ago(10.0)),
        backup("d1", 1, Some("p"), ago(1.0)),
        backup("d4", 1, Some("p"), ago(4.0)),
        backup("other", 1, Some("q"), ago(10.0)),
    ];
    let r = Retention {
        expire_after: Some("2d".into()),
        min_count: 2,
        max_count: Some(3),
    };
    let plan = retention(&list, "p", &r, now, &HashSet::new());
    assert_eq!(names(&plan.delete), ["d3", "d4", "d5"]);
    assert_eq!(names(&plan.keep), ["d0.5", "d1"]);
    assert_eq!(plan.reasons["d3"], RetentionReason::Expired);
    assert_eq!(plan.reasons["d4"], RetentionReason::MaxCount);
    assert_eq!(plan.reasons["d1"], RetentionReason::MinCount);
    assert!(!plan.reasons.contains_key("manual") && !plan.reasons.contains_key("other"));
    // a busy backup is kept until the next evaluation
    let busy: HashSet<String> = ["d4".to_string()].into();
    let plan = retention(&list, "p", &r, now, &busy);
    assert_eq!(names(&plan.delete), ["d3", "d5"]);
    assert_eq!(names(&plan.keep), ["d0.5", "d1", "d4"]);
    assert_eq!(plan.reasons["d4"], RetentionReason::Busy);
    assert!(RetentionReason::Busy.describe().starts_with("kept"));
}

#[test]
fn retention_is_per_dataset_id() {
    let now = t("2026-09-30T12:00:00Z");
    let ago = |h: i64| now - TimeDelta::hours(h);
    let list = vec![
        backup("a1", 1, Some("p"), ago(1)),
        backup("a2", 1, Some("p"), ago(2)),
        backup("a3", 1, Some("p"), ago(3)),
        backup("b1", 2, Some("p"), ago(10)),
        backup("b2", 2, Some("p"), ago(20)),
    ];
    let r = Retention {
        expire_after: None,
        min_count: 1,
        max_count: Some(2),
    };
    let plan = retention(&list, "p", &r, now, &HashSet::new());
    assert_eq!(names(&plan.delete), ["a3"]);
    assert_eq!(names(&plan.keep), ["a1", "a2", "b1", "b2"]);
    // the defaults (minCount 1, no limits) keep everything
    let plan = retention(&list, "p", &Retention::default(), now, &HashSet::new());
    assert!(plan.delete.is_empty() && plan.keep.len() == 5);
    // minCount 0 with an age limit can delete a dataset's every backup
    let r = Retention {
        expire_after: Some("5h".into()),
        min_count: 0,
        max_count: None,
    };
    let plan = retention(&list, "p", &r, now, &HashSet::new());
    assert_eq!(names(&plan.delete), ["b1", "b2"]);
}
