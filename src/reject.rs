//! `exterior reject`: a topic busy with something that matters takes, for a while, no messages from other topics
//! (`exterior send`), no watch batches and no schedules; the user's own messages always reach it. Topics on its
//! allow list still get through. Kept in state.json ("reject": topic → record), so a restart keeps it.
//! What is refused: a send fails at the sender with a clear answer; a schedule is skipped for the day; watched chats'
//! messages wait in the watch batch (at most HOLD_MAX) and go to the topic once it takes messages again.
use crate::store;
use serde_json::{json, Value};
use std::sync::Mutex;

/// Read-change-write of the "reject" record, one at a time.
static LOCK: Mutex<()> = Mutex::new(());
/// Watched chats' messages kept for a refusing topic, at most; older ones go first.
pub const HOLD_MAX: usize = 300;

fn all() -> Value { let v = store::state("reject"); if v.is_object() { v } else { json!({}) } }

/// The topic's record ({allow, reason, since, counts}) while it refuses.
pub fn get(tid: &str) -> Option<Value> { let v = all()[tid].clone(); v.is_object().then_some(v) }
pub fn on(tid: &str) -> bool { get(tid).is_some() }

/// Turn it on (or change its allow list and reason, keeping the counts if it was on already).
pub fn set(tid: &str, allow: &[String], reason: &str) -> Value {
    let _g = LOCK.lock().unwrap();
    let mut a = all();
    let old = a[tid].clone();
    let r = json!({
        "allow": allow, "reason": reason,
        "since": old["since"].as_u64().unwrap_or_else(store::now),
        "counts": if old["counts"].is_object() { old["counts"].clone() } else { json!({}) },
    });
    a[tid] = r.clone();
    store::set_state("reject", a);
    r
}

/// Turn it off; the record it had.
pub fn clear(tid: &str) -> Option<Value> {
    let _g = LOCK.lock().unwrap();
    let mut a = all();
    let old = a.as_object_mut()?.remove(tid)?;
    store::set_state("reject", a);
    Some(old)
}

/// Add n to one of the topic's counts (send, schedule, relay, watch, watch_dropped), if it refuses.
pub fn count(tid: &str, kind: &str, n: u64) {
    if n == 0 { return; }
    let _g = LOCK.lock().unwrap();
    let mut a = all();
    if !a[tid].is_object() { return; }
    let c = a[tid]["counts"][kind].as_u64().unwrap_or(0);
    a[tid]["counts"][kind] = json!(c + n);
    store::set_state("reject", a);
}

/// Whether the topic's allow list lets this sender (its name or chat) through.
pub fn allowed(r: &Value, sender: &[&str]) -> bool {
    r["allow"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).any(|x| sender.iter().any(|s| !s.is_empty() && s.trim() == x.trim()))
}

/// A message from another topic (`sender`: its name and chat) to `tid`: the record when it is refused (and counted
/// as `kind`), None when it may go.
pub fn refuses(tid: &str, kind: &str, sender: &[&str]) -> Option<Value> {
    let r = get(tid)?;
    if sender.contains(&tid) || allowed(&r, sender) { return None; }
    count(tid, kind, 1);
    Some(r)
}

/// `exterior reject [on|off|status] [--allow a,b] [--reason …] [--topic …]`, parsed: (what, allow, reason, topic).
/// A flag's value is every word up to the next flag (names may have spaces); allow names are split at commas.
pub fn parse(what: &str, rest: &str) -> Result<(String, Option<Vec<String>>, Option<String>, Option<String>), String> {
    // the action may come after the flags too, and "status" is the default
    let mut words: Vec<&str> = what.split_whitespace().chain(rest.split_whitespace()).collect();
    let action = match words.first().copied() {
        Some(w) if !w.starts_with("--") => { words.remove(0); w.to_string() }
        _ => "status".into(),
    };
    let action = match action.as_str() { "" | "status" | "list" => "status", "on" => "on", "off" => "off", _ => return Err(crate::text::REJECT_USAGE.into()) }.to_string();
    let (mut allow, mut reason, mut topic) = (None, None, None);
    let mut i = 0;
    while i < words.len() {
        let flag = words[i];
        let mut j = i + 1;
        while j < words.len() && !words[j].starts_with("--") { j += 1; }
        let val = words[i + 1..j].join(" ");
        match flag {
            "--allow" => allow = Some(val.split([',', '，', '、']).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect::<Vec<_>>()),
            "--reason" => reason = Some(val),
            "--topic" if !val.is_empty() => topic = Some(val),
            _ => return Err(crate::text::REJECT_USAGE.into()),
        }
        i = j;
    }
    if action != "on" && (allow.is_some() || reason.is_some()) { return Err(crate::text::REJECT_USAGE.into()); }
    Ok((action, allow, reason, topic))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        assert_eq!(parse("", "").unwrap().0, "status");
        assert_eq!(parse("status", "--topic Polaris Aa").unwrap(), ("status".into(), None, None, Some("Polaris Aa".into())));
        let (a, allow, reason, topic) = parse("on", "--allow wxbrief,exterior 开发，Polaris Ab --reason 修 wxbrief 故障").unwrap();
        assert_eq!(a, "on");
        assert_eq!(allow.unwrap(), vec!["wxbrief", "exterior 开发", "Polaris Ab"]);
        assert_eq!(reason.as_deref(), Some("修 wxbrief 故障"));
        assert_eq!(topic, None);
        assert_eq!(parse("on", "").unwrap(), ("on".into(), None, None, None));
        // the action comes first: after a flag it is part of the flag's value
        assert_eq!(parse("--topic", "X off").unwrap(), ("status".into(), None, None, Some("X off".into())));
        assert!(parse("maybe", "").is_err());
        assert!(parse("off", "--allow x").is_err());
        assert!(parse("on", "--bogus").is_err());
    }

    #[test]
    fn records() {
        let _g = store::TEST.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("exterior-reject-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("EXTERIOR_VAR", &dir);
        store::set_state("reject", json!({}));
        assert!(!on("tgbot:a"));
        assert!(refuses("tgbot:a", "send", &["B", "tgbot:b"]).is_none(), "off: everything goes");
        set("tgbot:a", &["wxbrief".into()], "专注");
        assert!(refuses("tgbot:a", "send", &["B", "tgbot:b"]).is_some());
        assert!(refuses("tgbot:a", "send", &["wxbrief", "tgbot:w"]).is_none(), "allowed by name");
        assert!(refuses("tgbot:a", "send", &["A", "tgbot:a"]).is_none(), "itself");
        count("tgbot:a", "watch", 3);
        // on again: allow and reason change, counts and since stay
        let since = get("tgbot:a").unwrap()["since"].clone();
        set("tgbot:a", &[], "新原因");
        let r = get("tgbot:a").unwrap();
        assert_eq!((r["counts"]["send"].as_u64(), r["counts"]["watch"].as_u64(), r["reason"].as_str(), r["since"].clone()), (Some(1), Some(3), Some("新原因"), since));
        assert!(refuses("tgbot:a", "send", &["wxbrief", "tgbot:w"]).is_some(), "allow list replaced");
        // kept on disk: what a restart reads
        assert_eq!(store::load(&store::path("state.json"))["reject"]["tgbot:a"]["counts"]["send"], json!(2));
        assert!(clear("tgbot:a").is_some());
        assert!(!on("tgbot:a") && clear("tgbot:a").is_none());
        count("tgbot:a", "send", 1);
        assert!(get("tgbot:a").is_none(), "no count without a record");
    }
}
