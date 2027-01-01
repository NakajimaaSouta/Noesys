//! Reminders: a Windows notification shortly before what has a time, and one in the
//! morning about the day. They come from the Noesys that is running (the app or
//! `noesys serve`); no model is involved, and nothing is sent anywhere.

use super::*;
use std::io::Write;
use std::sync::OnceLock;

const EVERY: Duration = Duration::from_secs(20);
/// More at once than this, such as after a holiday, become one notification.
const MAX_AT_ONCE: usize = 3;
/// Tests set this to a file: reminders are written there and never shown.
const TO_FILE: &str = "NOESYS_REMINDERS_TO";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub on: bool,
    /// When the notification about the day comes, "09:00".
    pub at: String,
    /// Minutes before something with a time.
    pub before: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { on: true, at: "09:00".into(), before: 15 }
    }
}

impl Settings {
    pub fn check(mut self) -> Result<Self> {
        let at = NaiveTime::parse_from_str(self.at.trim(), "%H:%M").map_err(|_| anyhow!("`{}` is not a time: write 09:00", self.at))?;
        self.at = at.format("%H:%M").to_string();
        if self.before > 24 * 60 {
            bail!("a reminder can come at most a day ahead");
        }
        Ok(self)
    }
}

/// What was shown already, so that nothing comes twice, also after a restart.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Sent {
    /// The last day with its morning notification.
    day: String,
    /// "p12 2026-12-25T15:00": something that moves is announced again.
    items: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
struct Note {
    title: String,
    body: String,
    /// The item that a click opens; None opens today.
    id: Option<String>,
}

