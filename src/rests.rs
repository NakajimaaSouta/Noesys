//! Models that have nothing to give for now. After "no credit" or "too many requests" the
//! next request would only get the same answer, so such a model rests: the one after it in
//! line is asked at once, and when the rest is over it gets another chance.

use crate::providers::Why;
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Rest {
    pub why: Why,
    /// What its API said, on one line.
    pub said: String,
    /// When to ask it again, in milliseconds since 1970: a limit of the day also ends
    /// while the computer sleeps.
    pub until: i64,
    /// The API named the time. Otherwise it is a guess.
    pub stated: bool,
    /// Refusals without an answer in between.
    #[serde(skip)]
    times: u32,
}

impl Rest {
    pub fn left(&self) -> Duration {
        Duration::from_millis((self.until - now()).max(0) as u64)
    }
}

/// What the calls so far have taught about models, by "provider/model". It stays when
/// settings are saved, and is forgotten when Noesys ends.
#[derive(Default)]
pub struct Rests {
    resting: Mutex<BTreeMap<String, Rest>>,
    /// The longest reply that a model accepts to be asked for, and until when to believe it.
    longest: Mutex<BTreeMap<String, (u32, i64)>>,
}

const MINUTE: Duration = Duration::from_secs(60);
/// How long the length of a reply that was worked out from a refusal counts.
const LENGTH_COUNTS: Duration = Duration::from_secs(600);

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// How long to leave a model alone that doesn't say so, after `times` refusals in a row.
fn guess(why: Why, times: u32) -> Duration {
    let doubled = |first: Duration, most: Duration| (first * 2u32.pow(times.saturating_sub(1).min(10))).min(most);
    match why {
        Why::Limit => doubled(MINUTE, 15 * MINUTE),
        Why::Down => doubled(MINUTE / 2, 5 * MINUTE),
        // Someone has to top it up or change the key, and may do it any time.
        Why::Credit | Why::Key => 10 * MINUTE,
    }
}

impl Rests {
    fn resting(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Rest>> {
        self.resting.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn longest(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, (u32, i64)>> {
        self.longest.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Why `model` rests, unless it can be asked.
    pub fn of(&self, model: &str) -> Option<Rest> {
        self.resting().get(model).filter(|r| r.until > now()).cloned()
    }

    /// It gave nothing. `wait`: how long it asked to be left alone.
    pub fn add(&self, model: &str, why: Why, said: String, wait: Option<Duration>) -> Rest {
        let mut all = self.resting();
        let before = all.get(model).filter(|r| r.why == why);
        let times = match before {
            // Two chats asked it at the same moment: one refusal.
            Some(r) if r.until > now() => r.times,
            Some(r) => r.times + 1,
            None => 1,
        };
        let rest = wait.unwrap_or_else(|| guess(why, times));
        let r = Rest { why, said, until: now() + rest.as_millis() as i64, stated: wait.is_some(), times };
        all.insert(model.to_string(), r.clone());
        r
    }

    pub fn answered(&self, model: &str) {
        self.resting().remove(model);
    }

    /// Ask it again now, or all of them, as after topping up.
    pub fn wake(&self, model: Option<&str>) {
        self.keep(|m| model.is_some_and(|w| w != m));
    }

    /// Forget what is known about the other models.
    pub fn keep(&self, known: impl Fn(&str) -> bool) {
        self.resting().retain(|m, _| known(m));
        self.longest().retain(|m, _| known(m));
    }

    /// The longest reply to ask `model` for, when it refused longer ones.
    pub fn longest_reply(&self, model: &str) -> Option<u32> {
        self.longest().get(model).filter(|(_, until)| *until > now()).map(|(n, _)| *n)
    }

    pub fn accepts_only(&self, model: &str, tokens: u32) {
        self.longest().insert(model.to_string(), (tokens, now() + LENGTH_COUNTS.as_millis() as i64));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rest_grows_until_the_model_answers() {
        let r = Rests::default();
        let minutes = |rest: &Rest| (rest.until - now()) as f64 / 60_000.0;
        let near = |a: f64, b: f64| (a - b).abs() < 0.1;
        // The rest is over, and it refuses again.
        let over = |m: &str| r.resting().get_mut(m).unwrap().until = now() - 1;
        for expected in [1.0, 2.0, 4.0, 8.0, 15.0, 15.0] {
            let rest = r.add("a/m", Why::Limit, "slow down".into(), None);
            assert!(near(minutes(&rest), expected) && !rest.stated, "{expected}: {rest:?}");
            assert_eq!(r.of("a/m"), Some(rest));
            over("a/m");
            assert_eq!(r.of("a/m"), None, "it can be asked again");
        }
        r.answered("a/m");
        assert!(near(minutes(&r.add("a/m", Why::Limit, String::new(), None)), 1.0));
        // Two chats that hear it at the same moment are one refusal, and another reason starts anew.
        assert!(near(minutes(&r.add("a/m", Why::Limit, String::new(), None)), 1.0));
        over("a/m");
        assert!(near(minutes(&r.add("a/m", Why::Down, String::new(), None)), 0.5));
        let named = r.add("a/m", Why::Limit, String::new(), Some(Duration::from_secs(7200)));
        assert!(near(minutes(&named), 120.0) && named.stated);
    }

    #[test]
    fn waking_and_forgetting() {
        let r = Rests::default();
        for m in ["a/1", "a/2", "b/1"] {
            r.add(m, Why::Credit, String::new(), None);
            r.accepts_only(m, 4096);
        }
        let left = || ["a/1", "a/2", "b/1"].map(|m| (r.of(m).is_some(), r.longest_reply(m).is_some()));
        r.wake(Some("a/1"));
        assert_eq!(left(), [(false, false), (true, true), (true, true)]);
        r.keep(|m| m.starts_with("a/"));
        assert_eq!(left(), [(false, false), (true, true), (false, false)]);
        r.wake(None);
        assert_eq!(left(), [(false, false); 3]);
    }
}
