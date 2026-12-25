//! Waiting out a server's rate limits: how patiently a client treats a `429`, and the
//! pacing that holds a request back while the server's `RateLimit` fields say it would be
//! refused.

use crate::retry::{self, Quota, RateLimit};
use reqwest::header::HeaderMap;
use reqwest::{Method, Url};
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How a client treats a server's rate limits, set with
/// [`ClientBuilder::rate_limit`](crate::ClientBuilder::rate_limit). See the crate
/// documentation for the requests it repeats.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RateLimitPolicy {
    /// Retries of one call after a `429`, apart from
    /// [`RetryPolicy::max_retries`](crate::RetryPolicy::max_retries).
    pub max_retries: u32,
    /// The longest time one call spends waiting for rate limits, over all of its waits. A
    /// longer delay ends the call at once with the error.
    pub max_wait: Duration,
    /// Hold requests back while the limits the server reported say it would refuse them.
    /// Clones of a client share what they learned.
    pub proactive: bool,
}

impl Default for RateLimitPolicy {
    fn default() -> Self {
        RateLimitPolicy {
            max_retries: 5,
            max_wait: Duration::from_secs(60),
            proactive: true,
        }
    }
}

/// The policy with the limits its client has seen.
#[derive(Debug)]
pub(crate) struct RateLimits {
    pub policy: RateLimitPolicy,
    pacer: Mutex<Pacer>,
}

impl RateLimits {
    pub(crate) fn new(policy: RateLimitPolicy) -> Self {
        RateLimits {
            policy,
            pacer: Mutex::default(),
        }
    }

    /// Take a place for one request, or name the limit to wait for and the time.
    pub(crate) fn admit(&self, route: &Route, now: Instant) -> Result<(), (String, Duration)> {
        if !self.policy.proactive {
            return Ok(());
        }
        self.lock().admit(route, now)
    }

    /// Learn from a response.
    pub(crate) fn observe(&self, route: &Route, refused: bool, headers: &HeaderMap, now: Instant) {
        if self.policy.proactive {
            self.lock().observe(route, refused, headers, now);
        }
    }

    // Every update leaves the tables usable, so a panic elsewhere does not spoil them.
    fn lock(&self) -> std::sync::MutexGuard<'_, Pacer> {
        self.pacer.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the server chooses a limit by, as far as a client can tell.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Route {
    origin: String,
    /// The method and the path.
    target: String,
}

impl Route {
    pub(crate) fn new(method: &Method, url: &Url) -> Self {
        Route {
            origin: url.origin().ascii_serialization(),
            target: format!("{method} {}", url.path()),
        }
    }
}

/// A limit of one origin, by the policy's name.
type LimitKey = (String, String);

/// The most routes and limits remembered. Pacing is an optimization over retrying, so a
/// full table is cleared.
const MAX_ENTRIES: usize = 1024;

#[derive(Debug, Default)]
struct Pacer {
    /// The limits that applied to a route's last answer.
    routes: HashMap<Route, Vec<LimitKey>>,
    limits: HashMap<LimitKey, Limit>,
}

/// The most limits remembered for one route. A server applies a few to a request.
const MAX_PER_ROUTE: usize = 16;

/// The time between requests past a reset when the server gave no quota to compute it from.
const PROBE_INTERVAL: Duration = Duration::from_secs(1);

/// The requests a limit admits: `tokens` at `from` and one more after each refill of its
/// quota, until `reset`. The fields do not tell the burst, so past the reset one request
/// goes out per refill until an answer reports what is left.
#[derive(Debug)]
struct Limit {
    tokens: u64,
    from: Instant,
    reset: Instant,
    quota: Option<Quota>,
    /// Requests sent since these numbers were set.
    sent: u64,
}

impl Limit {
    /// Past the reset, keep what was reported and not sent, or one request to learn the
    /// new state with. Nothing accumulates while the client is idle.
    fn renew(&mut self, now: Instant) {
        if now < self.reset {
            return;
        }
        let interval = self
            .quota
            .as_ref()
            .and_then(Quota::refill)
            .unwrap_or(PROBE_INTERVAL);
        if let Some(reset) = now.checked_add(interval) {
            self.tokens = self.tokens.saturating_sub(self.sent).max(1);
            self.from = now;
            self.reset = reset;
            self.sent = 0;
        }
    }

