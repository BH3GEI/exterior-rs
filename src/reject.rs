//! `exterior reject`: the topics a topic refuses, one by one (state.json "reject": receiving topic's chat → refused
//! topic's chat → {name, owner, lock, count, since}). A refused topic's `exterior send` fails at the sender with Yao's
//! words (and the rule's new owner, if it has one); the sender itself goes on. The user's own messages are never
//! refused. Taking a rule away needs the user: from an agent only with --approved-by-user, and a rule the user locked
//! (/exterior_reject … --lock in Telegram) only by the user himself in Telegram.
use crate::store;
use serde_json::{json, Value};
use std::sync::Mutex;

/// Read-change-write of the "reject" record, one at a time.
static LOCK: Mutex<()> = Mutex::new(());

fn all() -> Value { let v = store::state("reject"); if v.is_object() { v } else { json!({}) } }

/// The topic's rules: refused topic's chat → {name, owner, lock, count, since}.
pub fn rules(tid: &str) -> serde_json::Map<String, Value> { all()[tid].as_object().cloned().unwrap_or_default() }
pub fn rule(tid: &str, sender: &str) -> Option<Value> { rules(tid).get(sender).cloned() }

/// Refuse one topic (or change its rule: owner and lock as given; count and since stay).
pub fn add(tid: &str, sender: &str, name: &str, owner: &str, lock: bool) {
    let _g = LOCK.lock().unwrap();
    let mut a = all();
    let old = a[tid][sender].clone();
    if !a[tid].is_object() { a[tid] = json!({}); }
    a[tid][sender] = json!({"name": name, "owner": owner, "lock": lock,
        "count": old["count"].as_u64().unwrap_or(0), "since": old["since"].as_u64().unwrap_or_else(store::now)});
    store::set_state("reject", a);
}

/// Take one rule away.
pub fn remove(tid: &str, sender: &str) {
    let _g = LOCK.lock().unwrap();
    let mut a = all();
    let Some(m) = a[tid].as_object_mut() else { return };
    m.remove(sender);
    if m.is_empty() { a.as_object_mut().unwrap().remove(tid); }
    store::set_state("reject", a);
}

/// A message to `tid` from a topic (its name and chat): (chat, rule) when the topic is refused (counted), else None.
pub fn refuses(tid: &str, sender: &[&str]) -> Option<(String, Value)> {
    let rs = rules(tid);
    let (k, r) = rs.iter().find(|(k, r)| sender.iter().any(|s| !s.is_empty() && (*s == k.as_str() || r["name"].as_str() == Some(*s))))?;
    let _g = LOCK.lock().unwrap();
    let mut a = all();
    if a[tid][k].is_object() { a[tid][k]["count"] = json!(a[tid][k]["count"].as_u64().unwrap_or(0) + 1); store::set_state("reject", a); }
    Some((k.clone(), r.clone()))
}

/// What `exterior reject` was given.
#[derive(Debug, PartialEq, Default)]
pub struct Cmd { pub action: String, pub key: String, pub owner: String, pub lock: bool, pub approved: bool, pub recv: Option<String> }

/// `exterior reject add <话题> [--owner 新负责人] [--for 接收话题] [--lock]`, `rm <话题> --approved-by-user`, `list`.
/// The topic is the words before the first flag; a flag's value is every word up to the next flag (names may have spaces).
pub fn parse(what: &str, rest: &str) -> Result<Cmd, String> {
    let usage = || crate::text::REJECT_USAGE.to_string();
    let words: Vec<&str> = what.split_whitespace().chain(rest.split_whitespace()).collect();
    let mut c = Cmd { action: "list".into(), ..Cmd::default() };
    let mut i = 0;
    if let Some(w) = words.first().filter(|w| !w.starts_with("--")) { c.action = w.to_string(); i = 1; }
    if !["add", "rm", "list"].contains(&c.action.as_str()) { return Err(usage()); }
    let mut j = i;
    while j < words.len() && !words[j].starts_with("--") { j += 1; }
    c.key = words[i..j].join(" ");
    i = j;
    while i < words.len() {
        let flag = words[i];
        let mut j = i + 1;
        while j < words.len() && !words[j].starts_with("--") { j += 1; }
        let val = words[i + 1..j].join(" ");
        match flag {
            "--owner" if !val.is_empty() => c.owner = val,
            "--for" if !val.is_empty() => c.recv = Some(val),
            "--lock" if val.is_empty() => c.lock = true,
            "--approved-by-user" if val.is_empty() => c.approved = true,
            _ => return Err(usage()),
        }
        i = j;
    }
    let ok = match c.action.as_str() {
        "add" => !c.key.is_empty() && !c.approved,
        "rm" => !c.key.is_empty() && c.owner.is_empty() && !c.lock,
        _ => c.key.is_empty() && c.owner.is_empty() && !c.lock && !c.approved,
    };
    if !ok { return Err(usage()); }
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        assert_eq!(parse("", "").unwrap().action, "list");
        assert_eq!(parse("list", "--for Polaris A").unwrap().recv.as_deref(), Some("Polaris A"));
        let c = parse("add", "exterior 开发 --owner 新 负责人 --for 收件").unwrap();
        assert_eq!((c.key.as_str(), c.owner.as_str(), c.recv.as_deref(), c.lock), ("exterior 开发", "新 负责人", Some("收件"), false));
        assert!(parse("add", "A --lock").unwrap().lock);
        assert_eq!(parse("rm", "A B --approved-by-user").unwrap(), Cmd { action: "rm".into(), key: "A B".into(), approved: true, ..Cmd::default() });
        assert!(!parse("rm", "A").unwrap().approved);
        // one topic at a time, named: nothing for many at once
        for (w, r) in [("add", ""), ("add", "--all"), ("add", "A --allow B"), ("clear", ""), ("clear", "--approved-by-user"), ("rm", ""),
                       ("rm", "--all --approved-by-user"), ("on", ""), ("add", "A --delegate B"), ("rm", "A --owner B"), ("list", "A")] {
            assert!(parse(w, r).is_err(), "{w} {r}");
        }
    }

    #[test]
    fn records() {
        let _g = store::TEST.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("exterior-reject-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("EXTERIOR_VAR", &dir);
        store::set_state("reject", json!({}));
        assert!(refuses("tgbot:a", &["B", "tgbot:b"]).is_none(), "no rules: everything goes");
        add("tgbot:a", "tgbot:b", "B", "C", false);
        assert_eq!(refuses("tgbot:a", &["B", "tgbot:b"]).map(|r| r.0), Some("tgbot:b".into()));
        assert_eq!(refuses("tgbot:a", &["B 改名了", "tgbot:b"]).map(|r| r.1["owner"].clone()), Some(json!("C")), "by chat after a rename");
        assert!(refuses("tgbot:a", &["D", "tgbot:d"]).is_none(), "only the topic named");
        assert!(refuses("tgbot:x", &["B", "tgbot:b"]).is_none(), "only for the topic that refuses");
        // changed: count and since stay
        add("tgbot:a", "tgbot:b", "B", "", true);
        assert_eq!((rule("tgbot:a", "tgbot:b").unwrap()["count"].clone(), rule("tgbot:a", "tgbot:b").unwrap()["lock"].clone()), (json!(2), json!(true)));
        // kept on disk: what a restart reads
        assert_eq!(store::load(&store::path("state.json"))["reject"]["tgbot:a"]["tgbot:b"]["name"], json!("B"));
        remove("tgbot:a", "tgbot:b");
        assert!(rules("tgbot:a").is_empty() && store::state("reject")["tgbot:a"].is_null());
    }
}