fn names(items: &[&Item]) -> String {
    let mut s = items.iter().take(3).map(|i| i.title.as_str()).collect::<Vec<_>>().join(", ");
    if items.len() > 3 {
        s.push_str(&format!(" and {} more", items.len() - 3));
    }
    s
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// What to show at `now`; it is noted in `sent`.
fn due(s: &Store, sent: &mut Sent, now: NaiveDateTime) -> Vec<Note> {
    let set = &s.reminders;
    if !set.on {
        return vec![];
    }
    let now_day = now.format(DAY).to_string();
    let yesterday = (now - chrono::Duration::days(1)).format(DAY).to_string();
    sent.items.retain(|k| k.split(' ').nth(1).is_some_and(|w| day(w) >= yesterday.as_str()));
    // A reminder comes at most a day ahead.
    let soon = (now + chrono::Duration::days(2)).format(DAY).to_string();
    let live: Vec<Item> = s
        .items
        .iter()
        .filter(|i| i.deleted.is_none() && (i.kind == Kind::Event || i.open()))
        .flat_map(|i| if i.kind == Kind::Event && i.repeat.is_some() { i.occurrences(&yesterday, Some(&soon), 10) } else { vec![i.clone()] })
        .collect();

    let mut timed: Vec<(&Item, Note)> = vec![];
    for i in &live {
        let Some(when) = i.when.as_deref().filter(|w| has_time(w)) else { continue };
        let Some(at) = moment(when) else { continue };
        let changed = chrono::DateTime::from_timestamp_millis(i.updated).map(|t| t.with_timezone(&chrono::Local).naive_local()).unwrap_or_default();
        if changed >= at {
            continue; // written down afterwards
        }
        let early = at - chrono::Duration::minutes(set.before.into());
        // Who adds something for in five minutes knows; they hear when it is time.
        let from = if changed > early { at } else { early };
        // Late, because the computer was off: a task still matters, an event only while it is on.
        let until = match (i.kind, i.end.as_deref().and_then(moment)) {
            (Kind::Task, _) => at + chrono::Duration::hours(12),
            (Kind::Event, Some(end)) => end.min(at + chrono::Duration::hours(1)),
            (Kind::Event, None) => at + chrono::Duration::minutes(10),
        };
        let key = format!("{} {when}", i.id);
        if now < from || now > until.max(at + chrono::Duration::minutes(1)) || sent.items.contains(&key) {
            continue;
        }
        sent.items.push(key);
        let (clock, task) = (at.format("%H:%M"), i.kind == Kind::Task);
        let left = (at - now).num_seconds();
        let body = if left > 0 {
            let m = (left + 59) / 60;
            let left = if m % 60 == 0 { plural(m as usize / 60, "hour") } else { plural(m as usize, "minute") };
            format!("{} in {left}, at {clock}", if task { "Due" } else { "Starts" })
        } else if left > -60 {
            format!("{} now", if task { "Due" } else { "Starts" })
        } else {
            format!("{} at {clock}", if task { "Was due" } else { "Started" })
        };
        timed.push((i, Note { title: i.title.clone(), body, id: Some(i.id.clone()) }));
    }
    let mut notes: Vec<Note> = if timed.len() > MAX_AT_ONCE {
        let items: Vec<&Item> = timed.iter().map(|t| t.0).collect();
        vec![Note { title: plural(items.len(), "reminder"), body: names(&items), id: None }]
    } else {
        timed.into_iter().map(|t| t.1).collect()
    };

    let morning = NaiveTime::parse_from_str(&set.at, "%H:%M").unwrap_or_default();
    if now.time() >= morning && sent.day != now_day {
        sent.day = now_day.clone();
        let today: Vec<&Item> = live.iter().filter(|i| i.when.as_deref() == Some(now_day.as_str())).collect();
        let late: Vec<&Item> = live.iter().filter(|i| i.kind == Kind::Task && i.when.as_deref().is_some_and(|w| day(w) < now_day.as_str())).collect();
        let overdue = if late.is_empty() { String::new() } else { format!(" · {} overdue", late.len()) };
        let note = |title: String, body: String, items: &[&Item]| Note { title, body, id: (items.len() == 1).then(|| items[0].id.clone()) };
        match today.as_slice() {
            [] if late.is_empty() => {}
            [] => notes.push(note(plural(late.len(), "overdue task"), names(&late), &late)),
            [one] => notes.push(note(one.title.clone(), format!("{}{overdue}", if one.kind == Kind::Task { "Due today" } else { "Today" }), &today)),
            _ => {
                let title = if today.iter().all(|i| i.kind == Kind::Task) { format!("{} tasks due today", today.len()) } else { format!("{} things today", today.len()) };
                notes.push(note(title, format!("{}{overdue}", names(&today)), &today));
            }
        }
    }
    notes
}

// ---------------------------------------------------------------- running

static CLICK: OnceLock<Box<dyn Fn(&str) + Send + Sync>> = OnceLock::new();

/// What a click on a notification does; it gets the page to open, "#/planner/item/p12".
pub fn on_click(f: impl Fn(&str) + Send + Sync + 'static) {
    let _ = CLICK.set(Box::new(f));
}

/// Can this computer show them?
pub fn available() -> bool {
    cfg!(windows) || std::env::var_os(TO_FILE).is_some()
}

/// Keep reminding for as long as this Noesys runs.
pub fn start() {
    if available() {
        let _ = std::thread::Builder::new().name("reminders".into()).spawn(keep_reminding);
    }
}

fn keep_reminding() {
    let home = crate::config::home_dir();
    let state = home.join("planner-reminders.json");
    // Only one Noesys reminds. When it ends, however that happens, the next one takes over.
    let _lock = loop {
        let file = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(home.join("planner-reminders.lock"));
        match file {
            Ok(f) if f.try_lock().is_ok() => break f,
            _ => std::thread::sleep(EVERY),
        }
    };
    let mut sent: Sent = std::fs::read(&state).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    loop {
        if let Ok(s) = read() {
            let before = serde_json::to_vec(&sent).unwrap_or_default();
            let notes = due(&s, &mut sent, chrono::Local::now().naive_local());
            let after = serde_json::to_vec(&sent).unwrap_or_default();
            // Noted first: better one reminder lost than the same one again and again.
            if before != after {
                if let Err(e) = crate::config::write_file(&state, after) {
                    eprintln!("could not save {}: {e:#}", state.display());
                }
            }
            for n in &notes {
                if let Err(e) = show(n) {
                    eprintln!("could not show a reminder: {e:#}");
                }
            }
        }
        std::thread::sleep(EVERY);
    }
}

/// Show one now, to see what they look like and whether Windows lets them through.
pub fn test() -> Result<()> {
    show(&Note { title: "Reminders work".into(), body: "This is how Noesys reminds you of tasks and events.".into(), id: None })
}

fn show(n: &Note) -> Result<()> {
    if let Some(path) = std::env::var_os(TO_FILE) {
        let mut f = std::fs::OpenOptions::new().append(true).create(true).open(path)?;
        return Ok(writeln!(f, "{}", serde_json::to_string(n)?)?);
    }
    toast(n)
}

#[cfg(not(windows))]
fn toast(_: &Note) -> Result<()> {
    bail!("reminders are only made for Windows so far")
}

#[cfg(windows)]
fn xml(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The name Windows knows the notifications by; the uninstaller removes it.
#[cfg(windows)]
const APP_ID: &str = "Noesys.Planner";

/// Tell Windows the name and icon to show: a program that isn't from the Store has none.
#[cfg(windows)]
fn register() -> Result<()> {
    use windows::core::HSTRING;
    use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
    let icon = crate::config::home_dir().join("desktop").join("icon.png");
    crate::config::write_file(&icon, include_bytes!("../webui/icon.png"))?;
    let key = HSTRING::from(format!(r"Software\Classes\AppUserModelId\{APP_ID}"));
    for (name, value) in [("DisplayName", "Noesys".to_string()), ("IconUri", icon.display().to_string())] {
        let value: Vec<u16> = value.encode_utf16().chain([0]).collect();
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &key, &HSTRING::from(name), REG_SZ.0, Some(value.as_ptr().cast()), (value.len() * 2) as u32) }.ok()?;
    }
    Ok(())
}