    /// How long until another request is admitted, zero when it is now.
    fn wait(&self, now: Instant) -> Duration {
        let ready = if self.sent < self.tokens {
            self.from
        } else {
            let missing = u32::try_from(self.sent - self.tokens + 1).unwrap_or(u32::MAX);
            self.quota
                .as_ref()
                .and_then(Quota::refill)
                .and_then(|refill| self.from.checked_add(refill.checked_mul(missing)?))
                .map_or(self.reset, |at| at.min(self.reset))
        };
        ready.saturating_duration_since(now)
    }
}

impl Pacer {
    fn admit(&mut self, route: &Route, now: Instant) -> Result<(), (String, Duration)> {
        let Some(keys) = self.routes.get(route) else {
            return Ok(());
        };
        for key in keys {
            if let Some(limit) = self.limits.get_mut(key) {
                limit.renew(now);
            }
        }
        let longest = keys
            .iter()
            .filter_map(|key| Some((key, self.limits.get(key)?.wait(now))))
            .max_by_key(|(_, wait)| *wait);
        if let Some((key, wait)) = longest
            && !wait.is_zero()
        {
            return Err((key.1.clone(), wait));
        }
        for key in keys {
            if let Some(limit) = self.limits.get_mut(key) {
                limit.sent += 1;
            }
        }
        Ok(())
    }

