//! `exterior reject`: a topic in focus mode refuses what other topics send it (`exterior send`), its watched chats'
//! messages and its schedules; the topics on its allow list still get through, and the user's own messages always do.
//! One named topic at a time, never several at once. Kept in state.json ("reject": topic's chat → {allow: [[chat,
//! name]], owner, lock, count, since}). A refused sender is told so with Yao's words (and the new owner, if any) and
//! goes on with its own work. Turning it off needs the user: from an agent only with --approved-by-user, and once the
//! user locked it (/exterior_reject … --lock in Telegram) only by the user himself in Telegram.
use crate::store;
use serde_json::{json, Value};
use std::sync::Mutex;

/// Read-change-write of the "reject" record, one at a time.
static LOCK: Mutex<()> = Mutex::new(());

fn all() -> Value { let v = store::state("reject"); if v.is_object() { v } else { json!({}) } }
fn change(tid: &str, f: impl FnOnce(&mut Value)) {
    let _g = LOCK.lock().unwrap();
    let mut a = all();
    if !a[tid].is_object() { return; }
    f(&mut a[tid]);
    store::set_state("reject", a);
}

/// The topic's record while it refuses.
pub fn get(tid: &str) -> Option<Value> { let v = all()[tid].clone(); v.is_object().then_some(v) }
/// The topics that refuse now.
pub fn topics() -> Vec<String> { all().as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default() }

/// Turn it on, or change it: the allow list (chat, name) and the owner when given; lock only ever set, never unset here.
pub fn on(tid: &str, allow: Option<Vec<(String, String)>>, owner: Option<&str>, lock: bool) -> Value {
    let _g = LOCK.lock().unwrap();
    let mut a = all();
    let old = a[tid].clone();
    let allow = allow.map(|l| json!(l.iter().map(|(c, n)| json!([c, n])).collect::<Vec<_>>())).unwrap_or_else(|| if old["allow"].is_array() { old["allow"].clone() } else { json!([]) });
    a[tid] = json!({
        "allow": allow, "owner": owner.map(String::from).unwrap_or_else(|| old["owner"].as_str().unwrap_or("").to_string()),
        "lock": lock || old["lock"] == true, "count": old["count"].as_u64().unwrap_or(0), "since": old["since"].as_u64().unwrap_or_else(store::now),
    });
    store::set_state("reject", a.clone());
    a[tid].clone()
}

/// Turn it off; the record it had.
pub fn off(tid: &str) -> Option<Value> {
    let _g = LOCK.lock().unwrap();
    let mut a = all();
    let old = a.as_object_mut()?.remove(tid)?;
    store::set_state("reject", a);
    Some(old)
}

/// Put one topic on the allow list, or take it off.
pub fn allow(tid: &str, chat: &str, name: &str, yes: bool) {
    change(tid, |r| {
        let mut l: Vec<Value> = r["allow"].as_array().cloned().unwrap_or_default();
        l.retain(|e| e[0] != chat);
        if yes { l.push(json!([chat, name])); }
        r["allow"] = json!(l);
    });
}

pub fn allowed(r: &Value, sender: &[&str]) -> bool {
    r["allow"].as_array().into_iter().flatten().any(|e| sender.iter().any(|s| !s.is_empty() && (e[0] == *s || e[1] == *s)))
}

/// Count n refused messages.
pub fn count(tid: &str, n: u64) { if n > 0 { change(tid, |r| r["count"] = json!(r["count"].as_u64().unwrap_or(0) + n)); } }

/// A message to `tid` from another topic (its name and chat), or from a watched chat or a schedule (`sender` empty):
/// the record when it is refused (counted), else None.
pub fn refuses(tid: &str, sender: &[&str]) -> Option<Value> {
    let r = get(tid)?;
    if sender.contains(&tid) || allowed(&r, sender) { return None; }
    count(tid, 1);
    Some(r)
}

/// What `exterior reject` was given: the action, the names before the first flag (the target topic, and for
/// allow/unallow the sender after it), --allow, --new-guy, --lock, --approved-by-user.
#[derive(Debug, PartialEq, Default)]
pub struct Cmd { pub action: String, pub names: String, pub allow: Option<Vec<String>>, pub owner: Option<String>, pub lock: bool, pub approved: bool }

