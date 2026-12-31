use super::*;

fn picked(ranges: &[(u64, u64)], from: u64, to: u64, every: u64) -> Vec<u64> {
    let p = Picks::new(ranges.to_vec(), from, to, every);
    let v: Vec<u64> = p.commits().collect();
    assert_eq!(v.len() as u64, p.count());
    v
}

#[test]
fn the_last_commit_and_every_nth_before_it_are_validated() {
    assert_eq!(picked(&[(0, 9)], 0, 9, 1), (0..=9).collect::<Vec<_>>());
    assert_eq!(picked(&[(0, 9)], 2, 8, 3), [2, 5, 8]);
    assert_eq!(picked(&[(0, 9)], 0, 9, 4), [1, 5, 9]);
    // the step counts only the commits that can be read
    assert_eq!(picked(&[(0, 3), (7, 9)], 0, 9, 2), [0, 2, 7, 9]);
    assert_eq!(picked(&[(0, 4), (7, 7), (10, 10)], 0, 10, 3), [0, 3, 10]);
    assert_eq!(picked(&[(0, 3)], 5, 9, 1), Vec::<u64>::new());
    assert_eq!(picked(&[(0, 9)], 0, 9, 100), [9]);
    assert_eq!(picked(&[(0, 9)], 0, 9, u64::MAX), [9]);
}

#[test]
fn a_replay_ends_at_the_limits_of_its_request() {
    let b = Bounds {
        cancel: Arc::default(),
        end: std::time::Instant::now() + std::time::Duration::from_secs(60),
        room: Some(10),
    };
    b.check(10).unwrap();
    assert!(matches!(
        b.check(11),
        Err(Error::BudgetExceeded(b)) if b.requested == 11 && b.limit == 10
    ));
    b.cancel.store(true, Ordering::Relaxed);
    assert!(matches!(b.check(0), Err(Error::Cancelled)));
}

#[test]
fn a_long_history_is_not_listed() {
    let p = Picks::new(vec![(0, u64::MAX - 1)], 0, u64::MAX, 1);
    assert_eq!(p.count(), u64::MAX);
    assert_eq!(p.commits().take(3).collect::<Vec<_>>(), [0, 1, 2]);
}
