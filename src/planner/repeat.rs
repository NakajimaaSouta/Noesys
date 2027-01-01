//! What repeats. An event stays one item and is on every one of its days; a task has one
//! due date, and goes to the next one when it is done.

use super::*;
use chrono::{Datelike, Days, Months};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Repeat {
    Daily,
    /// Monday to Friday.
    Weekdays,
    Weekly,
    Biweekly,
    Monthly,
    Yearly,
}

pub const NAMES: [&str; 7] = ["none", "daily", "weekdays", "weekly", "biweekly", "monthly", "yearly"];

impl Repeat {
    /// None for "none" and "".
    fn parse(s: &str) -> Result<Option<Repeat>> {
        let s = s.trim().to_lowercase();
        if s.is_empty() || s == "none" {
            return Ok(None);
        }
        let known = serde_json::from_value(serde_json::Value::String(s.clone()));
        known.map(Some).map_err(|_| anyhow!("`{s}` is not one of: {}", NAMES.join(", ")))
    }

    pub fn words(self) -> &'static str {
        match self {
            Repeat::Daily => "every day",
            Repeat::Weekdays => "Monday to Friday",
            Repeat::Weekly => "every week",
            Repeat::Biweekly => "every 2 weeks",
            Repeat::Monthly => "every month",
            Repeat::Yearly => "every year",
        }
    }

    /// The shortest time between two of its days.
    fn days(self) -> i64 {
        match self {
            Repeat::Daily | Repeat::Weekdays => 1,
            Repeat::Weekly => 7,
            Repeat::Biweekly => 14,
            Repeat::Monthly => 28,
            Repeat::Yearly => 365,
        }
    }

    /// Day `n`, counted from `first`. The 31st of a month without one is its last day.
    fn nth(self, first: NaiveDate, n: u32) -> Option<NaiveDate> {
        match self {
            Repeat::Monthly => first.checked_add_months(Months::new(n)),
            Repeat::Yearly => first.checked_add_months(Months::new(n.checked_mul(12)?)),
            Repeat::Weekdays => {
                let at = first.weekday().num_days_from_monday() + n;
                let monday = first.checked_sub_days(Days::new(first.weekday().num_days_from_monday().into()))?;
                monday.checked_add_days(Days::new(u64::from(at / 5 * 7 + at % 5)))
            }
            _ => first.checked_add_days(Days::new(self.days() as u64 * u64::from(n))),
        }
    }

    /// Its days from `from` on, without end.
    fn from(self, first: NaiveDate, from: NaiveDate) -> impl Iterator<Item = NaiveDate> {
        let apart = (from - first).num_days().max(0);
        // At or a little before the one that is looked for.
        let near = match self {
            Repeat::Weekdays => apart / 7 * 5,
            Repeat::Monthly => apart / 31,
            Repeat::Yearly => apart / 366,
            _ => apart / self.days(),
        };
        (near as u32..).map_while(move |n| self.nth(first, n)).skip_while(move |d| *d < from)
    }
}

fn date(when: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(day(when), DAY).ok()
}

/// `when`, `days` later, with the same time.
fn later(when: &str, days: i64) -> Option<String> {
    let d = date(when)?.checked_add_signed(chrono::Duration::try_days(days)?)?;
    Some(format!("{}{}", d.format(DAY), &when[day(when).len()..]))
}

