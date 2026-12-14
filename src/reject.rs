//! `exterior reject`: a topic keeps a list of senders it refuses (state.json "reject": receiving topic → sender key →
//! rule). A sender key is another topic's name, a watched chat's id, or "all" (every other topic, every watched chat
//! and the schedules, but for the rule's allow list). A refused `exterior send` fails at the sender with Yao's words
//! (and the rule's new owner, if it has one); the sender itself goes on. A refused watched message or schedule does
//! not reach the topic. The user's own messages are never refused.
//! Taking a rule away needs the user: from an agent only with --approved-by-user, and a rule the user locked
//! (/exterior_reject … --lock in Telegram) only by the user himself in Telegram.
use crate::store;
use serde_json::{json, Value};
use std::sync::Mutex;

/// Read-change-write of the "reject" record, one at a time.
static LOCK: Mutex<()> = Mutex::new(());
pub const ALL: &str = "all";
/// The sender key of the schedules (for an allow list).
pub const SCHEDULE: &str = "schedule";

fn all() -> Value { let v = store::state("reject"); if v.is_object() { v } else { json!({}) } }

/// The topic's rules: sender key → {owner, allow, lock, chat, count, since}.
pub fn rules(tid: &str) -> serde_json::Map<String, Value> { all()[tid].as_object().cloned().unwrap_or_default() }

/// Add a rule (or change it: owner, allow and lock as given; count and since stay).
pub fn add(tid: &str, key: &str, chat: &str, owner: &str, allow: &[String], lock: bool) -> Value {
    let _g = LOCK.lock().unwrap();
    let mut a = all();
    let old = a[tid][key].clone();
    let r = json!({"owner": owner, "allow": allow, "lock": lock, "chat": chat,
        "count": old["count"].as_u64().unwrap_or(0), "since": old["since"].as_u64().unwrap_or_else(store::now)});
    if !a[tid].is_object() { a[tid] = json!({}); }
    a[tid][key] = r.clone();
    store::set_state("reject", a);
    r
}

/// Take rules away (all of them when `key` is None); `user`: the user himself, who may take locked ones too.
/// (taken, kept because locked)
pub fn remove(tid: &str, key: Option<&str>, user: bool) -> (Vec<String>, Vec<String>) {
    let _g = LOCK.lock().unwrap();
    let mut a = all();
    let Some(m) = a[tid].as_object_mut() else { return (vec![], vec![]) };
    let keys: Vec<String> = m.keys().filter(|k| key.is_none_or(|w| *k == w || m[*k]["chat"] == w)).cloned().collect();
    let (mut gone, mut kept) = (vec![], vec![]);
    for k in keys {
        if m[&k]["lock"] == true && !user { kept.push(k); } else { m.remove(&k); gone.push(k); }
    }
    if m.is_empty() { a.as_object_mut().unwrap().remove(tid); }
    store::set_state("reject", a);
    (gone, kept)
}

/// A message to `tid` from a sender known by these keys (a topic's name and chat; a watched chat's id and name;
/// SCHEDULE): the rule that refuses it (counted), or None. A rule for the sender itself first, else "all" unless
/// its allow list names the sender.
pub fn refuses(tid: &str, sender: &[&str]) -> Option<(String, Value)> {
    if sender.contains(&tid) { return None; }
    let rs = rules(tid);
    let is = |k: &str, r: &Value| sender.iter().any(|s| !s.is_empty() && (s.trim() == k || r["chat"].as_str() == Some(s.trim())));
    let hit = rs.iter().find(|(k, r)| k.as_str() != ALL && is(k, r)).map(|(k, r)| (k.clone(), r.clone()))
        .or_else(|| rs.get(ALL).filter(|r| !r["allow"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).any(|x| sender.iter().any(|s| s.trim() == x.trim())))
            .map(|r| (ALL.to_string(), r.clone())))?;
    let _g = LOCK.lock().unwrap();
    let mut a = all();
    if a[tid][&hit.0].is_object() { a[tid][&hit.0]["count"] = json!(a[tid][&hit.0]["count"].as_u64().unwrap_or(0) + 1); store::set_state("reject", a); }
    Some(hit)
}

/// What `exterior reject` was given.
#[derive(Debug, PartialEq, Default)]
pub struct Cmd { pub action: String, pub key: String, pub owner: String, pub allow: Vec<String>, pub lock: bool, pub approved: bool, pub recv: Option<String> }

