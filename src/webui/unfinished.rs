//! Replies that were cut off, because Noesys was closed or the computer stopped.
//!
//! A chat is saved when a reply ends, and that can take hours. Until then a copy of it is
//! kept at every step, in a folder of the running program. The next start puts what it
//! finds there into the chats. The chat's own file isn't used for that: the page shows it
//! while the reply runs, and after it everything that the reply did.

use super::*;
use anyhow::Context;
use std::fs::File;
use std::path::Path;

/// This program's folder, and a lock that is free again as soon as the program is gone.
static OWN: Mutex<Option<(PathBuf, File)>> = Mutex::new(None);

/// Not in the folder of the chats, which goes into a backup.
fn root() -> PathBuf {
    config::home_dir().join("running")
}

fn new_folder(root: &Path) -> anyhow::Result<(PathBuf, File)> {
    let dir = root.join(crate::providers::new_id("r"));
    std::fs::create_dir_all(root)?;
    // Before the folder, or another Noesys that starts right now would take it for a left one.
    let lock = File::create(dir.with_extension("lock"))?;
    lock.try_lock().context("could not lock the folder for running replies")?;
    std::fs::create_dir(&dir)?;
    Ok((dir, lock))
}

/// The name of this program for `runs`: that of its folder, which is made if need be.
pub fn program() -> Option<String> {
    let mut own = OWN.lock().unwrap_or_else(|e| e.into_inner());
    if own.is_none() {
        *own = new_folder(&root()).ok();
    }
    Some(own.as_ref()?.0.file_name()?.to_str()?.to_string())
}

/// Does the Noesys of this name still run?
pub fn runs(program: &str) -> bool {
    runs_in(&root(), program)
}

fn runs_in(root: &Path, program: &str) -> bool {
    valid_id(program) && locked(&root.join(program).with_extension("lock"))
}

fn locked(lock: &Path) -> bool {
    File::open(lock).is_ok_and(|f| f.try_lock().is_err())
}

/// Keep `chat` as it is in the middle of a reply.
pub fn keep(chat: &ChatFile) -> anyhow::Result<()> {
    program().context("no folder for running replies")?;
    let copy = copy_of(&chat.meta.id).context("no folder for running replies")?;
    config::write_file(&copy, serde_json::to_vec(chat)?)
}

fn copy_in(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.json"))
}

fn copy_of(id: &str) -> Option<PathBuf> {
    OWN.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(dir, _)| copy_in(dir, id))
}

/// The chat itself has everything now, or is gone.
pub fn done(id: &str) {
    if let Some(copy) = copy_of(id) {
        let _ = std::fs::remove_file(copy);
    }
}

/// The chat was renamed or moved while the reply runs. Its file must not look newer than
/// the copy then.
pub fn still_running(id: &str) {
    if let Some(copy) = copy_of(id) {
        let _ = File::options().write(true).open(copy).and_then(|f| f.set_modified(std::time::SystemTime::now()));
    }
}

/// Put what programs that are gone have left into the chats.
pub fn recover() {
    recover_in(&root());
}

fn recover_in(root: &Path) {
    let list = |dir: &Path| std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    for dir in list(root).into_iter().filter(|p| p.is_dir()) {
        let lock = dir.with_extension("lock");
        if locked(&lock) {
            continue; // it still runs
        }
        let mut left = false;
        for copy in list(&dir).into_iter().filter(|p| p.extension().is_some_and(|e| e == "json")) {
            if let Err(e) = put_back(&copy) {
                eprintln!("a reply that was cut off could not be put back into its chat ({}): {e:#}", copy.display());
                left = true;
            }
        }
        // What could not be put back stays for the next start.
        if !left && std::fs::remove_dir_all(&dir).is_ok() {
            let _ = std::fs::remove_file(lock);
        }
    }
}