#[cfg(windows)]
fn toast(n: &Note) -> Result<()> {
    use windows::core::{IInspectable, HSTRING};
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::UI::Notifications::{NotificationSetting, ToastNotification, ToastNotificationManager};
    static REGISTERED: OnceLock<()> = OnceLock::new();
    /// A click is only heard while the notification is kept.
    static SHOWN: Mutex<Vec<ToastNotification>> = Mutex::new(vec![]);

    if REGISTERED.get().is_none() {
        register().context("could not register the notifications")?;
        let _ = REGISTERED.set(());
    }
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(format!(
        r#"<toast><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text></binding></visual></toast>"#,
        xml(&n.title),
        xml(&n.body)
    )))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    let page = n.id.as_ref().map_or("#/planner".to_string(), |id| format!("#/planner/item/{id}"));
    toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(move |_, _| {
        if let Some(f) = CLICK.get() {
            f(&page);
        }
        Ok(())
    }))?;
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))?;
    // Before the first one Windows doesn't know the name yet: that is no "off".
    if notifier.Setting().is_ok_and(|s| s != NotificationSetting::Enabled) {
        bail!("Windows has notifications turned off, for Noesys or for all apps: see Windows Settings → System → Notifications");
    }
    notifier.Show(&toast)?;
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    if shown.len() >= 30 {
        shown.remove(0);
    }
    shown.push(toast);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::store;
    use super::*;
    use serde_json::json;

    fn at(s: &str) -> NaiveDateTime {
        moment(s).unwrap()
    }

    /// A store whose items were all last changed at `changed`.
    fn made(changed: &str, items: &[serde_json::Value]) -> Store {
        let mut s = store(items);
        for i in &mut s.items {
            i.updated = at(changed).and_local_timezone(chrono::Local).unwrap().timestamp_millis();
        }
        s
    }

    fn texts(s: &Store, sent: &mut Sent, now: &str) -> Vec<String> {
        due(s, sent, at(now)).into_iter().map(|n| format!("{} | {}", n.title, n.body)).collect()
    }

    /// The morning notification of that day has been.
    fn after_morning(day: &str) -> Sent {
        Sent { day: day.into(), items: vec![] }
    }

    #[test]
    fn what_repeats_is_announced_each_time() {
        let s = made("2026-12-01", &[json!({"kind": "event", "title": "Standup", "when": "2026-12-21T09:00", "repeat": "weekly", "skip": ["2026-12-28"]})]);
        let mut sent = after_morning("2027-01-04");
        assert_eq!(texts(&s, &mut sent, "2027-01-04T08:50"), ["Standup | Starts in 10 minutes, at 09:00"]);
        assert!(texts(&s, &mut sent, "2027-01-04T08:55").is_empty());
        assert_eq!(texts(&s, &mut after_morning("2027-01-11"), "2027-01-11T08:50").len(), 1);
        for now in ["2026-12-28T08:50", "2027-01-05T08:50"] {
            assert!(texts(&s, &mut after_morning(&now[..10]), now).is_empty(), "{now}");
        }
    }

    #[test]
    fn what_has_a_time_is_announced_once_before_it() {
        let mut s = made("2026-12-01", &[
            json!({"kind": "event", "title": "Dentist", "when": "2026-12-26T15:00", "end": "2026-12-26T15:45"}),
            json!({"title": "Call", "when": "2026-12-26T15:05"}),
            json!({"title": "Finished", "when": "2026-12-26T15:00", "status": "done"}),
        ]);
        let mut sent = after_morning("2026-12-26");
        assert!(texts(&s, &mut sent, "2026-12-26T14:44").is_empty());
        assert_eq!(texts(&s, &mut sent, "2026-12-26T14:45"), ["Dentist | Starts in 15 minutes, at 15:00"]);
        assert_eq!(texts(&s, &mut sent, "2026-12-26T14:50"), ["Call | Due in 15 minutes, at 15:05"]);
        assert!(texts(&s, &mut sent, "2026-12-26T15:00").is_empty());
        // Moved: announced for the new time.
        s.items[0].when = Some("2026-12-26T17:00".into());
        s.items[0].end = None;
        assert_eq!(texts(&s, &mut sent, "2026-12-26T16:59"), ["Dentist | Starts in 1 minute, at 17:00"]);
        // In the trash, or turned off: nothing.
        let mut fresh = after_morning("2026-12-26");
        s.items[0].deleted = Some(1);
        s.items[1].status = Status::Done;
        assert!(texts(&s, &mut fresh, "2026-12-26T16:59").is_empty());
        s.items[0].deleted = None;
        s.reminders.on = false;
        assert!(texts(&s, &mut fresh, "2026-12-26T16:59").is_empty());
    }

    #[test]
    fn late_and_last_minute() {
        let items = [
            json!({"kind": "event", "title": "Short", "when": "2026-12-26T10:00", "end": "2026-12-26T10:30"}),
            json!({"title": "Report", "when": "2026-12-26T10:00"}),
        ];
        // The computer was off until noon: the task still matters, the event is over.
        let s = made("2026-12-01", &items);
        assert_eq!(texts(&s, &mut after_morning("2026-12-26"), "2026-12-26T12:00"), ["Report | Was due at 10:00"]);
        assert_eq!(texts(&s, &mut after_morning("2026-12-26"), "2026-12-26T10:20").len(), 2);
        // Added five minutes ahead: not at once, but when it is time. Written down afterwards: never.
        let s = made("2026-12-26T09:55", &items);
        let mut sent = after_morning("2026-12-26");
        assert!(texts(&s, &mut sent, "2026-12-26T09:56").is_empty());
        assert_eq!(texts(&s, &mut sent, "2026-12-26T10:00"), ["Short | Starts now", "Report | Due now"]);
        assert!(texts(&made("2026-12-26T11:00", &items), &mut after_morning("2026-12-26"), "2026-12-26T11:01").is_empty());
        // Across midnight, and many at once.
        let s = made("2026-12-01", &[json!({"title": "Early", "when": "2026-12-27T00:05"})]);
        assert_eq!(texts(&s, &mut after_morning("2026-12-26"), "2026-12-26T23:50"), ["Early | Due in 15 minutes, at 00:05"]);
        let many: Vec<_> = (1..=5).map(|n| json!({"title": format!("T{n}"), "when": "2026-12-26T10:00"})).collect();
        assert_eq!(texts(&made("2026-12-01", &many), &mut after_morning("2026-12-26"), "2026-12-26T10:00"), ["5 reminders | T1, T2, T3 and 2 more"]);
    }

    #[test]
    fn the_morning_says_what_the_day_holds() {
        let s = made("2026-12-01", &[
            json!({"title": "Pay rent", "when": "2026-12-26"}),
            json!({"kind": "event", "title": "Fair", "when": "2026-12-26", "end": "2026-12-28"}),
            json!({"title": "Tax", "when": "2026-12-20"}),
            json!({"title": "Oven", "when": "2026-12-27"}),
            json!({"title": "Loose"}),
        ]);
        let mut sent = Sent::default();
        assert!(texts(&s, &mut sent, "2026-12-26T08:59").is_empty());
        assert_eq!(texts(&s, &mut sent, "2026-12-26T09:00"), ["2 things today | Pay rent, Fair · 1 overdue"]);
        assert!(texts(&s, &mut sent, "2026-12-26T18:00").is_empty());
        assert_eq!(texts(&s, &mut sent, "2026-12-27T11:00"), ["Oven | Due today · 2 overdue"]);
        assert_eq!(texts(&s, &mut sent, "2026-12-28T11:00"), ["3 overdue tasks | Pay rent, Tax, Oven"]);
        // Nothing in the morning: what is added later for the same day doesn't pop up at once.
        let mut sent = Sent::default();
        assert!(texts(&store(&[]), &mut sent, "2026-12-26T09:00").is_empty());
        assert!(texts(&s, &mut sent, "2026-12-26T10:00").is_empty());
    }

    #[test]
    fn settings_are_checked() {
        let set = |at: &str, before| Settings { on: true, at: at.into(), before }.check();
        assert_eq!(set("7:5", 0).unwrap().at, "07:05");
        assert!(set("25:00", 5).is_err() && set("", 5).is_err() && set("09:00", 1441).is_err());
        // A planner from before reminders gets the usual ones.
        assert_eq!(serde_json::from_str::<Store>("{}").unwrap().reminders, Settings::default());
    }
}