/// `exterior reject add <话题或会话> | --all [--allow a,b] [--owner 新负责人] [--for 接收话题] [--lock]`,
/// `rm <话题或会话> --approved-by-user`, `clear --approved-by-user`, `list`. A flag's value is every word up to the
/// next flag (names may have spaces); allow names are split at commas.
pub fn parse(what: &str, rest: &str) -> Result<Cmd, String> {
    let usage = || crate::text::REJECT_USAGE.to_string();
    let words: Vec<&str> = what.split_whitespace().chain(rest.split_whitespace()).collect();
    let mut c = Cmd { action: "list".into(), ..Cmd::default() };
    let mut i = 0;
    if let Some(w) = words.first().filter(|w| !w.starts_with("--")) { c.action = w.to_string(); i = 1; }
    if !["add", "rm", "clear", "list"].contains(&c.action.as_str()) { return Err(usage()); }
    // the sender key: the words before the first flag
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
            "--all" if val.is_empty() && c.key.is_empty() => c.key = ALL.into(),
            "--owner" | "--delegate" | "--redirect" if !val.is_empty() => c.owner = val,
            "--allow" => c.allow = val.split([',', '，', '、']).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
            "--for" if !val.is_empty() => c.recv = Some(val),
            "--lock" if val.is_empty() => c.lock = true,
            "--approved-by-user" if val.is_empty() => c.approved = true,
            _ => return Err(usage()),
        }
        i = j;
    }
    let ok = match c.action.as_str() {
        "add" => !c.key.is_empty() && (c.allow.is_empty() || c.key == ALL),
        "rm" => !c.key.is_empty() && c.owner.is_empty() && c.allow.is_empty() && !c.lock,
        _ => c.key.is_empty() && c.owner.is_empty() && c.allow.is_empty() && !c.lock,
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
        let c = parse("add", "--all --allow wxbrief,exterior 开发，B --delegate X --lock").unwrap();
        assert_eq!((c.key.as_str(), c.allow.clone(), c.owner.as_str(), c.lock), (ALL, vec!["wxbrief".to_string(), "exterior 开发".into(), "B".into()], "X", true));
        assert_eq!(parse("add", "--redirect Y abc").unwrap_err(), crate::text::REJECT_USAGE, "the key comes first");
        assert_eq!(parse("rm", "A B --approved-by-user").unwrap(), Cmd { action: "rm".into(), key: "A B".into(), approved: true, ..Cmd::default() });
        assert!(parse("clear", "--approved-by-user").unwrap().approved);
        assert!(!parse("clear", "").unwrap().approved);
        for (w, r) in [("add", ""), ("add", "A --allow x"), ("rm", ""), ("clear", "A"), ("on", ""), ("add", "A --bogus"), ("rm", "A --owner B")] {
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
        add("tgbot:a", "B", "tgbot:b", "C", &[], false);
        assert_eq!(refuses("tgbot:a", &["B", "tgbot:b"]).map(|r| r.0), Some("B".into()));
        assert_eq!(refuses("tgbot:a", &["B 改名了", "tgbot:b"]).map(|r| r.0), Some("B".into()), "by chat after a rename");
        assert!(refuses("tgbot:a", &["D", "tgbot:d"]).is_none());
        add("tgbot:a", ALL, "", "", &["wxbrief".into(), SCHEDULE.into()], true);
        assert_eq!(refuses("tgbot:a", &["D", "tgbot:d"]).map(|r| r.0), Some(ALL.into()));
        assert!(refuses("tgbot:a", &["wxbrief", "tgbot:w"]).is_none(), "allowed");
        assert!(refuses("tgbot:a", &[SCHEDULE]).is_none(), "schedules allowed");
        assert!(refuses("tgbot:a", &["A", "tgbot:a"]).is_none(), "itself");
        assert_eq!(refuses("tgbot:a", &["B", "tgbot:b"]).map(|r| r.1["owner"].clone()), Some(json!("C")), "its own rule before all");
        // changed again: count and since stay
        add("tgbot:a", "B", "tgbot:b", "", &[], false);
        assert_eq!(rules("tgbot:a")["B"]["count"], json!(3));
        // kept on disk: what a restart reads
        assert_eq!(store::load(&store::path("state.json"))["reject"]["tgbot:a"]["all"]["lock"], json!(true));
        // a locked one stays unless the user takes it away
        assert_eq!(remove("tgbot:a", None, false), (vec!["B".to_string()], vec![ALL.to_string()]));
        assert_eq!(remove("tgbot:a", Some(ALL), true), (vec![ALL.to_string()], vec![]));
        assert!(rules("tgbot:a").is_empty() && store::state("reject")["tgbot:a"].is_null());
    }
}