pub fn parse(what: &str, rest: &str) -> Result<Cmd, String> {
    let usage = || crate::text::REJECT_USAGE.to_string();
    let words: Vec<&str> = what.split_whitespace().chain(rest.split_whitespace()).collect();
    let mut c = Cmd { action: "status".into(), ..Cmd::default() };
    let mut i = 0;
    if let Some(w) = words.first().filter(|w| !w.starts_with("--")) { c.action = w.to_string(); i = 1; }
    if !["on", "off", "allow", "unallow", "status"].contains(&c.action.as_str()) { return Err(usage()); }
    let mut j = i;
    while j < words.len() && !words[j].starts_with("--") { j += 1; }
    c.names = words[i..j].join(" ");
    i = j;
    while i < words.len() {
        let flag = words[i];
        let mut j = i + 1;
        while j < words.len() && !words[j].starts_with("--") { j += 1; }
        let val = words[i + 1..j].join(" ");
        match flag {
            "--allow" => c.allow = Some(val.split([',', '，', '、']).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()),
            "--new-guy" if !val.is_empty() => c.owner = Some(val),
            "--lock" if val.is_empty() => c.lock = true,
            "--approved-by-user" if val.is_empty() => c.approved = true,
            _ => return Err(usage()),
        }
        i = j;
    }
    // never several topics at once
    if c.names.split_whitespace().any(|w| w == "*" || w == "all") { return Err(usage()); }
    let ok = match c.action.as_str() {
        "on" => !c.approved,
        "off" => c.allow.is_none() && c.owner.is_none() && !c.lock,
        _ => c.allow.is_none() && c.owner.is_none() && !c.lock && !c.approved,
    };
    if !ok { return Err(usage()); }
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        assert_eq!(parse("", "").unwrap().action, "status");
        assert_eq!(parse("status", "Polaris Aa").unwrap().names, "Polaris Aa");
        let c = parse("on", "Polaris Aa --allow wxbrief,exterior 开发，B --new-guy 新 负责人").unwrap();
        assert_eq!((c.names.as_str(), c.allow.clone().unwrap(), c.owner.as_deref(), c.lock),
                   ("Polaris Aa", vec!["wxbrief".to_string(), "exterior 开发".into(), "B".into()], Some("新 负责人"), false));
        assert_eq!(parse("on", "A --allow").unwrap().allow, Some(vec![]), "--allow alone empties the list");
        assert!(parse("on", "A --lock").unwrap().lock);
        assert_eq!(parse("off", "A B --approved-by-user").unwrap(), Cmd { action: "off".into(), names: "A B".into(), approved: true, ..Cmd::default() });
        assert_eq!(parse("allow", "Polaris Aa wxbrief").unwrap().names, "Polaris Aa wxbrief");
        for (w, r) in [("on", "--all"), ("on", "*"), ("on", "all --allow x"), ("off", "* --approved-by-user"), ("clear", ""), ("add", "A"),
                       ("on", "A --approved-by-user"), ("off", "A --new-guy B"), ("allow", "A B --new-guy C"), ("status", "A --lock"), ("on", "A --bogus")] {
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
        assert!(refuses("tgbot:a", &["B", "tgbot:b"]).is_none(), "off: everything goes");
        on("tgbot:a", Some(vec![("tgbot:w".into(), "wxbrief".into())]), Some("C"), false);
        assert!(refuses("tgbot:a", &["B", "tgbot:b"]).is_some());
        assert!(refuses("tgbot:a", &[]).is_some(), "a watched chat or a schedule");
        assert!(refuses("tgbot:a", &["wxbrief 改名了", "tgbot:w"]).is_none(), "allowed, by chat after a rename");
        assert!(refuses("tgbot:a", &["A", "tgbot:a"]).is_none(), "itself");
        assert!(refuses("tgbot:x", &["B", "tgbot:b"]).is_none(), "only the topic that refuses");
        allow("tgbot:a", "tgbot:b", "B", true);
        assert!(refuses("tgbot:a", &["B", "tgbot:b"]).is_none());
        allow("tgbot:a", "tgbot:b", "B", false);
        assert!(refuses("tgbot:a", &["B", "tgbot:b"]).is_some());
        // on again without --allow/--new-guy: they stay; the count, since and a lock stay too
        on("tgbot:a", None, None, true);
        let r = on("tgbot:a", None, None, false);
        assert_eq!((r["owner"].clone(), r["allow"].as_array().unwrap().len(), r["count"].clone(), r["lock"].clone()), (json!("C"), 1, json!(3), json!(true)));
        assert_eq!(store::load(&store::path("state.json"))["reject"]["tgbot:a"]["count"], json!(3), "kept on disk: what a restart reads");
        assert_eq!(topics(), vec!["tgbot:a".to_string()]);
        assert!(off("tgbot:a").is_some() && get("tgbot:a").is_none() && off("tgbot:a").is_none());
    }
}