    fn observe(&mut self, route: &Route, refused: bool, headers: &HeaderMap, now: Instant) {
        let reported = retry::rate_limits(headers);
        let quotas = retry::quotas(headers);
        let mut seen: Vec<(LimitKey, Limit)> = Vec::new();
        for RateLimit {
            policy,
            remaining,
            reset,
        } in reported.into_iter().take(MAX_PER_ROUTE)
        {
            let quota = quotas.iter().find(|q| q.policy == policy).cloned();
            let reset = now.checked_add(reset);
            let limit = if refused && remaining == 0 {
                // The server says when it admits one request again.
                let Some(from) =
                    retry::retry_after(headers).map_or(reset, |delay| now.checked_add(delay))
                else {
                    continue;
                };
                Limit {
                    tokens: 1,
                    from,
                    reset: from,
                    quota,
                    sent: 0,
                }
            } else {
                let Some(reset) = reset else { continue };
                Limit {
                    tokens: remaining,
                    from: now,
                    reset,
                    quota,
                    sent: 0,
                }
            };
            seen.push(((route.origin.clone(), policy), limit));
        }
        // A bare Retry-After holds back the route it answered.
        if refused
            && seen.is_empty()
            && let Some(from) = retry::retry_after(headers).and_then(|d| now.checked_add(d))
        {
            let limit = Limit {
                tokens: 1,
                from,
                reset: from,
                quota: None,
                sent: 0,
            };
            seen.push(((route.origin.clone(), route.target.clone()), limit));
        }
        if seen.is_empty() {
            // An answer without limits ends the pacing of its route.
            if !refused {
                self.routes.remove(route);
            }
            return;
        }
        if self.limits.len() + seen.len() > MAX_ENTRIES || self.routes.len() >= MAX_ENTRIES {
            self.limits.clear();
            self.routes.clear();
        }
        self.routes.insert(
            route.clone(),
            seen.iter().map(|(key, _)| key.clone()).collect(),
        );
        self.limits.extend(seen);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    const SECOND: Duration = Duration::from_secs(1);

    fn headers(fields: &[(&'static str, &'static str)]) -> HeaderMap {
        fields
            .iter()
            .map(|(k, v)| {
                (
                    reqwest::header::HeaderName::from_static(k),
                    HeaderValue::from_static(v),
                )
            })
            .collect()
    }

    fn route(path: &str) -> Route {
        let url = Url::parse(&format!("http://h:1{path}?q=ignored")).unwrap();
        Route::new(&Method::GET, &url)
    }

    #[test]
    fn unknown_routes_and_open_limits_are_not_held() {
        let mut pacer = Pacer::default();
        let now = Instant::now();
        assert_eq!(pacer.admit(&route("/a"), now), Ok(()));
        let open = headers(&[
            ("ratelimit", "\"query\";r=2;t=1"),
            ("ratelimit-policy", "\"query\";q=10;w=10"),
        ]);
        pacer.observe(&route("/a"), false, &open, now);
        assert_eq!(pacer.admit(&route("/a"), now), Ok(()));
        assert_eq!(pacer.admit(&route("/a"), now), Ok(()));
        // the third needs the token that arrives after one refill interval
        assert_eq!(
            pacer.admit(&route("/a"), now),
            Err(("query".into(), SECOND))
        );
        assert_eq!(pacer.admit(&route("/a"), now + SECOND), Ok(()));
        // another route is not known to share the limit
        assert_eq!(pacer.admit(&route("/b"), now), Ok(()));
    }

    #[test]
    fn routes_share_the_limits_of_their_origin() {
        let mut pacer = Pacer::default();
        let now = Instant::now();
        let open = headers(&[("ratelimit", "\"q\";r=5;t=4")]);
        pacer.observe(&route("/a"), false, &open, now);
        let spent = headers(&[("ratelimit", "\"q\";r=0;t=4")]);
        pacer.observe(&route("/b"), false, &spent, now);
        // without a policy field the reset is the only known time
        assert_eq!(
            pacer.admit(&route("/a"), now),
            Err(("q".into(), 4 * SECOND))
        );
        assert_eq!(pacer.admit(&route("/a"), now + 4 * SECOND), Ok(()));
    }

    #[test]
    fn the_longest_of_several_limits_decides() {
        let mut pacer = Pacer::default();
        let now = Instant::now();
        let both = headers(&[("ratelimit", "\"a\";r=0;t=1, \"b\";r=0;t=9")]);
        pacer.observe(&route("/a"), false, &both, now);
        assert_eq!(
            pacer.admit(&route("/a"), now),
            Err(("b".into(), 9 * SECOND))
        );
    }

    #[test]
    fn a_refusal_admits_one_request_when_its_delay_ends() {
        let mut pacer = Pacer::default();
        let now = Instant::now();
        let refused = headers(&[
            ("retry-after", "2"),
            ("ratelimit", "\"q\";r=0;t=2"),
            ("ratelimit-policy", "\"q\";q=3;w=30"),
        ]);
        pacer.observe(&route("/a"), true, &refused, now);
        assert_eq!(
            pacer.admit(&route("/a"), now),
            Err(("q".into(), 2 * SECOND))
        );
        let then = now + 2 * SECOND;
        assert_eq!(pacer.admit(&route("/a"), then), Ok(()));
        assert_eq!(
            pacer.admit(&route("/a"), then),
            Err(("q".into(), 10 * SECOND))
        );
    }

    #[test]
    fn a_bare_retry_after_holds_its_route() {
        let mut pacer = Pacer::default();
        let now = Instant::now();
        pacer.observe(&route("/a"), true, &headers(&[("retry-after", "3")]), now);
        assert_eq!(
            pacer.admit(&route("/a"), now),
            Err(("GET /a".into(), 3 * SECOND))
        );
        assert_eq!(pacer.admit(&route("/b"), now), Ok(()));
        assert_eq!(pacer.admit(&route("/a"), now + 3 * SECOND), Ok(()));
    }

    #[test]
    fn unusable_fields_are_ignored() {
        let mut pacer = Pacer::default();
        let now = Instant::now();
        for fields in [
            [("ratelimit", "garbage")],
            [("ratelimit", "\"q\";r=0;t=18446744073709551615")],
        ] {
            pacer.observe(&route("/a"), false, &headers(&fields), now);
            assert_eq!(pacer.admit(&route("/a"), now), Ok(()));
        }
        let zero = headers(&[
            ("ratelimit", "\"q\";r=0;t=1"),
            ("ratelimit-policy", "\"q\";q=0;w=1"),
        ]);
        pacer.observe(&route("/a"), false, &zero, now);
        assert_eq!(pacer.admit(&route("/a"), now), Err(("q".into(), SECOND)));
        assert_eq!(pacer.admit(&route("/a"), now + SECOND), Ok(()));
    }

    #[test]
    fn a_reset_admits_one_request_until_the_server_reports() {
        let mut pacer = Pacer::default();
        let now = Instant::now();
        let spent = headers(&[
            ("ratelimit", "\"q\";r=0;t=4"),
            ("ratelimit-policy", "\"q\";q=2;w=4"),
        ]);
        pacer.observe(&route("/a"), false, &spent, now);
        let reset = now + 4 * SECOND;
        assert_eq!(pacer.admit(&route("/a"), reset), Ok(()));
        assert_eq!(
            pacer.admit(&route("/a"), reset),
            Err(("q".into(), 2 * SECOND))
        );
        let fresh = headers(&[
            ("ratelimit", "\"q\";r=1;t=2"),
            ("ratelimit-policy", "\"q\";q=2;w=4"),
        ]);
        pacer.observe(&route("/a"), false, &fresh, reset);
        assert_eq!(pacer.admit(&route("/a"), reset), Ok(()));
    }

    #[test]
    fn a_burst_below_the_quota_is_not_exceeded() {
        // `10/min,burst=1`: the quota does not show the burst
        const POLICY: (&str, &str) = ("ratelimit-policy", "\"q\";q=10;w=60");
        let now = Instant::now();
        for (refused, fields) in [
            (false, headers(&[("ratelimit", "\"q\";r=0;t=6"), POLICY])),
            (
                true,
                headers(&[("retry-after", "6"), ("ratelimit", "\"q\";r=0;t=6"), POLICY]),
            ),
        ] {
            let mut pacer = Pacer::default();
            pacer.observe(&route("/a"), refused, &fields, now);
            assert!(pacer.admit(&route("/a"), now + 5 * SECOND).is_err());
            // one at a time, right after the reset and after a long idle time
            for idle in [6u32, 600] {
                let then = now + idle * SECOND;
                assert_eq!(pacer.admit(&route("/a"), then), Ok(()), "{idle}");
                for _ in 0..10 {
                    assert_eq!(
                        pacer.admit(&route("/a"), then),
                        Err(("q".into(), 6 * SECOND)),
                        "{idle}"
                    );
                }
            }
        }
    }

    #[test]
    fn an_answer_without_limits_ends_the_pacing() {
        let mut pacer = Pacer::default();
        let now = Instant::now();
        pacer.observe(&route("/a"), true, &headers(&[("retry-after", "3")]), now);
        let then = now + 3 * SECOND;
        assert_eq!(pacer.admit(&route("/a"), then), Ok(()));
        assert!(pacer.admit(&route("/a"), then).is_err());
        pacer.observe(&route("/a"), false, &HeaderMap::new(), then);
        for _ in 0..5 {
            assert_eq!(pacer.admit(&route("/a"), then), Ok(()));
        }
    }

    #[test]
    fn the_tables_stay_bounded() {
        let mut pacer = Pacer::default();
        let now = Instant::now();
        let fields = headers(&[("retry-after", "1")]);
        for n in 0..3 * MAX_ENTRIES {
            pacer.observe(&route(&format!("/{n}")), true, &fields, now);
        }
        assert!(pacer.routes.len() <= MAX_ENTRIES);
        assert!(pacer.limits.len() <= MAX_ENTRIES);

        // one answer that names more limits than the whole table holds
        let mut pacer = Pacer::default();
        let many: Vec<String> = (0..2 * MAX_ENTRIES)
            .map(|n| format!("\"p{n}\";r=0;t=9"))
            .collect();
        let mut fields = HeaderMap::new();
        fields.insert(
            "ratelimit",
            HeaderValue::from_str(&many.join(", ")).unwrap(),
        );
        pacer.observe(&route("/a"), false, &fields, now);
        assert_eq!(pacer.limits.len(), MAX_PER_ROUTE);
        assert_eq!(pacer.routes[&route("/a")].len(), MAX_PER_ROUTE);
        assert!(pacer.admit(&route("/a"), now).is_err());
    }
}