impl Item {
    /// The days on which it starts, from `from` on.
    fn starts(&self, from: NaiveDate) -> Box<dyn Iterator<Item = NaiveDate> + '_> {
        let first = self.since.as_deref().or(self.when.as_deref()).and_then(date);
        let (Some(repeat), Some(first)) = (self.repeat, first) else { return Box::new(std::iter::empty()) };
        let until = self.until.as_deref().and_then(date).unwrap_or(NaiveDate::MAX);
        Box::new(repeat.from(first, from).take_while(move |d| *d <= until).filter(|d| !self.skip.contains(&d.format(DAY).to_string())))
    }

    /// A repeating event as it is on each of its days that touch `from` to `to`, at most `max`.
    pub fn occurrences(&self, from: &str, to: Option<&str>, max: usize) -> Vec<Item> {
        let (Some(when), Some(from)) = (&self.when, date(from)) else { return Vec::new() };
        let Some(first) = date(when) else { return Vec::new() };
        let long = self.end.as_deref().and_then(date).map_or(0, |e| (e - first).num_days());
        let to = to.and_then(date).unwrap_or(NaiveDate::MAX);
        let on = |d: NaiveDate| {
            let moved = later(when, (d - first).num_days())?;
            let end = self.end.as_ref().and_then(|e| moved_end(when, &moved, e));
            Some(Item { when: Some(moved), end, ..self.clone() })
        };
        self.starts(from - chrono::Duration::days(long)).take_while(|d| *d <= to).filter_map(on).take(max).collect()
    }

    /// Check and apply what `f` says about repeating. `was`: the date before.
    pub fn apply_repeat(&mut self, f: &Fields, was: Option<&str>, today: &str) -> Result<()> {
        if let Some(r) = &f.repeat {
            let new = Repeat::parse(r)?;
            if new != self.repeat {
                self.since = None;
            }
            self.repeat = new;
        }
        if let Some(u) = &f.until {
            self.until = clean_when(u)?.map(|u| day(&u).to_string());
        }
        if self.repeat.is_some() && self.when.is_none() {
            if f.repeat.is_some() {
                bail!("what repeats needs a date (`when`)");
            }
            self.repeat = None; // the date was taken away
            self.until = None;
        }
        let (Some(repeat), Some(when)) = (self.repeat, self.when.clone()) else {
            if self.until.is_some() && f.until.is_some() || !f.skip.is_empty() {
                bail!("it doesn't repeat; set `repeat` first");
            }
            (self.until, self.since) = (None, None);
            self.skip.clear();
            return Ok(());
        };
        let moved = was.and_then(date).zip(date(&when)).map_or(0, |(a, b)| (b - a).num_days());
        if moved != 0 {
            self.since = None;
            self.skip = self.skip.iter().filter_map(|s| later(s, moved)).collect();
        }
        let first = self.since.get_or_insert_with(|| day(&when).to_string()).clone();
        if repeat == Repeat::Weekdays && date(&first).is_some_and(|d| d.weekday().num_days_from_monday() > 4) {
            bail!("{} is not a day from Monday to Friday; choose another date first", shown(&first));
        }
        if self.until.as_deref().is_some_and(|u| u < day(&when)) {
            bail!("it would stop repeating ({}) before it starts ({})", shown(self.until.as_deref().unwrap_or("")), shown(&when));
        }
        if self.kind == Kind::Task {
            if !f.skip.is_empty() {
                bail!("only an event can skip a day; a task goes to its next date when it is done");
            }
            self.skip.clear();
            if f.status == Some(Status::Done) {
                self.go_on(&when, today);
            }
            return Ok(());
        }
        if let (Some(from), Some(to)) = (moment(&when), self.end.as_deref().and_then(moment)) {
            let long = to - from + if has_time(&when) { chrono::Duration::zero() } else { chrono::Duration::days(1) };
            if long > chrono::Duration::days(repeat.days()) {
                bail!("the event takes longer than the time until it repeats");
            }
        }
        self.skip.retain(|s| !f.unskip.iter().any(|u| day(u.trim()) == s));
        for s in &f.skip {
            let s = clean_when(s)?.map(|s| day(&s).to_string()).unwrap_or_default();
            if date(&s).and_then(|d| self.starts(d).next()).is_none_or(|d| d.format(DAY).to_string() != s) {
                bail!("the event doesn't start on {}", shown(&s));
            }
            self.skip.push(s);
        }
        self.skip.sort();
        if date(&first).and_then(|d| self.starts(d).next()).is_none() {
            bail!("there would be no day left; delete the event instead");
        }
        Ok(())
    }

    /// A task that repeats was done: it is open again for its next date. After its last one
    /// it stays done.
    fn go_on(&mut self, when: &str, today: &str) {
        let Some(due) = date(when) else { return };
        let from = due.succ_opt().into_iter().chain(date(today)).max().unwrap_or(due);
        let Some(next) = self.starts(from).next() else { return };
        let days = (next - due).num_days();
        self.when = later(when, days);
        self.start = self.start.as_deref().and_then(|s| later(s, days));
        self.status = Status::Todo;
        self.subtasks.iter_mut().for_each(|s| s.done = false);
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{fields, store};
    use super::*;
    use serde_json::json;

    fn days(v: serde_json::Value, from: &str, to: &str) -> Vec<String> {
        let s = store(&[v]);
        s.items[0].occurrences(from, Some(to), 100).into_iter().map(|i| [i.when.unwrap(), i.end.unwrap_or_default()].join(" ").trim().to_string()).collect()
    }

    #[test]
    fn days_of_an_event() {
        let on = |repeat: &str, when: &str, from: &str, to: &str| days(json!({"kind": "event", "title": "x", "when": when, "repeat": repeat}), from, to);
        assert_eq!(on("weekly", "2027-01-04T09:00", "2027-01-05", "2027-01-20"), ["2027-01-11T09:00", "2027-01-18T09:00"]);
        assert_eq!(on("weekly", "2027-01-04", "2026-01-01", "2027-01-04"), ["2027-01-04"], "never before it starts");
        assert_eq!(on("biweekly", "2027-01-04", "2027-01-05", "2027-02-02"), ["2027-01-18", "2027-02-01"]);
        assert_eq!(on("weekdays", "2027-01-06", "2027-01-07", "2027-01-12"), ["2027-01-07", "2027-01-08", "2027-01-11", "2027-01-12"]);
        assert_eq!(on("weekdays", "2027-01-08", "2030-06-08", "2030-06-11"), ["2030-06-10", "2030-06-11"]);
        assert_eq!(on("monthly", "2027-01-31", "2027-02-01", "2027-04-30"), ["2027-02-28", "2027-03-31", "2027-04-30"]);
        assert_eq!(on("yearly", "2024-02-29", "2027-01-01", "2028-12-31"), ["2027-02-28", "2028-02-29"]);
        assert_eq!(on("daily", "2000-01-01", "2027-01-01", "2027-01-02"), ["2027-01-01", "2027-01-02"]);
        // One that began the day before still is on.
        let night = json!({"kind": "event", "title": "x", "when": "2027-01-04T22:00", "end": "2027-01-05T06:00", "repeat": "weekly"});
        assert_eq!(days(night, "2027-01-12", "2027-01-12"), ["2027-01-11T22:00 2027-01-12T06:00"]);
        let some = json!({"kind": "event", "title": "x", "when": "2027-01-04", "repeat": "weekly", "until": "2027-01-25", "skip": ["2027-01-11"]});
        assert_eq!(days(some, "2027-01-01", "2027-12-31"), ["2027-01-04", "2027-01-18", "2027-01-25"]);
    }

    #[test]
    fn a_done_task_goes_on() {
        let mut s = store(&[json!({"title": "Rent", "when": "2027-01-31", "start": "2027-01-29", "repeat": "monthly", "until": "2027-03-31", "add_subtasks": ["Pay"]})]);
        let i = &mut s.items[0];
        i.subtasks[0].done = true;
        let done = fields(json!({"status": "done"}));
        let tick = |i: &mut Item, today: &str| {
            i.status = Status::Done;
            let was = i.when.clone();
            i.apply_repeat(&done, was.as_deref(), today).unwrap();
            (i.when.clone().unwrap(), i.status)
        };
        assert_eq!(tick(i, "2027-01-30"), ("2027-02-28".into(), Status::Todo));
        assert_eq!((i.start.as_deref(), i.subtasks[0].done), (Some("2027-02-26"), false));
        assert_eq!(tick(i, "2027-03-02"), ("2027-03-31".into(), Status::Todo), "the 31st again, not the 28th");
        assert_eq!(tick(i, "2027-03-31"), ("2027-03-31".into(), Status::Done), "that was the last one");

        let mut s = store(&[json!({"title": "Water", "when": "2027-01-01T08:00", "repeat": "daily"})]);
        assert_eq!(tick(&mut s.items[0], "2027-01-09"), ("2027-01-09T08:00".into(), Status::Todo), "missed days don't pile up");
    }

    #[test]
    fn changes_are_checked() {
        let mut s = store(&[json!({"kind": "event", "title": "x", "when": "2027-01-04", "repeat": "weekly", "until": "2027-01-18"}), json!({"title": "t", "when": "2027-01-04"})]);
        let mut set = |id: &str, v| edit_in(&mut s, id, &fields(v), "user").map(|c| c.after).map_err(|e| e.to_string());
        for (id, v, why) in [
            ("p1", json!({"repeat": "hourly"}), "is not one of"),
            ("p1", json!({"skip": ["2027-01-05"]}), "doesn't start on Tue"),
            ("p1", json!({"skip": ["2027-01-04", "2027-01-11", "2027-01-18"]}), "no day left"),
            ("p1", json!({"until": "2027-01-03"}), "before it starts"),
            ("p1", json!({"end": "2027-01-11"}), "takes longer"),
            ("p1", json!({"when": "2027-01-09", "repeat": "weekdays"}), "Monday to Friday"),
            ("p2", json!({"until": "2027-02-01"}), "doesn't repeat"),
            ("p2", json!({"repeat": "daily", "when": ""}), "needs a date"),
            ("p2", json!({"repeat": "daily", "skip": ["2027-01-05"]}), "only an event"),
        ] {
            let e = set(id, v.clone()).unwrap_err();
            assert!(e.contains(why), "{v}: {e}");
        }
        assert_eq!(set("p1", json!({"skip": ["2027-01-11"]})).unwrap().skip, ["2027-01-11"]);
        // Moved by a day: so are the days that it skips.
        let moved = set("p1", json!({"when": "2027-01-05"})).unwrap();
        assert_eq!((moved.skip.join(","), moved.since.as_deref()), ("2027-01-12".into(), Some("2027-01-05")));
        assert!(set("p1", json!({"unskip": ["2027-01-12"]})).unwrap().skip.is_empty());
        let once = set("p1", json!({"repeat": "none"})).unwrap();
        assert_eq!((once.repeat, once.until, once.since), (None, None, None));
        set("p2", json!({"repeat": "daily"})).unwrap();
        assert_eq!(set("p2", json!({"when": ""})).unwrap().repeat, None);
    }
}