fn put_back(copy: &Path) -> anyhow::Result<()> {
    let time = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified());
    let cut = time(copy)?;
    // The computer can have stopped while this was written.
    let Ok(mut chat) = serde_json::from_slice::<ChatFile>(&std::fs::read(copy)?) else { return Ok(()) };
    let path = chat_path(&chat.meta.id);
    // Without its file it was deleted. A newer one was saved after the reply, or another
    // Noesys went on with the chat.
    if !valid_id(&chat.meta.id) || !time(&path).is_ok_and(|saved| saved <= cut) {
        return Ok(());
    }
    // The user can have renamed or moved it while the reply ran.
    let saved: ChatFile = serde_json::from_slice(&std::fs::read(&path)?)?;
    let title = if saved.meta.title == NEW_TITLE { chat.meta.title } else { saved.meta.title.clone() };
    let updated = cut.duration_since(std::time::UNIX_EPOCH).map_or(saved.meta.updated, |t| t.as_millis() as i64);
    chat.meta = ChatMeta { title, updated, ..saved.meta };
    let note = Block::Text { text: crate::notes::closed() };
    match chat.messages.last_mut() {
        Some(m) if m.role == Role::User => m.content.push(note),
        _ => chat.messages.push(Message { role: Role::User, content: vec![note] }),
    }
    write_chat(&chat)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_that_was_cut_off_goes_back_into_its_chat() {
        let root = std::env::temp_dir().join(crate::providers::new_id("noesys_test_running"));
        let chat = |id: &str, title: &str, texts: &[&str]| -> ChatFile {
            let meta = json!({"id": id, "title": title, "model": "a/m", "mode": "agent", "cwd": "x", "permission_mode": "ask", "created": 1, "updated": 1});
            ChatFile { messages: texts.iter().map(|t| Message::user_text(*t)).collect(), ..serde_json::from_value(meta).unwrap() }
        };
        let load = |id: &str| serde_json::from_slice::<ChatFile>(&std::fs::read(chat_path(id)).unwrap()).unwrap();
        let texts = |f: &ChatFile| f.messages.iter().map(Message::text).collect::<Vec<_>>();
        let ids: Vec<String> = ["new", "named", "newer", "deleted", "broken", "running"].iter().map(|n| crate::providers::new_id(n)).collect();
        let [new, named, newer, deleted, broken, running] = ids.iter().map(String::as_str).collect::<Vec<_>>()[..] else { unreachable!() };

        for id in [new, broken, running] {
            write_chat(&chat(id, NEW_TITLE, &["before"])).unwrap();
        }
        for id in [named, newer] {
            write_chat(&chat(id, "Mine", &["before"])).unwrap();
        }
        // Two programs: the first one is gone, the other one still runs.
        let (gone, lock) = new_folder(&root).unwrap();
        for id in [new, named, newer, deleted] {
            config::write_file(&copy_in(&gone, id), serde_json::to_vec(&chat(id, "What I wrote", &["what I wrote"])).unwrap()).unwrap();
        }
        std::fs::write(copy_in(&gone, broken), "{\"id\": ").unwrap();
        drop(lock);
        let (other, _lock) = new_folder(&root).unwrap();
        config::write_file(&copy_in(&other, running), serde_json::to_vec(&chat(running, "x", &["x"])).unwrap()).unwrap();
        // Someone went on with this one.
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        File::options().write(true).open(chat_path(newer)).unwrap().set_modified(later).unwrap();

        recover_in(&root);
        for (id, title) in [(new, "What I wrote"), (named, "Mine")] {
            let f = load(id);
            assert_eq!(f.meta.title, title);
            assert!(f.meta.updated > 1);
            let [text] = &texts(&f)[..] else { panic!("{:?}", texts(&f)) };
            assert!(text.starts_with("what I wrote") && text.contains(&crate::notes::closed()), "{text}");
        }
        for id in [newer, broken, running] {
            assert_eq!(texts(&load(id)), ["before"], "{id}");
        }
        assert!(!chat_path(deleted).exists() && !gone.exists() && !gone.with_extension("lock").exists());
        assert!(copy_in(&other, running).exists());
        let _ = std::fs::remove_dir_all(root);
        ids.iter().for_each(|id| drop(std::fs::remove_file(chat_path(id))));
    }
}
