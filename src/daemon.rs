//! Every Telegram topic the user creates is a session. Messages in → the topic's agent; the agent's answer → the topic.
use crate::agents::{self, Agent, Ev, Kind, Spec};
use crate::text::{self, status as st};
use crate::{brief, params, reject, store};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Session {
    pub tid: String,
    pub name: String,
    pub dev: String,
    pub dir: String,
    pub agent: Option<Agent>,
    pub gen: u64,
    pub pending: bool,
    pub deleted: bool,
    pub active: Instant,
    /// the running (or last) turn was started by the user himself, not by a relay, watch batch or schedule
    pub user: bool,
    /// no turn runs, but the topic is not free either: its turn is being moved to another account, or carried on
    /// after a network error in a moment. New messages wait in the queue meanwhile.
    pub hold: bool,
}

/// Who a message to a topic comes from. Queued: taken from the topic's queue (or exterior carrying on a turn):
/// it goes to the agent now, as the user's turn or not.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Src { User, Other, Queued(bool) }

impl Src {
    fn user(self) -> bool { matches!(self, Src::User | Src::Queued(true)) }
}

/// The topic's queue (note "queue"): messages waiting for the running turn to end. The user's go before the
/// others (relays, watch batches, schedules), each kind in order of arrival.
fn queue_get(chat: &str) -> Vec<(String, bool)> {
    store::note(chat)["queue"].as_array().into_iter().flatten().filter_map(|e| Some((e["t"].as_str()?.to_string(), e["u"] == true))).collect()
}
fn queue_set(chat: &str, q: &[(String, bool)]) {
    store::note_set(chat, "queue", if q.is_empty() { Value::Null } else { json!(q.iter().map(|(t, u)| json!({"t": t, "u": u})).collect::<Vec<_>>()) });
}
fn queue_add(chat: &str, msg: &str, user: bool) {
    let mut q = queue_get(chat);
    let at = if user { q.iter().position(|e| !e.1).unwrap_or(q.len()) } else { q.len() };
    q.insert(at, (msg.to_string(), user));
    queue_set(chat, &q);
}
fn queue_pop(chat: &str) -> Option<(String, bool)> {
    let mut q = queue_get(chat);
    if q.is_empty() { return None; }
    let e = q.remove(0);
    queue_set(chat, &q);
    Some(e)
}

/// The running turn is over: the next queued message goes to the agent (in its own thread: handle may wait for a
/// device).
fn dispatch_next(sessions: &Sessions, own: &Own, tx: &Sender<Ev>, chat: &str) {
    if sessions.lock().unwrap().get(chat).is_none_or(|s| s.pending || s.hold || s.deleted) { return; }
    let Some((msg, user)) = queue_pop(chat) else { return };
    let (sessions, own, tx, chat) = (sessions.clone(), own.clone(), tx.clone(), chat.to_string());
    std::thread::spawn(move || handle(&sessions, &own, &tx, &chat, &msg, Src::Queued(user)));
}

/// How long a turn the user cut short has to stop before its process is ended.
const PREEMPT_WAIT: Duration = Duration::from_secs(3);
/// Relayed messages handed to their topics, in order per topic.
static RELAY_IN: Mutex<Option<Inbound>> = Mutex::new(None);
/// The Telegram copies of relayed messages, in order per topic. Their own lines, not the topics' senders (Lanes):
/// a copy waiting at the lowest priority must not count as the topic still having something to send, which holds
/// its answers back (see output). COPIES_LEFT: copies not yet sent, for drain.
static RELAY_COPIES: Mutex<Option<Inbound>> = Mutex::new(None);
static COPIES_LEFT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// The copies sent lately, per topic (when, the start of the text): one that went out although its send seemed to
/// fail (and so is not known as exterior's own) is still not taken in as a new message when it comes back.
static COPIES_SENT: Mutex<Vec<(String, u64, String)>> = Mutex::new(Vec::new());
const COPY_KEEP: u64 = 3600;
fn copy_key(t: &str) -> String { t.trim().chars().take(200).collect() }
fn copy_note(chat: &str, t: &str) {
    let mut c = COPIES_SENT.lock().unwrap();
    let now = store::now();
    c.retain(|e| now.saturating_sub(e.1) < COPY_KEEP);
    c.push((chat.to_string(), now, copy_key(t)));
}
/// The Telegram copy of a relayed message, sent in the topic's copy line at the lowest priority.
fn queue_copy(sessions: &Sessions, own: &Own, target: &str, all: &str) {
    let (s2, o2, t2) = (sessions.clone(), own.clone(), target.to_string());
    let parts = text::pack(vec![all.to_string()]);
    for part in &parts { copy_note(target, part); }
    COPIES_LEFT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    RELAY_COPIES.lock().unwrap().get_or_insert_with(Inbound::default).push(target, move || {
        struct Done;
        impl Drop for Done { fn drop(&mut self) { COPIES_LEFT.fetch_sub(1, std::sync::atomic::Ordering::SeqCst); } }
        let _d = Done;
        brief::with_priority(|| 2, || for part in &parts { send(&o2, &s2, &t2, part); });
    });
}

/// The message is the copy of a relay (and is taken off the list: it comes back once).
fn copy_seen(chat: &str, t: &str) -> bool {
    let mut c = COPIES_SENT.lock().unwrap();
    let k = copy_key(t);
    match c.iter().position(|e| e.0 == chat && e.2 == k) { Some(i) => { c.remove(i); true } None => false }
}

fn set_hold(sessions: &Sessions, chat: &str, on: bool) { if let Some(s) = sessions.lock().unwrap().get_mut(chat) { s.hold = on; } }
/// Let the topic go and pass on what waits.
fn release(sessions: &Sessions, own: &Own, tx: &Sender<Ev>, chat: &str) { set_hold(sessions, chat, false); dispatch_next(sessions, own, tx, chat); }
/// The message a turn that ran out of quota left (note retry_msg) back at the head of the queue.
fn retry_to_queue(chat: &str) {
    if let Some(m) = store::note(chat)["retry_msg"].as_str().filter(|m| !m.is_empty()).map(String::from) {
        let mut q = queue_get(chat);
        q.insert(0, (m, store::note(chat)["turn_user"] == true));
        queue_set(chat, &q);
    }
    store::note_set(chat, "retry_msg", Value::Null);
    store::note_set(chat, "retry_raw", Value::Null);
}

/// exterior's own and its event channel, for what reaches a topic from inside exterior (a relay).
static CORE: Mutex<Option<(Own, Sender<Ev>)>> = Mutex::new(None);

/// Telegram's limit on a button's data.
const BUTTON_DATA_MAX: usize = 64;
/// Telegram's limit on a command's name.
const COMMAND_NAME_MAX: usize = 32;

type Sessions = Arc<Mutex<HashMap<String, Session>>>;
type Own = Arc<Mutex<HashSet<u64>>>;

/// The last list of choices shown for each topic and command, for buttons whose value is too long to fit in a
/// button (they say "/resume 3" and the number is looked up here).
static CHOICES: Mutex<Option<HashMap<String, Vec<String>>>> = Mutex::new(None);

/// Buttons "/<cmd> <value>", or "/<cmd> <n>" where the value is too long; remembers the values for the numbers.
fn choice_buttons(chat: &str, cmd: &str, items: Vec<(String, String)>, per: usize) -> Value {
    let rows: Vec<(String, String)> = items.iter().enumerate().map(|(i, (label, value))| {
        let full = format!("/{cmd} {value}");
        (label.clone(), if full.len() <= BUTTON_DATA_MAX { full } else { format!("/{cmd} {}", i + 1) })
    }).collect();
    CHOICES.lock().unwrap().get_or_insert_with(HashMap::new).insert(format!("{chat}:{cmd}"), items.into_iter().map(|(_, v)| v).collect());
    buttons(in_rows(rows, per))
}

/// The value behind "/<cmd> <n>" from the last list shown.
fn chosen(chat: &str, cmd: &str, arg: &str) -> Option<String> {
    let i = arg.parse::<usize>().ok()?;
    CHOICES.lock().unwrap().as_ref()?.get(&format!("{chat}:{cmd}"))?.get(i.wrapping_sub(1)).cloned()
}

/// What the 会话 page shows about the running side (the rest is in the notes).
pub static LIVE: Mutex<Option<Sessions>> = Mutex::new(None);

/// (process running, turn running). A topic whose output has not all gone out yet counts as running: the 会话 page
/// shows it so, and a deploy waits for it, so a restart cannot lose what is still on its way.
pub fn running(tid: &str) -> Option<(bool, bool)> {
    let owed = owes(tid);
    let g = LIVE.lock().unwrap();
    let ss = g.as_ref()?.lock().unwrap();
    ss.get(tid).map(|s| (s.agent.is_some(), s.pending || owed))
}

/// `exterior …` calls being answered right now (not counting drain itself).
pub static INFLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Wait (at most `max`) until no topic has anything left to send; how many still had. Called before exterior is
/// replaced (the install script asks for it) and when it is told to stop.
pub fn drain(max: Duration) -> usize {
    let t = Instant::now();
    loop {
        let left = owed(|o| o.handed.values().filter(|n| **n > 0).count() + o.gathering.len())
            + INFLIGHT.load(std::sync::atomic::Ordering::SeqCst) + COPIES_LEFT.load(std::sync::atomic::Ordering::SeqCst);
        if left == 0 || t.elapsed() >= max { return left; }
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// What each topic still has to send: messages handed to its sender and not yet sent, and topics whose text is still
/// being gathered (output keeps this up to date). pushed: how many jobs each topic's sender has been given; urgent:
/// up to which of them the user is waiting for (the rest of a turn that has ended).
#[derive(Default)]
struct Owed { handed: HashMap<String, usize>, gathering: HashSet<String>, pushed: HashMap<String, u64>, urgent: HashMap<String, u64> }
static OWED: Mutex<Option<Owed>> = Mutex::new(None);

fn owed<T>(f: impl FnOnce(&mut Owed) -> T) -> T { f(OWED.lock().unwrap().get_or_insert_with(Owed::default)) }
fn handed(tid: &str) -> usize { owed(|o| o.handed.get(tid).copied().unwrap_or(0)) }
fn owes(tid: &str) -> bool { owed(|o| o.handed.get(tid).is_some_and(|n| *n > 0) || o.gathering.contains(tid)) }
/// The topic's turn is over: what it has been given so far, up to the answer, goes before running topics' output.
fn hurry(tid: &str) { owed(|o| if let Some(n) = o.pushed.get(tid).copied() { o.urgent.insert(tid.to_string(), n); }) }

type Job = Box<dyn FnOnce() + Send>;

/// Each topic sends through its own thread, its jobs one after another in the order given: a slow send (a file read
/// from a device that does not answer, an upload, brief being retried) holds up only its own topic. Every send still
/// waits its turn in brief's one queue, so the rate limit stays shared; a job is urgent there once `hurry` covers it.
#[derive(Default)]
struct Lanes(HashMap<String, Sender<(u64, Job)>>);

impl Lanes {
    fn push(&mut self, tid: &str, job: impl FnOnce() + Send + 'static) {
        let n = owed(|o| {
            *o.handed.entry(tid.to_string()).or_insert(0) += 1;
            let n = o.pushed.entry(tid.to_string()).or_insert(0);
            *n += 1;
            *n
        });
        let tx = self.0.entry(tid.to_string()).or_insert_with(|| {
            let (tx, rx) = channel::<(u64, Job)>();
            let t = tid.to_string();
            std::thread::spawn(move || for (n, job) in rx {
                let u = t.clone();
                // a pinned topic's posts go first (P0), whatever they are; the others' are P1 once hurried, else P2
                let prio = move || if is_pinned(&u) { 0 } else if owed(|o| o.urgent.get(&u).is_some_and(|m| *m >= n)) { 1 } else { 2 };
                // a job that panics must not take the topic's later messages with it, nor leave it running forever
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| brief::with_priority(prio, job)));
                if r.is_err() { store::log(&format!("sending to {t} panicked")); }
                owed(|o| if let Some(n) = o.handed.get_mut(&t) { *n -= 1; });
            });
            tx
        });
        // the thread never ends while its sender is here, so this cannot fail
        let _ = tx.send((n, Box::new(job)));
    }
}

/// Each topic's incoming messages, taken in order in the topic's own thread (see watcher).
#[derive(Default)]
struct Inbound(HashMap<String, Sender<Job>>);

impl Inbound {
    fn push(&mut self, tid: &str, job: impl FnOnce() + Send + 'static) {
        let tx = self.0.entry(tid.to_string()).or_insert_with(|| {
            let (tx, rx) = channel::<Job>();
            let t = tid.to_string();
            std::thread::spawn(move || for job in rx {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() { store::log(&format!("taking a message in {t} panicked")); }
            });
            tx
        });
        let _ = tx.send(Box::new(job));
    }
}

/// The messages handed to the agent whose turns have not ended yet, oldest first (several when the user writes on
/// while it works). turn_msg holds them as one text: what a restart sends again, so none is lost.
fn turn_push(chat: &str, msg: &str) {
    let mut l: Vec<String> = store::note(chat)["turn_msgs"].as_array().into_iter().flatten().filter_map(|m| m.as_str().map(String::from)).collect();
    l.push(msg.to_string());
    store::note_set(chat, "turn_msg", json!(text::turn_msgs(&l)));
    store::note_set(chat, "turn_msgs", json!(l));
}

/// A turn ended: its message is done (the oldest). What is left stays to be sent again after a restart.
fn turn_pop(tid: &str) {
    let mut l: Vec<String> = store::note(tid)["turn_msgs"].as_array().into_iter().flatten().filter_map(|m| m.as_str().map(String::from)).collect();
    if !l.is_empty() { l.remove(0); }
    store::note_set(tid, "turn_msg", if l.is_empty() { Value::Null } else { json!(text::turn_msgs(&l)) });
    store::note_set(tid, "turn_msgs", if l.is_empty() { Value::Null } else { json!(l) });
}

fn set_status(tid: &str, status: &str) { store::note_set(tid, "status", json!(status)); store::note_set(tid, "active", json!(store::now())); }

/// "名称 → 正文": a message from another session.
fn relay_split(t: &str) -> Option<(&str, &str)> {
    let mark = params::get("relay_mark");
    if mark.is_empty() { return None; }
    t.split_once(&format!(" {mark} "))
}

/// Who sent a message in topic `me` that the user did not write himself, when it is another topic's message: only
/// "<the name of another topic> → …" counts. exterior's own messages can look like that too (the folded
/// "ℹ️ exterior → claude（…）" a new session starts with, an answer quoting another topic).
fn relayed_from<'a>(text: &'a str, me: &str, names: &[&str]) -> Option<&'a str> {
    let (who, _) = relay_split(text)?;
    let who = who.trim();
    (!who.is_empty() && who != me && !who.contains('\n') && names.contains(&who)).then_some(who)
}

/// Sends exterior has under way, per chat: a message of its own can come back from brief before the send that put it
/// there has returned its id.
static SENDING: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);

/// Counts as a send under way while it lives.
struct Sending(String);
impl Sending {
    fn new(chat: &str) -> Sending { *SENDING.lock().unwrap().get_or_insert_with(HashMap::new).entry(chat.to_string()).or_default() += 1; Sending(chat.to_string()) }
}
impl Drop for Sending {
    fn drop(&mut self) {
        let mut g = SENDING.lock().unwrap();
        if let Some(m) = g.as_mut() { if let Some(n) = m.get_mut(&self.0) { *n -= 1; if *n == 0 { m.remove(&self.0); } } }
    }
}

/// How long a message waits for exterior's sends to `chat` under way to finish before it is judged.
const OWN_WAIT: Duration = Duration::from_secs(5);

/// Message `id` in `chat` is one exterior sent itself. While sends to that chat are still under way, wait for them
/// (at most OWN_WAIT): the message may be one of theirs.
fn mine(own: &Own, chat: &str, id: u64) -> bool {
    let t = Instant::now();
    loop {
        if own.lock().unwrap().contains(&id) { return true; }
        let busy = SENDING.lock().unwrap().as_ref().is_some_and(|m| m.contains_key(chat));
        if !busy || t.elapsed() >= OWN_WAIT { return own.lock().unwrap().contains(&id); }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn send(own: &Own, sessions: &Sessions, chat: &str, text: &str) -> Option<u64> { send_with(own, sessions, chat, text, None) }

/// Buttons: rows of (label, what pressing it says).
fn buttons(rows: Vec<Vec<(String, String)>>) -> Value {
    Value::Array(rows.into_iter().map(|r| Value::Array(r.into_iter().map(|(t, d)| json!({"text": t, "data": d})).collect())).collect())
}

fn in_rows(items: Vec<(String, String)>, per: usize) -> Vec<Vec<(String, String)>> { items.chunks(per).map(|c| c.to_vec()).collect() }

/// Send a text; one longer than a message can hold goes out as several, nothing is cut. Buttons go on the last.
fn send_with(own: &Own, sessions: &Sessions, chat: &str, text: &str, btns: Option<Value>) -> Option<u64> {
    let parts = text::pack(vec![text.to_string()]);
    let n = parts.len();
    let mut id = None;
    for (i, p) in parts.into_iter().enumerate() { id = send_one(own, sessions, chat, &p, if i + 1 == n { btns.clone() } else { None }); }
    id
}

fn send_one(own: &Own, sessions: &Sessions, chat: &str, text: &str, btns: Option<Value>) -> Option<u64> {
    let mut body = json!({"chat": chat, "text": text});
    if let Some(b) = &btns { body["buttons"] = b.clone(); }
    let _s = Sending::new(chat);
    let id = post(sessions, chat, "/api/send", body).ok()?["id"].as_u64();
    if let Some(i) = id { own.lock().unwrap().insert(i); }
    id
}

/// One request to brief that puts something in a chat. A network error or a server error is not a reason to drop
/// it: try again until it is delivered (the only things that end it: delivered, topic deleted, or a refusal that
/// retrying cannot change).
fn post(sessions: &Sessions, chat: &str, path: &str, body: Value) -> Result<Value, String> {
    let mut tries = 0u64;
    loop {
        match brief::tg_post(path, body.clone(), true) {
            Ok(v) => return Ok(v),
            Err((410, v)) => { gone(sessions, chat); return Err(format!("410 {v}")); }
            Err((c, v)) if maybe_sent(path, c, &v) => {
                store::log(&format!("{path} {chat}: {c} {v}; may have been sent, not retried"));
                return Err(text::FILE_MAYBE_SENT.into());
            }
            Err((c, v)) if refused(c, &v) => { store::log(&format!("{path} {chat} refused by Telegram {c} {v}")); return Err(format!("{c} {v}")); }
            Err((c, v)) if c == 0 || c >= 500 => {
                tries += 1;
                if tries == 1 || tries % 20 == 0 { store::log(&format!("{path} {chat}: {c} {v}; retrying (attempt {tries})")); }
                std::thread::sleep(params::secs("retry_wait_s"));
            }
            Err((c, v)) => { store::log(&format!("{path} {chat} failed {c} {v}")); return Err(format!("{c} {v}")); }
        }
    }
}

/// brief passed on a refusal from Telegram itself (502 telegram_error, "Bad Request: …" or "Forbidden: …"): the same
/// request will be refused again, and posting it over and over eats the rate limit every other message needs.
fn refused(c: u16, v: &Value) -> bool {
    let m = v["message"].as_str().unwrap_or("");
    c == 502 && v["error"] == "telegram_error" && (m.starts_with("Bad Request") || m.starts_with("Forbidden"))
}

/// A file brief may have sent although the post failed: brief received it (no answer after the upload began, or the
/// gateway in front of brief gave up waiting, 504) and goes on sending it to Telegram. It is not posted again, which
/// would show it twice, and is reported as possibly not sent. Texts are posted again as before: an answer that is
/// lost is worse than one that shows twice, and a text goes out within seconds.
fn maybe_sent(path: &str, c: u16, v: &Value) -> bool {
    path == "/api/send_file" && ((c == 0 && v["maybe_sent"] == true) || c == 504)
}

/// Telegram takes files up to 50 MB from a bot.
const FILE_MAX: usize = 50 * 1024 * 1024;
/// brief's limit for files the bot sends into a topic (the Bot API's); files to tg:me and the allowlist may be FILE_MAX.
const TOPIC_FILE_MAX: usize = 20 * 1024 * 1024;

/// A file on the topic's device, sent to `chat` with the agent's caption. A relative path is in the topic's folder.
fn send_file(own: &Own, sessions: &Sessions, chat: &str, dev: &str, dir: &str, alt: &str, path: &str) -> Result<(), String> {
    let device = store::device(dev).ok_or_else(|| text::device_missing(dev))?;
    let data = crate::host::read_file(&device, path, dir, FILE_MAX)?;
    let max = if chat.starts_with(brief::TOPIC_PREFIX) { TOPIC_FILE_MAX } else { FILE_MAX };
    if data.len() > max { return Err(text::file_too_big(data.len(), data.len() > FILE_MAX, max)); }
    let name = path.rsplit(|c| c == '/' || (cfg!(windows) && c == '\\')).next().unwrap_or(path).to_string();
    let _s = Sending::new(chat);
    let v = post(sessions, chat, "/api/send_file", json!({"chat": chat, "name": name, "data": brief::base64(&data), "text": alt}))?;
    if let Some(i) = v["id"].as_u64() { own.lock().unwrap().insert(i); }
    store::log(&format!("file to {chat}: {path}"));
    Ok(())
}

/// A message's place in the Telegram queue (see brief::Queue): what the user waits for first. user: the turn it
/// belongs to was started by the user; a folded step (`<details>`) goes one level lower than words.
fn prio(user: bool, msg: &str) -> u8 {
    match (user, msg.starts_with("<details>")) { (true, false) => 0, (true, true) | (false, false) => 1, (false, true) => 2 }
}

/// deliver at the message's priority.
fn deliver_p(own: &Own, sessions: &Sessions, chat: &str, msg: &str, user: bool) -> Option<u64> {
    let p = prio(user, msg);
    brief::with_priority(move || p, || deliver(own, sessions, chat, msg))
}

/// Something the agent said, with the files it pointed to (`![说明](路径)`) sent in their places, and after it the
/// finished files (pictures, documents…) its words name: the agent writes a path, the user gets the file. Steps
/// (`<details>`) and exterior's own lines are not looked at; a named file that is not there stays just words.
fn deliver(own: &Own, sessions: &Sessions, chat: &str, msg: &str) -> Option<u64> {
    let ps = text::pieces(msg);
    let named = if msg.starts_with('<') { vec![] } else { text::mentioned(msg) };
    if let ([text::Piece::Text(t)], true) = (ps.as_slice(), named.is_empty()) { return send(own, sessions, chat, t); }
    let (dev, dir) = { let ss = sessions.lock().unwrap(); ss.get(chat).map(|s| (s.dev.clone(), s.dir.clone())).unwrap_or_default() };
    let mut id = None;
    let mut sent: Vec<String> = vec![];
    for p in ps {
        match p {
            text::Piece::Text(t) => id = send(own, sessions, chat, &t),
            text::Piece::File { alt, path } => {
                if let Err(e) = send_file(own, sessions, chat, &dev, &dir, &alt, &path) {
                    store::log(&format!("file to {chat} failed: {path}: {e}"));
                    send(own, sessions, chat, &if e == text::FILE_MAYBE_SENT { text::file_unsure(&path) } else { text::file_not_sent(&path, &e) });
                }
                sent.push(path);
            }
        }
    }
    for path in named.into_iter().filter(|p| !sent.contains(p)) {
        match send_file(own, sessions, chat, &dev, &dir, "", &path) {
            Ok(()) => {}
            Err(e) if e == text::FILE_MISSING => {}
            Err(e) => {
                store::log(&format!("named file to {chat} failed: {path}: {e}"));
                send(own, sessions, chat, &if e == text::FILE_MAYBE_SENT { text::file_unsure(&path) } else { text::file_not_sent(&path, &e) });
            }
        }
    }
    id
}

/// `exterior send <话题> <内容>` from an agent: signed with the sending topic's name and sent to the other topic
/// (or to any chat brief knows, by its id), files included. Not marked as exterior's own, so the receiving topic's
/// agent gets it.
/// `exterior watch <会话ID>` / `exterior unwatch <会话ID>` / `exterior watch` (list): which chats brief knows (a WeChat
/// group, say) the topic's agent wants to follow. exterior itself waits for their new messages and hands them to the
/// agent in small batches, so the agent needs no polling script of its own.
pub fn watch(from: &str, chat: &str, on: bool) -> Result<String, String> {
    let sessions = LIVE.lock().unwrap().clone().ok_or(text::NOT_READY)?;
    if !sessions.lock().unwrap().get(from).map(|s| !s.deleted).unwrap_or(false) { return Err(text::relay_from_unknown(from)); }
    let mut list: Vec<String> = store::note(from)["watch"].as_array().into_iter().flatten().filter_map(|c| c.as_str().map(String::from)).collect();
    // "--batch 30m": how long this topic's batches gather (off: the default); may come with a chat or alone
    let (chat, batch) = split_batch(chat)?;
    let mut said = String::new();
    if let Some(b) = batch {
        store::note_set(from, "watch_batch", if b == 0 { Value::Null } else { json!(b) });
        store::log(&format!("{from}: watch batch {b}s"));
        said = text::watch_batch_set(b);
    }
    let batch_now = store::note(from)["watch_batch"].as_u64().unwrap_or(0);
    // "--flush [topic]": what that topic's batch has gathered goes to it now, without waiting for --batch
    if let Some(rest) = chat.trim().strip_prefix("--flush") {
        let want = rest.trim().to_string();
        let tid = if want.is_empty() { from.to_string() } else {
            sessions.lock().unwrap().values().find(|t| !t.deleted && (t.name == want || t.tid == want)).map(|t| t.tid.clone()).ok_or_else(|| text::relay_to_unknown(&want, ""))?
        };
        let n = flush_now(&tid);
        store::log(&format!("{from}: watch flush {tid}: {n}"));
        return Ok(text::watch_flushed(if want.is_empty() { None } else { Some(want.as_str()) }, n));
    }
    let chat = watch_entry(&chat);
    // a name instead of an id: the one chat with that name, or the candidates to choose from
    let chat = if chat.is_empty() || chat.starts_with('-') || chat.starts_with("all") || chat.starts_with(brief::TOPIC_PREFIX) { chat } else { resolve_chat(&chat)? };
    let chat = chat.as_str();
    if chat.is_empty() || chat == "--list" {
        if batch.is_some() && chat.is_empty() { return Ok(said); }
        let others: Vec<(String, usize)> = {
            let ss = sessions.lock().unwrap();
            store::notes().iter().filter(|n| n["deleted"] != true && n["topic"].as_str() != Some(from))
                .filter_map(|n| { let k = n["watch"].as_array().map(|a| a.len()).unwrap_or(0);
                    let t = n["topic"].as_str()?; (k > 0).then(|| (ss.get(t).map(|s| s.name.clone()).unwrap_or(t.to_string()), k)) }).collect()
        };
        return Ok(format!("{}{}{}", text::watching(&list), text::watch_batch_note(batch_now), text::watch_others(&others)));
    }
    if chat.starts_with(brief::TOPIC_PREFIX) { return Err(text::WATCH_TOPIC.into()); }
    // an option it does not know (--help, a typo): not a chat
    if chat.starts_with("--") || (chat.starts_with('-') && !on) { return Err(text::WATCH_USAGE.into()); }
    let muted = watch_update(&mut list, chat, on);
    store::note_set(from, "watch", json!(list));
    store::log(&format!("{from}: {} {chat}", if on { "watch" } else { "unwatch" }));
    let done = if on { text::watch_on(chat) } else if muted { text::watch_muted(chat) } else { text::watch_off(chat) };
    Ok(if said.is_empty() { done } else { format!("{done}；{said}") })
}

/// One watch or unwatch on a topic's list; whether it muted a chat. With "all" on, unwatching one chat keeps it out
/// ("-<chat>") and watching it again takes it back in; once no "all" is left, the exclusions go too.
fn watch_update(list: &mut Vec<String>, chat: &str, on: bool) -> bool {
    let excluded = format!("-{chat}");
    let src = chat_source(chat);
    let covered_by_all = list.iter().any(|e| e == "all" || e.strip_prefix("all:") == Some(src));
    list.retain(|c| c != chat && *c != excluded);
    let muted = !on && covered_by_all && !chat.starts_with("all");
    if on && chat.starts_with("all") {
        // the chats it now covers need no entry of their own
        let s = chat.strip_prefix("all:");
        list.retain(|c| c.starts_with("all") || c.starts_with('-') || s.is_some_and(|s| s != chat_source(c)));
    }
    if on { list.push(chat.to_string()); } else if muted { list.push(excluded); }
    // exclusions only mean something under an "all" of their source
    let alls: Vec<String> = list.iter().filter(|e| e.starts_with("all")).cloned().collect();
    list.retain(|e| match e.strip_prefix('-') { Some(c) => alls.iter().any(|a| a == "all" || a.strip_prefix("all:") == Some(chat_source(c))), None => true });
    muted
}

/// Where a chat id comes from, as brief names its sources: tg:… is Telegram, the rest (…@chatroom, wxid_…) WeChat.
fn chat_source(chat: &str) -> &'static str { if chat.starts_with("tg:") { "telegram" } else { "wechat" } }

/// "<chat or --all …> --batch 30m" → the rest and the batch time in seconds (0 for off/default).
fn split_batch(arg: &str) -> Result<(String, Option<u64>), String> {
    let words: Vec<&str> = arg.split_whitespace().collect();
    let Some(i) = words.iter().position(|w| *w == "--batch") else { return Ok((arg.trim().to_string(), None)) };
    let v = words.get(i + 1).copied().unwrap_or("");
    let secs = match v {
        "off" | "0" | "default" => 0,
        _ => {
            let (n, unit) = v.split_at(v.find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len()));
            let n: u64 = n.parse().ok().filter(|n| *n > 0).ok_or_else(|| text::WATCH_BATCH_USAGE.to_string())?;
            n * match unit { "s" => 1, "m" | "" => 60, "h" => 3600, _ => return Err(text::WATCH_BATCH_USAGE.into()) }
        }
    };
    let rest: Vec<&str> = words.iter().enumerate().filter(|(j, _)| *j != i && *j != i + 1).map(|(_, w)| *w).collect();
    Ok((rest.join(" "), Some(secs)))
}

/// What `exterior watch` was given, as kept in the list: a chat id; or "--all [source]" → "all" (every chat, of every
/// source) or "all:<source>" (every chat of that source, e.g. all:wechat), new chats included.
fn watch_entry(arg: &str) -> String {
    let a = arg.trim();
    match a.strip_prefix("--all") {
        Some(rest) => { let src = rest.trim().trim_start_matches("source=").trim(); if src.is_empty() { "all".into() } else { format!("all:{src}") } }
        None => a.to_string(),
    }
}

/// Whether a watch entry covers a message (its chat and source). The Telegram topics exterior serves are never
/// watched: they talk to each other with exterior send.
fn watch_covers(entry: &str, chat: &str, source: &str) -> bool {
    if chat.starts_with(brief::TOPIC_PREFIX) { return false; }
    entry == chat || entry == "all" || entry.strip_prefix("all:").is_some_and(|s| s == source)
}


/// A watched chat's new messages wait this long for more before going to the agent, and at most WATCH_MAX.
const WATCH_QUIET: Duration = Duration::from_secs(20);
const WATCH_MAX: Duration = Duration::from_secs(120);

/// One message from a watched chat, as the agent reads it: "[时间] 发送者：内容".
fn watch_line(m: &Value) -> String {
    let t = m["ts"].as_u64().map(|t| crate::web::fmt_time(t)).unwrap_or_default();
    let kind = m["type"].as_str().filter(|k| !k.is_empty() && *k != "text").map(|k| format!("[{k}] ")).unwrap_or_default();
    format!("[{t}] {}：{kind}{}", m["sender"].as_str().unwrap_or("?"), m["text"].as_str().unwrap_or("").trim())
}

/// One batch as the agent reads it: "群名 → [新消息]" and its lines; several chats one after another, each with its
/// own heading, in the order they first spoke.
fn watch_batch(lines: &[(String, String)]) -> String {
    let mut order: Vec<&str> = vec![];
    for (n, _) in lines { if !order.contains(&n.as_str()) { order.push(n); } }
    order.iter().map(|n| format!("{n} {} {}\n{}", params::get("relay_mark"), text::WATCH_HEADER,
        lines.iter().filter(|(c, _)| c == n).map(|(_, l)| l.as_str()).collect::<Vec<_>>().join("\n"))).collect::<Vec<_>>().join("\n\n")
}

/// What the watched chats said that has not gone to its topic yet, per topic: (chat name, line) in arrival order,
/// when the first and the last came (unix seconds). Kept on disk too (state watch_pend), written before the read mark
/// moves on, so a restart in the middle of a long --batch loses nothing.
#[derive(Clone, Default)]
struct Pend { lines: Vec<(String, String)>, first: u64, at: u64 }
static PEND: Mutex<Option<HashMap<String, Pend>>> = Mutex::new(None);
/// Batches taken out by --flush, for the watcher to hand over.
static READY: Mutex<Vec<(String, Vec<(String, String)>)>> = Mutex::new(Vec::new());

fn pend<T>(f: impl FnOnce(&mut HashMap<String, Pend>) -> T) -> T {
    let mut g = PEND.lock().unwrap();
    let m = g.get_or_insert_with(|| {
        store::state("watch_pend").as_object().map(|o| o.iter().map(|(t, v)| (t.clone(), Pend {
            lines: v["lines"].as_array().into_iter().flatten().filter_map(|l| Some((l[0].as_str()?.to_string(), l[1].as_str()?.to_string()))).collect(),
            first: v["first"].as_u64().unwrap_or(0), at: v["at"].as_u64().unwrap_or(0),
        })).collect()).unwrap_or_default()
    });
    f(m)
}

fn pend_save() {
    let v: serde_json::Map<String, Value> = pend(|m| m.iter().map(|(t, p)| (t.clone(), json!({"lines": p.lines.iter().map(|(n, l)| json!([n, l])).collect::<Vec<_>>(), "first": p.first, "at": p.at}))).collect());
    store::set_state("watch_pend", Value::Object(v));
}

/// `exterior watch --flush`: the topic's gathered batch, taken out now; how many messages it had.
fn flush_now(tid: &str) -> usize {
    let taken = pend(|m| m.remove(tid));
    let n = taken.as_ref().map(|p| p.lines.len()).unwrap_or(0);
    if let Some(p) = taken.filter(|p| !p.lines.is_empty()) { READY.lock().unwrap().push((tid.to_string(), p.lines)); pend_save(); }
    n
}

/// The chats of the user's own Telegram account ("tg:…") reach brief only when they are read: brief asks Telegram
/// for a chat's new messages when /api/messages names it (at most once a minute). A watched one is read here, so its
/// new messages come into brief, and so to the watcher, without anyone having to look.
fn tg_refresher() {
    loop {
        let mut chats: Vec<String> = store::notes().iter().filter(|n| n["deleted"] != true)
            .flat_map(|n| n["watch"].as_array().cloned().unwrap_or_default())
            .filter_map(|c| c.as_str().map(String::from))
            .filter(|c| tg_user_chat(c)).collect();
        chats.sort(); chats.dedup();
        for c in chats { let _ = brief::get(&format!("/api/messages?chat={}&limit=1", urlenc(&c))); }
        std::thread::sleep(TG_REFRESH);
    }
}

/// A chat of the user's own Telegram account (not one of exterior's topics, which are "tgbot:…").
fn tg_user_chat(c: &str) -> bool { c.starts_with("tg:") && !c.starts_with(brief::TOPIC_PREFIX) }
const TG_REFRESH: Duration = Duration::from_secs(30);

fn watcher(sessions: Sessions, own: Own, tx: Sender<Ev>) {
    let latest = || brief::get("/api/messages?limit=1").and_then(|v| v.as_array().and_then(|a| a.iter().filter_map(|m| m["id"].as_u64()).max()));
    let mut last = store::state("watch_after").as_u64().filter(|l| *l > 0).or_else(latest).unwrap_or(0);
    let deliver = |tid: &str, lines: &[(String, String)]| {
        store::log(&format!("watch -> {tid}: {} messages", lines.len()));
        handle(&sessions, &own, &tx, tid, &watch_batch(lines), Src::Other);
    };
    loop {
        // --flush: at once
        let flushed: Vec<(String, Vec<(String, String)>)> = std::mem::take(&mut *READY.lock().unwrap());
        for (tid, lines) in flushed { deliver(&tid, &lines); }
        // topic → its watch entries (chat ids, "all", "all:<source>"); and how long its batches gather, if set
        let mut watched: Vec<(String, Vec<String>)> = vec![];
        let mut batch: HashMap<String, u64> = HashMap::new();
        for n in store::notes().iter().filter(|n| n["deleted"] != true) {
            let l: Vec<String> = n["watch"].as_array().into_iter().flatten().filter_map(|c| c.as_str().map(String::from)).collect();
            let tid = n["topic"].as_str().unwrap_or("").to_string();
            if let Some(b) = n["watch_batch"].as_u64().filter(|b| *b > 0) { batch.insert(tid.clone(), b); }
            if !l.is_empty() { watched.push((tid, l)); }
        }
        if watched.is_empty() && pend(|m| m.is_empty()) {
            // nothing followed: keep the mark current, so a new watch starts from now, not from old messages
            std::thread::sleep(Duration::from_secs(5));
            if let Some(l) = latest() { last = last.max(l); store::set_state("watch_after", json!(last)); }
            continue;
        }
        match brief::call("GET", &format!("/api/wait?after_id={last}&timeout=5&limit=500"), None) {
            Ok(v) => {
                let now = store::now();
                let mut got = false;
                // topics in focus mode (exterior reject): their watched chats' messages do not reach them
                let refusing: HashSet<String> = reject::topics().into_iter().collect();
                let mut refused: HashMap<String, u64> = HashMap::new();
                for m in v.as_array().into_iter().flatten() {
                    last = last.max(m["id"].as_u64().unwrap_or(0));
                    let (chat, source) = (m["chat"].as_str().unwrap_or(""), m["source"].as_str().unwrap_or(""));
                    // each topic once, however many of its entries cover the chat
                    let out = format!("-{chat}");
                    for (tid, _) in watched.iter().filter(|(_, l)| !l.contains(&out) && l.iter().any(|e| watch_covers(e, chat, source))) {
                        if refusing.contains(tid) { *refused.entry(tid.clone()).or_default() += 1; continue; }
                        let name = m["chat_name"].as_str().filter(|n| !n.is_empty()).unwrap_or(chat).to_string();
                        pend(|p| { let e = p.entry(tid.clone()).or_insert_with(|| Pend { lines: vec![], first: now, at: now }); e.lines.push((name, watch_line(m))); e.at = now; });
                        got = true;
                    }
                }
                // what was read is kept before the mark moves past it
                if got { pend_save(); }
                for (tid, n) in refused { reject::count(&tid, n); }
            }
            Err(_) => std::thread::sleep(params::secs("reconnect_s")),
        }
        store::set_state("watch_after", json!(last));
        // default: once the chat is quiet for a moment (at most WATCH_MAX); with --batch: everything that came within it
        let now = store::now();
        let ready: Vec<(String, Vec<(String, String)>)> = pend(|p| {
            let due: Vec<String> = p.iter().filter(|(t, e)| match batch.get(*t) {
                Some(b) => now >= e.first + b,
                None => now >= e.at + WATCH_QUIET.as_secs() || now >= e.first + WATCH_MAX.as_secs(),
            }).map(|(t, _)| t.clone()).collect();
            due.into_iter().filter_map(|t| p.remove(&t).map(|e| (t, e.lines))).collect()
        });
        if !ready.is_empty() { pend_save(); }
        for (tid, lines) in ready { deliver(&tid, &lines); }
    }
}

/// `exterior topic open <name>` / `exterior topic close <name or chat>`: a topic made as the user (brief user_topic)
/// for another agent to work in, and closing it when the work is done (brief release).
pub fn topic_cmd(what: &str, name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() || name.starts_with('-') { return Err(text::TOPIC_USAGE.into()); }
    let err = |(c, v): (u16, Value)| format!("{c} {}", v["error"].as_str().or(v["message"].as_str()).map(String::from).unwrap_or_else(|| v.to_string()));
    match what {
        // `exterior topic open <话题> [--agent X] [--model M]`: the new topic starts on that agent (one of the device's
        // agents, else nothing is opened), and M is its topic model, as `topic model` would set it. Without them: the
        // settings new_topic_agent / new_topic_model; with neither, the device's first agent and no model
        "open" => {
            let (name, want_agent, want_model, want_dev, fork) = open_args(name)?;
            if name.is_empty() { return Err(text::TOPIC_USAGE.into()); }
            if let Some(src) = fork {
                if want_agent.is_some() || want_dev.is_some() { return Err(text::FORK_OPTS.into()); }
                let (chat, link) = fork_open(&name, &src, want_model.as_deref())?;
                return Ok(text::topic_opened(&name, &chat, &link));
            }
            let on_default = want_dev.as_deref().is_none_or(|d| store::default_device().is_some_and(|x| x["name"] == d));
            // the settings' default agent and model belong to the default device
            let (agent, model) = if on_default { open_pick(want_agent, want_model, &params::get("new_topic_agent"), &params::get("new_topic_model")) } else { (want_agent, want_model) };
            let defdev = match &want_dev { Some(d) => store::device(d).ok_or_else(|| text::device_missing(d))?, None => store::default_device().ok_or(text::NO_DEVICE)? };
            if let Some(a) = &agent {
                if store::agent(&defdev, a).is_none() { return Err(text::no_such_agent(a, &agent_names(defdev["name"].as_str().unwrap_or("")).join("、"))); }
            }
            // a topic of that name already: not opened again (its agent and model are its own)
            if let Some(s) = LIVE.lock().unwrap().clone() { if name_taken(&s.lock().unwrap(), &name) { return Err(text::topic_exists(&name)); } }
            let v = brief::post("/api/bots/user_topic", json!({"name": name})).map_err(err)?;
            let chat = v["chat"].as_str().unwrap_or("").to_string();
            // set before anything starts it (the timed refresh may have noted it already, with the first agent): its
            // first process starts on this agent and model, as the note says; no process is started here
            if !chat.is_empty() {
                let claude = agent.as_deref().or(defdev["agents"][0]["name"].as_str()).and_then(|a| store::agent(&defdev, a)).is_some_and(|r| r["kind"] == "claude");
                // on another device than the default: noted before anything starts it, with that device's first agent
                if want_dev.is_some() && store::note(&chat)["session"].is_null() {
                    store::note_set(&chat, "device", defdev["name"].clone());
                    store::note_set(&chat, "dir", Value::Null);
                    if agent.is_none() { store::note_set(&chat, "agent", defdev["agents"][0]["name"].clone()); }
                    // the timed refresh may have taken it on already, on the default device
                    if let Some(l) = LIVE.lock().unwrap().clone() {
                        if let Some(t) = l.lock().unwrap().get_mut(&chat) {
                            if t.agent.is_none() { t.dev = defdev["name"].as_str().unwrap_or("").to_string(); t.dir = dir_for(&t.dev, &chat, &t.name); store::note_set(&chat, "dir", json!(t.dir)); }
                        }
                    }
                }
                if open_note(&chat, agent.as_deref(), model.as_deref(), claude) {
                    store::log(&format!("open {name}: agent {}, model {}", agent.as_deref().unwrap_or("-"), model.as_deref().unwrap_or("-")));
                }
            }
            if let Some(s) = LIVE.lock().unwrap().clone() { refresh(&s); }
            Ok(text::topic_opened(&name, v["chat"].as_str().unwrap_or("?"), v["link"].as_str().unwrap_or("")))
        }
        // `exterior topic agent <话题> <agent>`: switch a topic's agent as the user would with /exterior_agent (the
        // context is handed over); only between turns, so a running turn is never cut off
        "agent" => {
            let (topic, want) = name.rsplit_once(char::is_whitespace).map(|(t, a)| (t.trim(), a.trim())).ok_or(text::TOPIC_USAGE)?;
            let to = topic.to_string();
            let sessions = LIVE.lock().unwrap().clone().ok_or(text::NOT_READY)?;
            let (own, tx) = CORE.lock().unwrap().clone().ok_or(text::NOT_READY)?;
            let chat = {
                let ss = sessions.lock().unwrap();
                let s = ss.values().find(|t| !t.deleted && (t.name == to || t.tid == to)).ok_or_else(|| text::relay_to_unknown(&to, ""))?;
                if s.pending || s.hold { return Err(text::topic_busy(&to)); }
                s.tid.clone()
            };
            let here = store::note(&chat)["device"].as_str().unwrap_or("").to_string();
            // `设备/agent`: moved to that device (as /exterior_agent does)
            if let Some((dn, a)) = want.split_once('/').map(|(d, a)| (d.trim(), a.trim())).filter(|(d, _)| *d != here) {
                let d = store::device(dn).ok_or_else(|| text::device_missing(dn))?;
                if store::agent(&d, a).is_none() { return Err(text::no_such_agent(a, &agent_names(dn).join("、"))); }
                handle(&sessions, &own, &tx, &chat, &format!("/{OWN}agent {dn}/{a}"), Src::User);
                return Ok(text::topic_agent_set(&to, &format!("{dn}/{a}")));
            }
            let want = want.split_once('/').map(|(_, a)| a.trim()).unwrap_or(want);
            let dev = store::device(&here);
            if dev.as_ref().and_then(|d| store::agent(d, want)).is_none() { return Err(text::no_such_agent(want, &agent_names(&here).join("、"))); }
            if store::note(&chat)["agent"].as_str() == Some(want) { return Ok(text::already_agent(want)); }
            let same = dev.as_ref().is_some_and(|d| {
                let cmd = |n: &str| store::agent(d, n).and_then(|a| Some((a["kind"].clone(), a["command"].as_str()?.to_string())));
                match (store::note(&chat)["agent"].as_str().and_then(cmd), cmd(want)) { (Some((k1, c1)), Some((k2, c2))) => k1 == k2 && agents::same_program(&c1, &c2), _ => false }
            });
            handle(&sessions, &own, &tx, &chat, &format!("/{OWN}agent {want}"), Src::User);
            Ok(if same { text::topic_agent_same(&to, want) } else { text::topic_agent_set(&to, want) })
        }
        // `exterior topic model <话题> <模型>`: as the user's /model in that topic (claude keeps it in the note, so a
        // restart uses it again); only between turns, like `topic agent`
        "model" => {
            let (topic, want) = name.rsplit_once(char::is_whitespace).map(|(t, m)| (t.trim(), m.trim())).ok_or(text::TOPIC_USAGE)?;
            if topic.is_empty() || want.is_empty() { return Err(text::TOPIC_USAGE.into()); }
            let to = topic.to_string();
            let sessions = LIVE.lock().unwrap().clone().ok_or(text::NOT_READY)?;
            let (own, tx) = CORE.lock().unwrap().clone().ok_or(text::NOT_READY)?;
            let chat = {
                let ss = sessions.lock().unwrap();
                let s = ss.values().find(|t| !t.deleted && (t.name == to || t.tid == to)).ok_or_else(|| text::relay_to_unknown(&to, ""))?;
                if s.pending || s.hold { return Err(text::topic_busy(&to)); }
                s.tid.clone()
            };
            handle(&sessions, &own, &tx, &chat, &format!("/model {want}"), Src::User);
            Ok(text::topic_model_set(&to, want))
        }
        "close" => {
            let to = name.to_string();
            let chat = if to.starts_with(brief::TOPIC_PREFIX) { to.clone() } else {
                let sessions = LIVE.lock().unwrap().clone().ok_or(text::NOT_READY)?;
                let ss = sessions.lock().unwrap();
                ss.values().find(|t| !t.deleted && t.name == to).map(|t| t.tid.clone()).ok_or_else(|| text::relay_to_unknown(&to, ""))?
            };
            brief::post("/api/bots/release", json!({"chat": chat})).map_err(err)?;
            // a closed topic's work is over: end its agent too (mid-turn or idle), or it keeps working and reporting;
            // its session stays, so a later message in the topic resumes it
            if let Some(sessions) = LIVE.lock().unwrap().clone() {
                if let Some(s) = sessions.lock().unwrap().get_mut(&chat) {
                    if let Some(a) = s.agent.as_mut() {
                        a.stop(); a.kill();
                        store::log(&format!("topic closed, closing process of {}", s.name));
                    }
                    if s.agent.is_some() || s.pending { set_status(&s.tid, st::STOPPED); }
                    s.agent = None; s.gen += 1; s.pending = false;
                }
            }
            Ok(text::topic_closed(&to, &chat))
        }
        _ => Err(text::TOPIC_USAGE.into()),
    }
}

/// `exterior draft <chat id or name> <text>`, `exterior draft list`, `exterior draft rm <id>`: brief's drafts, the
/// replies the user reads and sends himself.
pub fn draft_cmd(to: &str, body: &str) -> Result<String, String> {
    let err = |(c, v): (u16, Value)| format!("{c} {}", v["error"].as_str().or(v["message"].as_str()).map(String::from).unwrap_or_else(|| v.to_string()));
    let to = to.trim();
    match to {
        "" => Err(text::DRAFT_USAGE.into()),
        "list" => {
            let v = brief::call("GET", "/api/drafts", None).map_err(err)?;
            let l = v.as_array().cloned().or_else(|| v["drafts"].as_array().cloned()).unwrap_or_default();
            if l.is_empty() { return Ok(text::NO_DRAFTS.into()); }
            Ok(l.iter().map(|d| format!("#{} {} · {}", d["id"], d["chat_name"].as_str().or(d["chat"].as_str()).unwrap_or("?"),
                d["body"].as_str().unwrap_or("").replace('\n', " ").chars().take(60).collect::<String>())).collect::<Vec<_>>().join("\n"))
        }
        "rm" => {
            let id = body.trim().trim_start_matches('#');
            if id.is_empty() { return Err(text::DRAFT_USAGE.into()); }
            brief::call("DELETE", &format!("/api/drafts/{id}"), None).map_err(err)?;
            Ok(text::draft_removed(id))
        }
        chat => {
            if body.trim().is_empty() { return Err(text::DRAFT_USAGE.into()); }
            let id = draft_chat(chat)?;
            let v = brief::post("/api/drafts", json!({"chat": id, "body": body})).map_err(err)?;
            Ok(text::draft_saved(&id, &v["id"].to_string()))
        }
    }
}

/// A chat by its id, or by its name (a group's name, a contact's remark) looked up in brief. A name must match exactly
/// one chat; otherwise the candidates are listed for the user to pick, nothing is guessed.
fn draft_chat(c: &str) -> Result<String, String> { resolve_chat(c) }

fn resolve_chat(c: &str) -> Result<String, String> {
    let c = c.trim();
    let v = brief::get(&format!("/api/chats?q={}&limit=50", urlenc(c))).unwrap_or(Value::Null);
    let l = v.as_array().cloned().or_else(|| v["chats"].as_array().cloned()).unwrap_or_default();
    let found: Vec<(String, String)> = l.iter().filter_map(|x| Some((x["chat"].as_str().or(x["id"].as_str())?.to_string(), x["name"].as_str().unwrap_or("").trim().to_string()))).collect();
    pick_chat(c, &found)
}

/// The choice among brief's search results (id, name) for what the user wrote.
fn pick_chat(c: &str, found: &[(String, String)]) -> Result<String, String> {
    if found.iter().any(|(id, _)| id == c) { return Ok(c.to_string()); }
    let exact: Vec<&(String, String)> = found.iter().filter(|(_, n)| n == c).collect();
    let list = |l: &[&(String, String)]| l.iter().map(|(id, n)| format!("{n}（{id}）")).collect::<Vec<_>>().join("、");
    match exact.len() {
        1 => Ok(exact[0].0.clone()),
        0 => {
            // something that looks like an id (ASCII, no spaces) is taken as one; a name nobody has is not guessed at
            let id_like = !c.is_empty() && c.is_ascii() && !c.contains(char::is_whitespace);
            if id_like { return Ok(c.to_string()); }
            let near: Vec<&(String, String)> = found.iter().take(10).collect();
            Err(if near.is_empty() { text::draft_no_chat(c) } else { text::chat_candidates(c, &list(&near)) })
        }
        _ => Err(text::draft_many_chats(c, &list(&exact))),
    }
}

fn urlenc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

pub fn relay(from: &str, to: &str, body: &str) -> Result<String, String> {
    let sessions = LIVE.lock().unwrap().clone().ok_or(text::NOT_READY)?;
    let to = to.trim();
    // a topic opened a moment ago (an agent handing off a task) is not in the list until the next refresh: do it now
    if !sessions.lock().unwrap().values().any(|t| !t.deleted && (t.name == to || t.tid == to)) { refresh(&sessions); }
    let (name, dev, dir, target, names) = {
        let ss = sessions.lock().unwrap();
        let s = ss.get(from).filter(|s| !s.deleted).ok_or_else(|| text::relay_from_unknown(from))?;
        let target = ss.values().find(|t| !t.deleted && (t.name == to || t.tid == to)).map(|t| t.tid.clone());
        let names: Vec<String> = ss.values().filter(|t| !t.deleted).map(|t| t.name.clone()).collect();
        (s.name.clone(), s.dev.clone(), s.dir.clone(), target, names)
    };
    // a name no topic has is an error, with the names close to it: nothing is sent anywhere by guess
    let target = target.or_else(|| to.contains(':').then(|| to.to_string())).ok_or_else(|| text::relay_to_unknown(to, &near_names(to, &names).join("、")))?;
    if body.trim().is_empty() { return Err(text::RELAY_EMPTY.into()); }
    // a topic that refuses the sender (exterior reject): nothing is sent or handed over, the sender is told so
    let to_name = sessions.lock().unwrap().get(&target).filter(|t| !t.deleted).map(|t| t.name.clone());
    if let Some(to_name) = to_name {
        if let Some(r) = reject::refuses(&target, &[name.as_str(), from]) {
            store::log(&format!("relay {name} -> {to_name}: refused (reject)"));
            return Err(text::rejected(r["owner"].as_str().unwrap_or("")));
        }
    }
    let own: Own = Arc::new(Mutex::new(HashSet::new()));
    // a file mark whose file is not there is text (an example of the syntax, say): it goes as it was written. Files
    // that cannot go are said at the end; the rest of the message still goes
    let mut pieces: Vec<text::Piece> = vec![];
    for p in text::pieces(&format!("{name} {} {}", params::get("relay_mark"), body.trim())) {
        let missing = match &p { text::Piece::File { path, .. } => store::device(&dev).map(|d| crate::host::read_file(&d, path, &dir, 0).err() == Some(text::FILE_MISSING.into())).unwrap_or(false), _ => false };
        match (p, missing, pieces.last_mut()) {
            (text::Piece::File { alt, path }, true, Some(text::Piece::Text(t))) => t.push_str(&format!("![{alt}]({path})")),
            (text::Piece::File { alt, path }, true, _) => pieces.push(text::Piece::Text(format!("![{alt}]({path})"))),
            (text::Piece::Text(s), _, Some(text::Piece::Text(t))) => t.push_str(&s),
            (p, _, _) => pieces.push(p),
        }
    }
    // to one of exterior's topics, text only: handed to its agent here and now; the copy in Telegram (for the
    // user to see) follows at the lowest priority, marked as exterior's own so it is not taken in a second time
    let to_topic = sessions.lock().unwrap().get(&target).filter(|t| !t.deleted).map(|t| t.name.clone());
    if let (Some(to_name), false) = (&to_topic, pieces.iter().any(|p| matches!(p, text::Piece::File { .. }))) {
        let (own, tx) = CORE.lock().unwrap().clone().ok_or(text::NOT_READY)?;
        let all: String = pieces.iter().map(|p| match p { text::Piece::Text(t) => t.as_str(), _ => "" }).collect();
        store::append("messages.jsonl", &json!({"time": store::now(), "from": name, "to": to_name, "text": body.trim().chars().take(500).collect::<String>()}));
        {
            let (sessions, own, tx, t, all) = (sessions.clone(), own.clone(), tx.clone(), target.clone(), all.clone());
            RELAY_IN.lock().unwrap().get_or_insert_with(Inbound::default).push(&target, move || handle(&sessions, &own, &tx, &t, &all, Src::Other));
        }
        queue_copy(&sessions, &own, &target, &all);
        store::log(&format!("relay {name} -> {to} (in process)"));
        return Ok(text::relayed(to));
    }
    let mut failed: Vec<String> = vec![];
    for p in pieces {
        match p {
            // a running agent's message to another topic: nobody is waiting for it, it queues like the agents' steps
            text::Piece::Text(t) => for part in text::pack(vec![t]) { brief::with_urgency(|| false, || post(&sessions, &target, "/api/send", json!({"chat": target, "text": part})))?; },
            text::Piece::File { alt, path } => if let Err(e) = brief::with_urgency(|| false, || send_file(&own, &sessions, &target, &dev, &dir, &alt, &path)) { failed.push(format!("{path}：{e}")); },
        }
    }
    store::log(&format!("relay {name} -> {to}"));
    if !failed.is_empty() { return Err(text::relay_files_failed(to, &failed.join("；"))); }
    Ok(text::relayed(to))
}

/// `exterior reject on|off|allow|unallow|status <目标话题> …` (and /exterior_reject in a topic, `user`: from the user
/// himself, where the target may be left out: that topic). Always one named topic. Turning it off: an agent only with
/// --approved-by-user and never once locked; locking: only the user; a locked topic's settings only the user changes.
pub fn reject_cmd(from: &str, what: &str, rest: &str, user: bool) -> Result<String, String> {
    let sessions = LIVE.lock().unwrap().clone().ok_or(text::NOT_READY)?;
    let c = reject::parse(what, rest)?;
    let find = |w: &str| -> Option<(String, String)> {
        sessions.lock().unwrap().values().find(|t| !t.deleted && (t.name == w || t.tid == w)).map(|t| (t.tid.clone(), t.name.clone()))
    };
    let unknown = |w: &str| {
        let names: Vec<String> = sessions.lock().unwrap().values().filter(|t| !t.deleted).map(|t| t.name.clone()).collect();
        text::relay_to_unknown(w, &near_names(w, &names).join("、"))
    };
    let by = if user { "Yao".to_string() } else { find(from).map(|x| x.1).unwrap_or_else(|| from.to_string()) };
    // the target, and for allow/unallow the sender after it: names may have spaces, so the split where both are topics
    let ((tid, name), sender) = if matches!(c.action.as_str(), "allow" | "unallow") {
        let w: Vec<&str> = c.names.split_whitespace().collect();
        (1..w.len()).find_map(|k| Some((find(&w[..k].join(" "))?, find(&w[k..].join(" "))?))).map(|(t, s)| (t, Some(s)))
            .ok_or_else(|| text::REJECT_ALLOW_ARGS.to_string())?
    } else if c.names.is_empty() {
        // only the user, in the topic itself, may leave it out
        (if user { find(from) } else { None }.ok_or_else(|| text::REJECT_NO_TARGET.to_string())?, None)
    } else {
        (find(&c.names).ok_or_else(|| unknown(&c.names))?, None)
    };
    let cur = reject::get(&tid);
    let locked = cur.as_ref().is_some_and(|r| r["lock"] == true);
    if c.action != "status" && locked && !user { return Err(text::reject_locked(&name)); }
    match c.action.as_str() {
        "on" => {
            if c.lock && !user { return Err(text::REJECT_LOCK_USER.into()); }
            let allow = match &c.allow {
                Some(l) => Some(l.iter().map(|a| find(a).ok_or_else(|| unknown(a))).collect::<Result<Vec<_>, _>>()?),
                None => None,
            };
            // the new guy: a topic of that name, opened right now (as `exterior topic open` would) if there is none yet,
            // so the senders turned away can reach it at once
            if let Some(o) = &c.owner {
                if find(o).is_none() {
                    topic_cmd("open", o).map_err(|e| text::reject_new_guy_failed(o, &e))?;
                    refresh(&sessions);
                    store::log(&format!("{name}: reject on, new guy {o} opened"));
                }
            }
            let r = reject::on(&tid, allow, c.owner.as_deref(), c.lock);
            store::log(&format!("{name}: reject on (allow {}, owner {:?}, lock {}) by {by}", r["allow"], r["owner"], r["lock"]));
            Ok(text::reject_status(&name, Some(&r)))
        }
        "allow" | "unallow" => {
            let (stid, sname) = sender.unwrap_or_default();
            if cur.is_none() { return Err(text::reject_not_on(&name)); }
            reject::allow(&tid, &stid, &sname, c.action == "allow");
            store::log(&format!("{name}: reject {} {sname} by {by}", c.action));
            Ok(text::reject_status(&name, reject::get(&tid).as_ref()))
        }
        "off" => {
            if !user && !c.approved { return Err(text::REJECT_NEEDS_APPROVAL.into()); }
            let old = reject::off(&tid).ok_or_else(|| text::reject_not_on(&name))?;
            store::log(&format!("{name}: reject off by {by}"));
            Ok(text::reject_off(&name, &old))
        }
        _ => Ok(text::reject_status(&name, cur.as_ref())),
    }
}

/// The topic was deleted in Telegram: close the session, delete nothing.
fn gone(sessions: &Sessions, chat: &str) {
    if let Some(s) = sessions.lock().unwrap().get_mut(chat) {
        if !s.deleted { store::log(&format!("topic deleted: {} ({chat}); session closed", s.name)); }
        s.deleted = true;
        if let Some(a) = s.agent.as_mut() { a.kill(); }
        s.agent = None;
        store::note_set(&s.tid, "deleted", json!(true));
        store::note_set(&s.tid, "status", json!(st::DELETED));
    }
}

/// A topic's title as a folder name. `windows`: also without the characters Windows does not allow in names.
fn safe(name: &str, windows: bool) -> String {
    let s: String = name.trim().chars().map(|c| if matches!(c, '/' | ':' | '\\' | '\0') || (windows && (matches!(c, '<' | '>' | '"' | '|' | '?' | '*') || c.is_control())) { '_' } else { c }).collect();
    let s = if windows { s.trim_end_matches([' ', '.']).trim_matches('.').to_string() } else { s.trim_matches('.').to_string() };
    if s.is_empty() { text::UNNAMED_TOPIC.into() } else { s }
}

/// The folder of a topic on its device: what its note says; else <root>/<title>; the global topic has its own folder.
fn dir_for(dev: &str, tid: &str, name: &str) -> String {
    if let Some(d) = store::note(tid)["dir"].as_str() { return d.to_string(); }
    let Some(device) = store::device(dev) else { return String::new() };
    if name.trim() == params::get("global_topic") { return crate::prompt::global_dir(&device); }
    let root = crate::prompt::root(&device);
    let taken: Vec<String> = store::notes().iter().filter(|n| n["topic"] != tid).filter_map(|n| n["dir"].as_str().map(String::from)).collect();
    let mut d = format!("{root}/{}", safe(name, cfg!(windows) && crate::host::is_local(&device)));
    let reserved = [params::get("global_dir"), params::get("knowledge_dir")];
    if taken.contains(&d) || reserved.iter().any(|r| r == name.trim()) { d = format!("{d}-{}", brief::topic_id(tid)); }
    d
}

/// Bring the session list in line with brief's topics (new, renamed, deleted).
fn refresh(sessions: &Sessions) {
    let Some(list) = brief::get("/api/bots") else { return };
    let Some(defdev) = store::default_device() else { return };
    let mut ss = sessions.lock().unwrap();
    for t in list.as_array().into_iter().flatten() {
        let chat = t["chat"].as_str().unwrap_or("").to_string();
        if !(t["mine"] == true && t["user_created"] == true) { continue; }
        let name = t["name"].as_str().unwrap_or("").trim_start_matches(brief::DONE_MARK).to_string();
        if t["deleted"] == true {
            if let Some(s) = ss.get_mut(&chat) { if let Some(a) = s.agent.as_mut() { a.kill(); } s.agent = None; s.deleted = true; }
            if store::note(&chat)["topic"].is_string() { store::note_set(&chat, "deleted", json!(true)); store::note_set(&chat, "status", json!(st::DELETED)); }
            continue;
        }
        if let Some(l) = t["link"].as_str() { if store::note(&chat)["link"].as_str() != Some(l) && store::note(&chat)["topic"].is_string() { store::note_set(&chat, "link", json!(l)); } }
        match ss.get_mut(&chat) {
            Some(s) => if s.name != name {
                store::log(&format!("renamed {} -> {name}", s.name));
                migrate_name(&s.name, &name);
                s.name = name.clone();
                store::note_set(&chat, "name", json!(name));
            },
            None => {
                let n = store::note(&chat);
                let dev = n["device"].as_str().map(String::from).filter(|d| store::device(d).is_some())
                    .unwrap_or_else(|| defdev["name"].as_str().unwrap_or("").to_string());
                let dir = dir_for(&dev, &chat, &name);
                if n["topic"].is_null() {
                    store::note_set(&chat, "topic", json!(chat));
                    store::note_set(&chat, "created", json!(store::now()));
                    store::note_set(&chat, "status", json!(st::NEW));
                    store::log(&format!("new session {name} ({chat}) -> {dir}"));
                }
                store::note_set(&chat, "name", json!(name));
                store::note_set(&chat, "device", json!(dev));
                store::note_set(&chat, "dir", json!(dir));
                if let Some(l) = t["link"].as_str() { store::note_set(&chat, "link", json!(l)); }
                if store::note(&chat)["agent"].is_null() {
                    if let Some(first) = store::device(&dev).and_then(|d| d["agents"][0]["name"].as_str().map(String::from)) { store::note_set(&chat, "agent", json!(first)); }
                }
                ss.insert(chat.clone(), Session { tid: chat, name, dev, dir, agent: None, gen: 0, pending: false, deleted: false, active: Instant::now(), user: false, hold: false });
            }
        }
    }
}

/// Start the topic's current agent: resume its session if it has one.
fn start_agent(s: &mut Session, tx: &Sender<Ev>) -> Result<(), String> {
    let dev = store::device(&s.dev).ok_or_else(|| text::device_missing(&s.dev))?;
    let n = store::note(&s.tid);
    let name = n["agent"].as_str().unwrap_or("").to_string();
    let row = store::agent(&dev, &name).ok_or_else(|| text::agent_missing(&s.dev, &name))?;
    let kind = Kind::parse(row["kind"].as_str().unwrap_or("")).ok_or(text::BAD_KIND)?;
    let resume = n["session"].as_str().map(String::from);
    // cc0 picked cc6 last time: the session lives in cc6, so resume through cc6
    let run_row = n["resolved"].as_str().and_then(|r| store::agent(&dev, r)).unwrap_or(row.clone());
    s.gen += 1;
    let prompt = crate::prompt::session_text(&dev, &s.name, &s.tid, &s.dir)?;
    let spec = Spec { tid: s.tid.clone(), prompt, topic: s.name.clone(), dev: dev.clone(), dir: s.dir.clone(),
                      command: run_row["command"].as_str().unwrap_or("").to_string(), kind, gen: s.gen, resume: resume.clone(),
                      effort: n["effort"].as_str().map(String::from), fork: n["fork_session"] == true && resume.is_some() };
    store::log(&format!("start {} ({}) for {} in {} resume {:?}", run_row["name"], spec.command, s.name, s.dir, resume));
    s.agent = Some(Agent::start(spec, tx.clone())?);
    // a copy is made once: the copy's own session id comes back from the agent and is resumed from then on
    store::note_set(&s.tid, "fork_session", Value::Null);
    set_status(&s.tid, st::RUNNING);
    Ok(())
}

/// exterior's own commands carry its name, so every other command belongs to the topic's agent.
pub const OWN: &str = "exterior_";

/// "design-sync" → "design_sync": Telegram allows only lowercase letters, digits and _ in a command.
fn menu_name(orig: &str) -> String {
    let mut n: String = orig.to_lowercase().chars().map(|c| if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' { c } else { '_' }).collect();
    n.truncate(COMMAND_NAME_MAX);
    n
}

/// The "/" menu and the agents' command lists. Every agent's commands are read as it lists them: claude's from
/// initialize, pi's from get_commands plus the table (agents::BUILTINS), codex's from the table, agy's from
/// available_commands_update plus `agy -p /help`. The group's menu shows only the few they all have, plus exterior's
/// own; /commands shows the topic's agent's full list. The topic's current agent decides what a command does.
pub fn build_menu() -> Result<usize, String> {
    let dev = store::default_device().ok_or(text::NO_DEVICE)?;
    let has = |k: Kind| dev["agents"].as_array().into_iter().flatten().any(|a| a["kind"] == k.name());
    // menu name → (agent kind → the agent's own name for it): how a typed command reaches the topic's agent
    let mut map = serde_json::Map::new();
    // each agent's full list, in its own words, for /commands: kind → [[menu name, description]]
    let mut lists = serde_json::Map::new();
    let root = crate::prompt::root(&dev);
    // agy's command-line commands (/usage…): not ACP commands, each is run on its own (agents::agy_cli)
    let mut agy_cli: Vec<String> = vec![];
    for kind in Kind::ALL {
        let Some(row) = dev["agents"].as_array().into_iter().flatten().find(|a| a["kind"] == kind.name()) else { continue };
        let cmd = row["command"].as_str().unwrap_or("");
        let table = agents::BUILTINS.iter().filter(|(k, _)| *k == kind).map(|(_, n)| (n.to_string(), agents::builtin_desc(kind, n), false));
        let own = agents::commands(&dev, &root, cmd, kind).into_iter().map(|(n, d)| (n, d, false));
        let cli = if kind == Kind::Agy { agents::agy_cli_commands(&dev, &root, cmd) } else { vec![] }.into_iter().map(|(n, d)| (n, d, true));
        let mut list: Vec<Value> = vec![];
        for (orig, d, is_cli) in table.chain(own).chain(cli) {
            let tg = menu_name(&orig);
            if tg.is_empty() || tg.starts_with(OWN) { continue; }
            let e = map.entry(tg.clone()).or_insert_with(|| json!({}));
            if !e[kind.name()].is_null() { continue; }
            e[kind.name()] = json!(orig);
            if is_cli { agy_cli.push(tg.clone()); }
            list.push(json!([tg, d.trim().replace('\n', " ")]));
        }
        lists.insert(kind.name().into(), Value::Array(list));
    }
    if map.is_empty() { return Err(text::NO_COMMANDS.into()); }
    // Telegram has one menu for the whole group: only what every agent has (and is used often), plus exterior's own.
    // Everything else works when typed, and /commands lists the topic's agent's full set.
    let mut cmds = vec![json!({"command": "commands", "description": text::MENU_COMMANDS})];
    for n in MENU_COMMON { if map.contains_key(*n) { cmds.push(json!({"command": n, "description": text::builtin_desc(n)})); } }
    cmds.push(json!({"command": format!("{OWN}stop"), "description": text::MENU_STOP}));
    cmds.push(json!({"command": format!("{OWN}exit"), "description": text::MENU_EXIT}));
    cmds.push(json!({"command": format!("{OWN}agent"), "description": text::MENU_AGENT}));
    if has(Kind::Claude) { cmds.push(json!({"command": format!("{OWN}account"), "description": text::MENU_ACCOUNT})); }
    cmds.push(json!({"command": format!("{OWN}reject"), "description": text::MENU_REJECT}));
    let n = cmds.len();
    brief::post("/api/bots/commands", json!({"commands": cmds})).map_err(|(c, v)| format!("{c} {v}"))?;
    store::set_state("menu", Value::Object(map));
    store::set_state("commands", Value::Object(lists));
    store::set_state("agy_cli", json!(agy_cli));
    store::set_state("menu_time", json!(store::now()));
    Ok(n)
}

/// The agents' commands that go into the group's menu: the ones they all have and that are used most.
const MENU_COMMON: &[&str] = &["model", "compact", "new", "clear", "resume", "usage"];
/// /commands shows this many to a page.
const COMMANDS_PAGE: usize = 20;

/// /commands [page]: the topic's agent's full list, in its own words, as buttons that send the command as it is.
fn commands_page(kind: Kind, agent: &str, page: usize) -> (String, Value) {
    let all = store::state("commands")[kind.name()].as_array().cloned().unwrap_or_default();
    let pages = all.len().div_ceil(COMMANDS_PAGE).max(1);
    let page = page.clamp(1, pages);
    let shown: Vec<&Value> = all.iter().skip((page - 1) * COMMANDS_PAGE).take(COMMANDS_PAGE).collect();
    let mut t = text::commands_head(agent, kind.label(), all.len(), page, pages);
    for c in &shown {
        let (n, d) = (c[0].as_str().unwrap_or(""), c[1].as_str().unwrap_or(""));
        t.push_str(&format!("\n/{n}{}", if d.is_empty() { String::new() } else { format!(" — {d}") }));
    }
    let mut rows = in_rows(shown.iter().map(|c| { let n = c[0].as_str().unwrap_or(""); (format!("/{n}"), format!("/{n}")) }).collect(), 3);
    let mut nav = vec![];
    if page > 1 { nav.push((text::PAGE_PREV.to_string(), format!("/commands {}", page - 1))); }
    if page < pages { nav.push((text::PAGE_NEXT.to_string(), format!("/commands {}", page + 1))); }
    if !nav.is_empty() { rows.push(nav); }
    (t, buttons(rows))
}

/// Agent output → Telegram. No live editing: what the agent says is sent as it is said. A paragraph is done when the
/// agent pauses (pause_ms); paragraphs of one topic within merge_s go out together as one message, and whatever is
/// left goes out at once when the turn ends. This thread only gathers; each topic's sender (Lanes) sends, so one
/// topic's slow send does not hold up the others. Every send waits its turn in brief's queue.
/// Seconds between edits of a retry status message.
const RETRY_EDIT: u64 = 30;
/// The latest text of each topic's retry status message (see status_line).
static RETRY_TXT: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

/// One status message per turn for retries: the first notice sends it, later ones edit it in place. `last`: the
/// turn is over, the next retry starts a new message.
fn status_line(lanes: &mut Lanes, own: &Own, sessions: &Sessions, tid: &str, t: &str, last: bool) {
    if !t.is_empty() { RETRY_TXT.lock().unwrap().get_or_insert_with(HashMap::new).insert(tid.to_string(), t.to_string()); }
    let (own, sessions, tid) = (own.clone(), sessions.clone(), tid.to_string());
    lanes.push(&tid.clone(), move || brief::with_priority(|| 2, || {
        // what is current when this runs: updates that piled up go out as one
        let now = RETRY_TXT.lock().unwrap().get_or_insert_with(HashMap::new).get(&tid).cloned();
        if let Some(now) = now.filter(|t| !t.is_empty()) {
            let n = store::note(&tid);
            // a long outage changes the count every second: the shared Telegram queue gets an edit at most every
            // RETRY_EDIT; the first notice and the last word always go out
            let recent = n["status_at"].as_u64().is_some_and(|t| store::now().saturating_sub(t) < RETRY_EDIT) && n["status_msg"].is_u64();
            if n["status_shown"].as_str() != Some(now.as_str()) && (last || !recent) {
                store::note_set(&tid, "status_at", json!(store::now()));
                let body = text::sys_warn(&now);
                let edited = n["status_msg"].as_u64().is_some_and(|id| brief::tg_post("/api/edit", json!({"chat": tid, "id": id, "text": body}), true).is_ok());
                if !edited { if let Some(id) = send(&own, &sessions, &tid, &body) { store::note_set(&tid, "status_msg", json!(id)); } }
                store::note_set(&tid, "status_shown", json!(now));
            }
        }
        if last {
            RETRY_TXT.lock().unwrap().get_or_insert_with(HashMap::new).remove(&tid);
            store::note_set(&tid, "status_msg", Value::Null);
            store::note_set(&tid, "status_shown", Value::Null);
            store::note_set(&tid, "status_at", Value::Null);
        }
    }));
}

fn output(rx: Receiver<Ev>, sessions: Sessions, own: Own, tx: Sender<Ev>) {
    /// buf: text still coming in; last: when the last piece came; said: paragraphs waiting to go out, since when
    /// held: finished turns' words waiting for the topic's earlier messages to go out; they go before `said`
    /// quiet: the steps of a turn exterior started to carry on after a network error, kept until it is known
    /// whether it got anywhere (dropped if it failed too); worked: the turn has said something or used a tool
    struct Out { gen: u64, buf: String, last: Instant, said: Vec<String>, since: Option<Instant>, spoke: bool, held: Vec<String>, held_user: bool, quiet: Vec<String>, worked: bool }
    let fresh = |gen| Out { gen, buf: String::new(), last: Instant::now(), said: Vec::new(), since: None, spoke: false, held: Vec::new(), held_user: false, quiet: Vec::new(), worked: false };
    // a new agent (gen) drops what the old one was still saying, but not a finished turn's words waiting to go out
    let renew = |o: &mut Out, gen: u64| if gen > o.gen {
        let (held, since, hu) = (std::mem::take(&mut o.held), o.since, o.held_user);
        *o = fresh(gen);
        if !held.is_empty() { o.held = held; o.since = since; o.held_user = hu; }
    };
    let merge_now = |tid: &str| window(&sessions)(tid);
    fn settle(o: &mut Out) {
        let t = std::mem::take(&mut o.buf);
        if !t.trim().is_empty() { o.said.push(t.trim().to_string()); o.since.get_or_insert(Instant::now()); }
    }
    fn take(o: &mut Out) -> Vec<String> {
        o.since = None;
        if !o.said.is_empty() { o.spoke = true; }
        let mut all = std::mem::take(&mut o.held);
        all.append(&mut o.said);
        text::pack_backlog(all)
    }
    let mut outs: HashMap<String, Out> = HashMap::new();
    let mut lanes = Lanes::default();
    loop {
        // take in everything that has arrived, so no backlog builds up while a send waits for its slot
        let mut batch = Vec::new();
        match rx.recv_timeout(Duration::from_millis(500)) { Ok(e) => batch.push(e), Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}, Err(_) => return }
        while let Ok(e) = rx.try_recv() { batch.push(e); }
        let current = |tid: &str, gen: u64| sessions.lock().unwrap().get(tid).map(|s| s.gen == gen).unwrap_or(false);
        for ev in batch {
        heard(ev_tid(&ev));
        match ev {
            Ev::Text { tid, gen, delta } => {
                let o = outs.entry(tid).or_insert_with(|| fresh(gen));
                renew(o, gen);
                if gen == o.gen { o.buf.push_str(&delta); o.last = Instant::now(); }
            }
            Ev::Retry { tid, gen, text: t } => {
                if current(&tid, gen) { status_line(&mut lanes, &own, &sessions, &tid, &t, false); }
            }
            Ev::Done { tid, gen, text: answer, stopped, error } => {
                // a turn that ended for lack of quota (pi, agy, codex say so only in their error) counts as exhausted
                if let Some(e) = error.as_deref().filter(|e| agents::quota_error(e) && current(&tid, gen) && store::note(&tid)["exhausted"].is_null()) {
                    store::note_set(&tid, "exhausted", json!(agents::clip(e)));
                }
                // cut off by the network or the service: carried on every second until a turn ends properly
                let net = error.clone().filter(|e| !stopped && agents::transient(e) && current(&tid, gen) && store::note(&tid)["exhausted"].is_null());
                let error = if net.is_some() { None } else { error };
                let mut o = match outs.remove(&tid) {
                    Some(o) if o.gen == gen => o,
                    // another agent's: only words held from finished turns are kept
                    Some(old) => { let mut f = fresh(gen); if !old.held.is_empty() { f.held = old.held; f.since = old.since; f.held_user = old.held_user; } f }
                    None => fresh(gen),
                };
                // the steps of a carried-on turn: shown if it got anywhere, dropped if it failed again
                let quiet = std::mem::take(&mut o.quiet);
                if net.is_none() && !quiet.is_empty() { let mut q = quiet; q.append(&mut o.said); o.said = q; }
                // progress means a tool was used: words alone may be just the refusal
                let worked = o.worked;
                let streamed = !o.buf.trim().is_empty() || !o.said.is_empty();
                // claude's answer to a bare /model ("Usage: /model <name>. Available: …"): buttons to pick one
                let model_choice = answer.as_deref().and_then(text::claude_model_usage);
                settle(&mut o);
                // the final text came only as a whole (no deltas): send it
                if !streamed { if let Some(a) = answer.filter(|t| !t.trim().is_empty()) { o.said.push(a.trim().to_string()); } }
                if stopped { o.said.push(text::sys(text::STOPPED_SUFFIX)); }
                if let Some(e) = &error { o.said.push(text::failed(e)); }
                let tries = store::note(&tid)["net_retry"].as_u64().unwrap_or(0);
                if let Some(e) = &net {
                    // the error itself is in the status message, not once a second in the topic
                    o.said.retain(|p| p.trim() != e.trim() && !p.trim_start().starts_with("API Error"));
                    let n = tries + 1;
                    store::note_set(&tid, "net_retry", json!(n));
                    if n <= 3 || n % 60 == 0 { store::log(&format!("{tid}: turn cut off ({}), carrying on (#{n})", agents::last_lines(e))); }
                    status_line(&mut lanes, &own, &sessions, &tid, &text::net_retrying(n, &agents::clip(e)), false);
                    // the second until it is carried on: others wait in the queue (the user's own message ends it)
                    set_hold(&sessions, &tid, true);
                    let untouched = !worked && o.said.is_empty() && o.buf.trim().is_empty();
                    let resend = store::note(&tid)["turn_msg"].as_str().filter(|m| untouched && !m.is_empty()).map(String::from).unwrap_or_else(|| text::NET_CONTINUE.to_string());
                    let (sessions, own, tx, t) = (sessions.clone(), own.clone(), tx.clone(), tid.clone());
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs(1));
                        // /exterior_stop, a message from the user, the topic closed: no more
                        let go = store::note(&t)["net_retry"].as_u64() == Some(n)
                            && sessions.lock().unwrap().get(&t).is_some_and(|s| !s.deleted && !s.pending);
                        let user = sessions.lock().unwrap().get(&t).is_some_and(|s| s.user);
                        set_hold(&sessions, &t, false);
                        // a turn that never got going (the agent failed to start, say) has not seen the message:
                        // it is sent again whole; one that got somewhere is told to carry on
                        if go { handle(&sessions, &own, &tx, &t, &resend, Src::Queued(user)); }
                        else { dispatch_next(&sessions, &own, &tx, &t); }
                    });
                } else {
                    if tries > 0 {
                        store::note_set(&tid, "net_retry", Value::Null);
                        if error.is_none() && !stopped { status_line(&mut lanes, &own, &sessions, &tid, &text::net_recovered(tries), true); }
                    }
                    // the lock is let go before status_line takes it again
                    let shown = RETRY_TXT.lock().unwrap().as_ref().and_then(|m| m.get(&tid).cloned());
                    if store::note(&tid)["status_msg"].is_u64() || shown.is_some() {
                        status_line(&mut lanes, &own, &sessions, &tid, &shown.unwrap_or_default(), true);
                    }
                }
                if o.said.is_empty() && !o.spoke && net.is_none() { o.said.push(text::sys(text::DONE_EMPTY)); }
                let body = o.said.join("\n\n");
                // the topic is still sending earlier messages (it has fallen behind): this turn's words wait with
                // what else piles up and go out merged with it (see the loop below), answers first, instead of one
                // more job of several messages at the back of its line. What must follow the answer cannot wait.
                let behind = handed(&tid) > 0 && model_choice.is_none() && store::note(&tid)["exhausted"].is_null();
                if behind {
                    let mut s = std::mem::take(&mut o.said);
                    o.held.append(&mut s);
                    // held words keep the priority of the turn they belong to, whatever runs when they go out
                    o.held_user |= sessions.lock().unwrap().get(&tid).is_some_and(|s| s.user);
                    o.spoke = false;
                    o.since = Instant::now().checked_sub(merge_now(&tid)).or(o.since);
                    outs.insert(tid.clone(), o);
                } else {
                    let msgs = take(&mut o);
                    // handed over before the turn is marked over, so the topic counts as running until they are sent
                    let user = sessions.lock().unwrap().get(&tid).is_some_and(|s| s.user);
                    let (own, sessions, t) = (own.clone(), sessions.clone(), tid.clone());
                    lanes.push(&tid, move || for m in &msgs { if deliver_p(&own, &sessions, &t, m, user).is_none() { store::log(&format!("answer for {t} could not be delivered")); } });
                }
                if let Some(listed) = model_choice {
                    let (own, sessions, t) = (own.clone(), sessions.clone(), tid.clone());
                    lanes.push(&tid, move || {
                        // claude's own list from its initialize answer (with names); else the one in its reply
                        let ctl = sessions.lock().unwrap().get(&t).and_then(|s| s.agent.as_ref().filter(|a| a.kind == Kind::Claude).map(|a| a.ctl()));
                        let mut items: Vec<(String, String)> = ctl.and_then(|c| c.models().ok()).unwrap_or_default().into_iter().map(|m| (m.label, m.value)).collect();
                        if items.is_empty() { items = listed.into_iter().map(|n| (n.clone(), n)).collect(); }
                        if !items.is_empty() { send_with(&own, &sessions, &t, &text::sys(text::CHOOSE_MODEL), Some(choice_buttons(&t, "model", items, 2))); }
                    });
                }
                // the bookkeeping is done now, not after the sends: a message the user sends meanwhile starts a new
                // turn, which must not be marked over by this one
                let who = {
                    let mut ss = sessions.lock().unwrap();
                    ss.get_mut(&tid).map(|s| { if s.gen == gen { s.pending = false; } s.active = Instant::now(); (s.dev.clone(), s.name.clone()) })
                };
                if let Some((d, name)) = who {
                    if let Some(dev) = store::device(&d) { std::thread::spawn(move || crate::infra::commit(&dev, &name)); }
                }
                if !body.trim().is_empty() && error.is_none() { store::note_set(&tid, "last_answer", json!(body)); }
                if current(&tid, gen) {
                    let n = store::note(&tid);
                    let exhausted = n["exhausted"].as_str().map(String::from);
                    if let Some(why) = &exhausted {
                        // out of quota: on to the next account or agent of the fallback list, by itself; when none is
                        // left, offer the accounts by hand. The message is kept and re-sent after the switch: whole
                        // if the turn had not got anywhere, else as "carry on"
                        let resend = if worked { text::QUOTA_CONTINUE.to_string() } else { n["turn_msg"].as_str().unwrap_or("").to_string() };
                        store::note_set(&tid, "retry_msg", json!(resend));
                        store::note_set(&tid, "exhausted", Value::Null);
                        let acct = n["resolved"].as_str().or(n["agent"].as_str()).unwrap_or("").to_string();
                        let user = sessions.lock().unwrap().get(&tid).is_some_and(|s| s.user);
                        let (own, sessions, tx, t, why) = (own.clone(), sessions.clone(), tx.clone(), tid.clone(), why.to_string());
                        // after the answer: its own thread (reading the usage may take a moment), then the topic's line.
                        // Until it is moved, new messages wait (on the full account they would only fail)
                        set_hold(&sessions, &t, true);
                        std::thread::spawn(move || rotate(&sessions, &own, &tx, &t, &acct, &why, user));
                    } else if error.is_none() && !stopped {
                        store::note_set(&tid, "fb_tried", Value::Null);
                    }
                    set_status(&tid, if error.is_some() { st::ERROR } else { st::IDLE });
                    store::note_set(&tid, "turn_end", json!(store::now()));
                    store::note_set(&tid, "last_error", error.map(Value::String).unwrap_or(Value::Null));
                    store::note_set(&tid, "from", Value::Null);
                    turn_pop(&tid);
                    store::note_set(&tid, "turn_resent", Value::Null);
                    // what waited for this turn goes next (not while it is carried on or moved to another account)
                    if net.is_none() && exhausted.is_none() { dispatch_next(&sessions, &own, &tx, &tid); }
                }
                hurry(&tid);
            }
            Ev::Session { tid, gen, id } => {
                if current(&tid, gen) && store::note(&tid)["session"].as_str() != Some(&id) { store::note_set(&tid, "session", json!(id)); }
            }
            Ev::Note { tid, gen, text: t } => {
                // notes join the topic's waiting paragraphs, in order
                if current(&tid, gen) {
                    let o = outs.entry(tid).or_insert_with(|| fresh(gen));
                    renew(o, gen);
                    settle(o); o.said.push(text::note(&t)); o.since.get_or_insert(Instant::now());
                }
            }
            Ev::Step { tid, gen, title, body } => {
                if current(&tid, gen) {
                    let carrying = store::note(&tid)["net_retry"].as_u64().unwrap_or(0) > 0;
                    let o = outs.entry(tid).or_insert_with(|| fresh(gen));
                    renew(o, gen);
                    if !title.starts_with("ℹ️") { o.worked = true; }
                    if carrying { o.quiet.extend(text::step(&title, &body)); }
                    else { settle(o); o.said.extend(text::step(&title, &body)); o.since.get_or_insert(Instant::now()); }
                }
            }
            Ev::Exhausted { tid, gen, why } => {
                if current(&tid, gen) { store::note_set(&tid, "exhausted", json!(why)); }
            }
            Ev::Context { tid, gen, tokens } => {
                if current(&tid, gen) { store::note_set(&tid, "context", json!(tokens)); }
            }
            Ev::Usage { tid, uses } => {
                let (name, dev) = sessions.lock().unwrap().get(&tid).map(|s| (s.name.clone(), s.dev.clone())).unwrap_or_else(|| (tid.clone(), String::new()));
                let n = store::note(&tid);
                let agent = n["agent"].as_str().unwrap_or("");
                crate::usage::record(&name, &dev, agent, n["resolved"].as_str().unwrap_or(agent), &uses);
            }
            Ev::Quota { tid, windows } => {
                let n = store::note(&tid);
                crate::usage::set_windows(n["resolved"].as_str().or(n["agent"].as_str()).unwrap_or(""), &windows);
            }
            Ev::Resolved { tid, gen, name } => {
                if current(&tid, gen) { store::note_set(&tid, "resolved", json!(name)); }
            }
            Ev::Exited { tid, gen, why } => {
                // what was left goes out first, handed over before the turn is marked over
                if let Some(mut o) = outs.remove(&tid) {
                    settle(&mut o);
                    if !o.said.is_empty() {
                        o.said.push(text::sys_warn(text::CUT_SUFFIX));
                        let user = sessions.lock().unwrap().get(&tid).is_some_and(|s| s.user);
                        let (own, sessions, t, msgs) = (own.clone(), sessions.clone(), tid.clone(), take(&mut o));
                        lanes.push(&tid, move || for b in msgs { deliver_p(&own, &sessions, &t, &b, user); });
                    }
                }
                let warn = {
                    let mut ss = sessions.lock().unwrap();
                    match ss.get_mut(&tid) {
                        Some(s) if s.gen == gen => { s.agent = None; let w = s.pending && !s.deleted; s.pending = false; w }
                        _ => false,
                    }
                };
                if current(&tid, gen) || warn {
                    let why = agents::last_lines(&why);
                    if warn {
                        store::log(&format!("agent exited mid-turn in {tid}: {why}"));
                        set_status(&tid, st::ERROR);
                        store::note_set(&tid, "last_error", json!(why));
                        // the device may have rebooted or dropped off the network: keep the message and carry on
                        // once it answers again (see retry_waiting); a few times per turn (may_wait_again)
                        let n = store::note(&tid);
                        let says = match n["turn_msg"].as_str().filter(|_| may_wait_again(&n["turn_resent"])) {
                            Some(m) => {
                                // sent again as one (turn_msg holds them all): the list starts over then
                                store::note_set(&tid, "turn_msgs", Value::Null);
                                store::note_set(&tid, "wait_msg", json!(m));
                                store::note_set(&tid, "wait_since", json!(store::now()));
                                text::exited_waiting(&why)
                            }
                            None => text::exited(&why),
                        };
                        { let (own, sessions, t) = (own.clone(), sessions.clone(), tid.clone());
                          lanes.push(&tid, move || { send(&own, &sessions, &t, &says); }); }
                        // nothing kept to carry on with (a turn the user had cut short, one already sent again):
                        // what waits in the queue goes on now, or it would wait for a turn that never ends
                        if store::note(&tid)["wait_msg"].is_null() { dispatch_next(&sessions, &own, &tx, &tid); }
                    } else if store::note(&tid)["status"] != st::DELETED {
                        set_status(&tid, st::STOPPED);
                        dispatch_next(&sessions, &own, &tx, &tid);
                    }
                }
                hurry(&tid);
            }
        }
        }
        // then one message for each topic whose words have waited merge_s and whose sender is free, longest waiting
        // first. Under load each topic's text simply grows while its last message waits for its turn, so the total
        // stays within the queue's rate however much the agents say. While the queue is busy, a topic whose turn is
        // still running and not started by the user keeps all it says until it ends (see window).
        let pause = Duration::from_millis(params::num("pause_ms"));
        let merge = window(&sessions);
        for o in outs.values_mut() { if !o.buf.is_empty() && o.last.elapsed() > pause { settle(o); } }
        let mut ready: Vec<(Instant, String)> = outs.iter().filter_map(|(t, o)| o.since.filter(|s| s.elapsed() >= merge(t)).map(|s| (s, t.clone()))).collect();
        ready.sort();
        for (_, tid) in ready {
            if handed(&tid) > 0 { continue; }
            let o = outs.get_mut(&tid).unwrap();
            let held_user = !o.held.is_empty() && o.held_user;
            let mut msgs = take(o);
            if msgs.is_empty() { continue; }
            let first = msgs.remove(0);
            // what did not fit stays first in line for this topic
            if !msgs.is_empty() {
                // a running turn's go back to what it is saying; a finished one's stay held
                if sessions.lock().unwrap().get(&tid).is_some_and(|s| s.pending) { o.said = msgs; } else { o.held = msgs; o.held_user = held_user; }
                o.since = Instant::now().checked_sub(merge(&tid)).or(o.since);
            }
            let sessions_ref = &sessions;
            let user = held_user || sessions.lock().unwrap().get(&tid).is_some_and(|s| s.user);
            let (own, sessions, t) = (own.clone(), sessions.clone(), tid.clone());
            lanes.push(&tid, move || { deliver_p(&own, &sessions, &t, &first, user); });
            // a finished turn's words: the user is waiting for them
            if !sessions_ref.lock().unwrap().get(&tid).is_some_and(|s| s.pending) { hurry(&tid); }
        }
        // text still being gathered is owed too
        let gathering: HashSet<String> = outs.iter().filter(|(_, o)| !o.said.is_empty() || !o.held.is_empty() || !o.buf.trim().is_empty()).map(|(t, _)| t.clone()).collect();
        owed(|o| o.gathering = gathering);
    }
}

/// How long each topic's paragraphs are gathered into one message right now (see output).
/// While the queue is busy, a background turn (not started by the user) that is still running keeps all it says
/// until it ends, and then goes out as few messages: the slots go to what the user waits for.
fn window(sessions: &Sessions) -> impl Fn(&str) -> Duration {
    let (merge, busy) = (params::secs("merge_s"), brief::busy());
    let held: HashSet<String> = if busy { sessions.lock().unwrap().values().filter(|s| s.pending && !s.user).map(|s| s.tid.clone()).collect() } else { HashSet::new() };
    move |tid: &str| if held.contains(tid) { HOLD_TURN } else { merge }
}
/// "Until the turn ends" (see window).
const HOLD_TURN: Duration = Duration::from_secs(365 * 86400);

pub fn start() {
    let sessions: Sessions = Arc::new(Mutex::new(HashMap::new()));
    *LIVE.lock().unwrap() = Some(sessions.clone());
    std::thread::spawn(move || run(sessions));
}

fn run(sessions: Sessions) {
    loop {
        if brief::configured() && store::default_device().is_some() {
            match brief::post("/api/bots/adopt", json!({})) {
                Ok(_) => { store::set_state("telegram", json!({"ok": true, "time": store::now(), "msg": text::TG_ADOPTED})); break; }
                Err((c, v)) => store::set_state("telegram", json!({"ok": false, "time": store::now(), "msg": text::tg_adopt_failed(&format!("{c} {v}"))})),
            }
        } else {
            store::set_state("telegram", json!({"ok": false, "time": store::now(), "msg": text::TG_NOT_SET}));
        }
        std::thread::sleep(params::secs("reconnect_s"));
    }
    store::log("exterior started");
    ensure_global();
    let mut resend: Vec<(String, String)> = Vec::new();
    for n in store::notes() {
        let tid = n["topic"].as_str().unwrap_or("").to_string();
        if tid.is_empty() { continue; }
        // notes written before 0.7 stored the status label itself
        if let Some(k) = n["status"].as_str().and_then(st::from_legacy) { store::note_set(&tid, "status", json!(k)); }
        // nothing runs right after a restart: a topic still marked running had its turn cut off
        let n = store::note(&tid);
        let last_msg = n["turn_msg"].as_str().map(String::from);
        store::note_set(&tid, "turn_msg", Value::Null);
        store::note_set(&tid, "turn_msgs", Value::Null);
        store::note_set(&tid, "turn_resent", Value::Null);
        // only once: a turn that itself restarts exterior (say, deploying it) must not loop
        if n["status"].as_str() == Some(st::RUNNING) && last_msg.is_some() && n["turn_resent"] != json!(true) {
            // the user should not have to repeat himself: send the cut-off message again once the loop is up
            resend.push((tid.clone(), last_msg.unwrap_or_default()));
            store::log(&format!("{}: turn cut off by restart, resending", n["name"]));
        } else if matches!(n["status"].as_str(), Some(st::RUNNING) | Some(st::MOVING)) {
            store::note_set(&tid, "status", json!(st::ERROR));
            store::note_set(&tid, "last_error", json!(text::RESTART_CUT));
            store::log(&format!("{}: turn cut off by restart", n["name"]));
        }
    }
    let own: Own = Arc::new(Mutex::new(HashSet::new()));
    let (tx, rx) = channel();
    *CORE.lock().unwrap() = Some((own.clone(), tx.clone()));
    { let (s, o, t) = (sessions.clone(), own.clone(), tx.clone()); std::thread::spawn(move || output(rx, s, o, t)); }
    std::thread::spawn(|| for _ in 0..5 {
        match build_menu() {
            Ok(n) => { store::log(&format!("menu: {n} commands")); break; }
            Err(e) => { store::log(&format!("menu failed: {e}; retrying")); std::thread::sleep(Duration::from_secs(params::num("menu_retry_min") * 60)); }
        }
    });
    std::thread::spawn(|| for d in store::devices() { if let Err(e) = crate::prompt::install(&d) { store::log(&format!("install brief key on {}: {e}", d["name"])); } });
    refresh(&sessions);
    { let (s, o, t) = (sessions.clone(), own.clone(), tx.clone()); std::thread::spawn(move || watcher(s, o, t)); }
    std::thread::spawn(tg_refresher);
    // the cut-off turns start again one by one, the pinned topics first: a dozen agents starting at once (each
    // loading its whole conversation, fetching its model list) crowded out the network (12-10: agy got no model
    // list, "unknown model key"). Then the messages that were waiting for a turn that a restart ended
    mark_pinned(&sessions);
    resend.sort_by_key(|(tid, _)| !is_pinned(tid));
    {
        let (sessions, own, tx) = (sessions.clone(), own.clone(), tx.clone());
        std::thread::spawn(move || {
            for (i, (tid, msg)) in resend.into_iter().enumerate() {
                if i > 0 { std::thread::sleep(params::secs("resume_gap_s")); }
                send(&own, &sessions, &tid, &text::sys(text::RESTART_RESEND));
                let line = if msg.starts_with('/') { msg } else { text::resent(&msg) };
                handle(&sessions, &own, &tx, &tid, &line, Src::Queued(store::note(&tid)["turn_user"] == true));
                store::note_set(&tid, "turn_resent", json!(true));
            }
            for n in store::notes() {
                let Some(t) = n["topic"].as_str() else { continue };
                // (a resent turn makes the topic busy, and dispatch_next leaves it alone; one whose start failed does not)
                if n["queue"].is_array() && n["deleted"] != true { dispatch_next(&sessions, &own, &tx, t); }
            }
        });
    }
    let mut last = store::state("last_id").as_u64().unwrap_or(0);
    if last == 0 {
        last = brief::get("/api/messages?source=telegram&limit=1").and_then(|v| v.as_array().and_then(|a| a.iter().filter_map(|m| m["id"].as_u64()).max())).unwrap_or(0);
        store::set_state("last_id", json!(last));
    }
    let mut refreshed = Instant::now();
    mark_pinned(&sessions);
    let mut inbound = Inbound::default();
    // each device's relay, read right away (a relay model may be picked before the first refresh)
    for d in store::config()["devices"].as_array().cloned().unwrap_or_default() { std::thread::spawn(move || agents::refresh_relay(&d)); }
    loop {
        if refreshed.elapsed() > params::secs("refresh_s") {
            refresh(&sessions);
            refreshed = Instant::now();
            { let s = sessions.clone(); std::thread::spawn(move || ensure_pins(&s)); }
            // each device's relay (address, key, models), for a relay model picked in a claude topic
            for d in store::config()["devices"].as_array().cloned().unwrap_or_default() {
                if store::now().saturating_sub(agents::relay_read_at(&d)) > 600 { std::thread::spawn(move || agents::refresh_relay(&d)); }
            }
            retry_waiting(&sessions, &own, &tx);
            scheduled(&sessions, &own, &tx);
            idle_compact(&sessions, &own, &tx);
            stuck_check(&sessions, &own, &tx);
            let idle = Duration::from_secs(params::num("idle_hours") * 3600);
            for s in sessions.lock().unwrap().values_mut() {
                if s.agent.is_some() && !s.pending && s.active.elapsed() > idle {
                    store::log(&format!("idle, closing process of {}", s.name));
                    if let Some(a) = s.agent.as_mut() { a.kill(); }
                    s.agent = None; s.gen += 1;
                    set_status(&s.tid, st::STOPPED);
                }
            }
        }
        let wait = format!("/api/wait?source=telegram&all=1&after_id={last}&timeout={}&limit=200", params::num("wait_s"));
        let msgs = match brief::call("GET", &wait, None) {
            Ok(v) => { store::set_state("telegram", json!({"ok": true, "time": store::now(), "msg": text::TG_CONNECTED})); v }
            Err((c, v)) => {
                store::set_state("telegram", json!({"ok": false, "time": store::now(), "msg": text::tg_unreachable(&format!("{c} {v}"))}));
                std::thread::sleep(params::secs("reconnect_s")); continue;
            }
        };
        for m in msgs.as_array().into_iter().flatten() {
            let id = m["id"].as_u64().unwrap_or(0);
            last = last.max(id);
            let chat = m["chat"].as_str().unwrap_or("").to_string();
            if !chat.starts_with(brief::TOPIC_PREFIX) { continue; }
            if !sessions.lock().unwrap().contains_key(&chat) { refresh(&sessions); refreshed = Instant::now(); }
            let text = strip_bot_mention(m["text"].as_str().unwrap_or(""));
            let from_user = brief::from_user(m);
            if sessions.lock().unwrap().get(&chat).is_none_or(|s| s.deleted) { continue; }
            if from_user {
                let c = chat.clone();
                std::thread::spawn(move || { let _ = brief::tg_post("/api/react", json!({"chat": c, "id": id, "emoji": params::get("ack_emoji")}), true); });
            }
            // each topic takes its messages in its own thread, in order: fetching an attachment, or a device that
            // is slow to start an agent, holds up only that topic, never the whole group's mail
            let media = (from_user && m["media"]["url"].is_string()).then(|| m["media"].clone());
            let (s2, o2, t2, c2) = (sessions.clone(), own.clone(), tx.clone(), chat.clone());
            inbound.push(&chat, move || {
                if !from_user {
                    // asked here, in the topic's own thread: it may wait for a send under way (up to OWN_WAIT), and
                    // under a rate limit hundreds of those, asked in the main loop, held up the user's messages
                    // for a quarter of an hour (12-01)
                    if mine(&o2, &c2, id) || copy_seen(&c2, &text) { return; }
                    let to_name = {
                        let ss = s2.lock().unwrap();
                        let Some(s) = ss.get(&c2) else { return };
                        let names: Vec<&str> = ss.values().map(|t| t.name.as_str()).collect();
                        let Some(who) = relayed_from(&text, &s.name, &names) else { return };
                        // sent to the topic some other way than exterior send (through brief): refused the same way
                        let who_tid = ss.values().find(|t| t.name == who).map(|t| t.tid.clone()).unwrap_or_default();
                        if reject::refuses(&c2, &[who, who_tid.as_str()]).is_some() { store::log(&format!("{who} -> {}: refused (reject)", s.name)); return; }
                        s.name.clone()
                    };
                    if let Some((who, body)) = relay_split(&text) {
                        store::append("messages.jsonl", &json!({"time": store::now(), "from": who.trim(), "to": to_name, "text": body.chars().take(500).collect::<String>()}));
                    }
                }
                store::note_set(&c2, "turn_resent", Value::Null);
                // (wait_msg, a cut-off turn waiting for its device, is cleared when the next turn starts: if this
                // message cannot start either, both wait)
                // someone talked: an idle compaction may happen again after this turn
                store::note_set(&c2, "idle_compact_wait", Value::Null);
                let text = match media { Some(md) => with_file(&s2, &c2, id, &md, &text), None => text };
                handle(&s2, &o2, &t2, &c2, &text, if from_user { Src::User } else { Src::Other });
            });
        }
        store::set_state("last_id", json!(last));
    }
}

/// The other claude accounts with their usage, as buttons that switch to them.
fn account_buttons(dev: &Value, cur: &str) -> Result<(String, Value), String> {
    let path = params::get("cc_usage");
    let raw = if crate::host::is_local(dev) { crate::host::read_local(&path) } else { crate::host::run(dev, &format!("cat {path}"), 20) }
        .map_err(|e| text::accounts_failed(&e))?;
    let mut age = 0;
    let mut items = Vec::new();
    for l in raw.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        if l.starts_with('#') { if let Some(t) = f.last().and_then(|t| t.parse::<u64>().ok()) { age = store::now().saturating_sub(t) / 60; } continue; }
        if f.len() < 4 || f[3] != "ok" || format!("cc{}", f[0]) == cur { continue; }
        if store::agent(dev, &format!("cc{}", f[0])).is_none() { continue; }
        items.push((text::account_label(f[0], f[1], f[2]), format!("/{OWN}account {}", f[0])));
    }
    if items.is_empty() { return Err(text::NO_ACCOUNTS.into()); }
    Ok((text::choose_account(cur, age), buttons(in_rows(items, 1))))
}

/// Move the topic's claude session from one account to another (copy its record, which lives in the account's
/// own config folder), resume it there, and re-send the message that ran out of quota, if any.
fn switch_account(sessions: &Sessions, own: &Own, tx: &Sender<Ev>, chat: &str, dev: Option<Value>, from: &str, to: &str, sid: Option<String>) {
    // could not switch: the message goes back to the queue, and the topic carries on as it was
    let failed = |why: &str| { send(own, sessions, chat, &text::sys_warn(why)); retry_to_queue(chat); release(sessions, own, tx, chat); };
    let Some(dev) = dev else { failed(text::NO_DEVICE); return };
    // the copy below is a sh script
    if crate::host::is_local(&dev) && cfg!(windows) { failed(text::ACCOUNT_SWITCH_WINDOWS); return; }
    if let Some(id) = &sid {
        let agy = store::agent(&dev, to).and_then(|r| Kind::parse(r["kind"].as_str().unwrap_or(""))) == Some(Kind::Agy);
        let script = if agy { agy_copy_script(&params::get("agy_dir"), from, to, id) } else {
            let dir = |name: &str| params::get("claude_dir").replace("{name}", name);
            format!("f=$(ls {src}/projects/*/{id}.jsonl 2>/dev/null | head -1); [ -n \"$f\" ] || {{ echo 'no record of {id} under {src}'; exit 3; }}; \
             d={dst}/projects/$(basename \"$(dirname \"$f\")\"); mkdir -p \"$d\" && cp \"$f\" \"$d/\" && {{ [ ! -d \"${{f%.jsonl}}\" ] || cp -R \"${{f%.jsonl}}\" \"$d/\"; }}",
             src = dir(from), dst = dir(to))
        };
        match crate::host::run(&dev, &script, 60) {
            Ok(_) => {}
            // no record yet (refused at its very first request): the new account simply starts afresh
            Err(e) if e.contains("no record of") => { store::note_set(chat, "session", Value::Null); }
            Err(e) => { failed(&text::account_copy_failed(&e)); return; }
        }
    }
    store::note_set(chat, "resolved", json!(to));
    store::log(&format!("{chat}: account {from} -> {to}"));
    set_hold(sessions, chat, false);
    let retry = store::note(chat)["retry_msg"].as_str().map(String::from);
    store::note_set(chat, "retry_msg", Value::Null);
    match retry {
        Some(m) => {
            send(own, sessions, chat, &text::sys(&text::account_switched_resend(to)));
            let line = if m.starts_with('/') || m == text::NET_CONTINUE || m == text::QUOTA_CONTINUE || store::note(chat)["retry_raw"] == true { m } else { text::resent(&m) };
            store::note_set(chat, "retry_raw", Value::Null);
            handle(sessions, own, tx, chat, &line, Src::Queued(store::note(chat)["turn_user"] == true));
        }
        None => { send(own, sessions, chat, &text::sys(&text::account_switched(to))); dispatch_next(sessions, own, tx, chat); }
    }
}

/// A topic moved to another device (`/exterior_agent 设备/agent`): the record of its conversation (files and folders
/// named after the session id, under the agents' own directories) is copied from the old device to
/// `<new folder>/.exterior-handoff/` (a tar stream through this machine; the old device keeps its copy), then the new
/// agent is handed the conversation, as a switch on one device does, with where the topic was. No record (never
/// answered, or the old device away): handed over all the same, saying so.
fn move_device(sessions: &Sessions, own: &Own, tx: &Sender<Ev>, chat: &str, old: Option<Value>, old_dir: &str, new: Value, new_dir: &str,
               sid: Option<String>, prev: Option<String>, want: &str) {
    let old_name = old.as_ref().and_then(|d| d["name"].as_str()).unwrap_or("?").to_string();
    let to = format!("{new_dir}/.exterior-handoff");
    let copied = match (&old, &sid) {
        (Some(od), Some(id)) => match copy_record(od, &new, id, &to) {
            Ok(files) if !files.is_empty() => Some(files),
            Ok(_) => { store::log(&format!("{chat}: no record of {id} on {old_name}")); None }
            Err(e) => { store::log(&format!("{chat}: copying the record of {id} from {old_name}: {e}")); None }
        },
        _ => None,
    };
    set_hold(sessions, chat, false);
    match prev {
        None => {
            set_status(chat, st::NEW);
            send(own, sessions, chat, &text::sys(&text::switched_agent(want)));
            dispatch_next(sessions, own, tx, chat);
        }
        Some(p) => {
            send(own, sessions, chat, &text::sys(&text::transferring(want)));
            store::note_set(chat, "from", json!(format!("{old_name}:{p}")));
            handle(sessions, own, tx, chat, &text::device_handoff(&p, &old_name, old_dir, &to, copied.as_deref()), Src::Queued(true));
            if sessions.lock().unwrap().get(chat).is_some_and(|s| s.pending) { set_status(chat, st::MOVING); }
        }
    }
}

/// Copy what records a session on `from` (files or folders whose name has its id, under ~/.claude*, ~/.codex*, ~/.pi*,
/// ~/.agy*) into `to` on `dest`, keeping their paths under the home folder. The names copied (empty: none found).
fn copy_record(from: &Value, dest: &Value, id: &str, to: &str) -> Result<Vec<String>, String> {
    use std::process::Stdio;
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') { return Ok(vec![]); }
    // no shell globs: zsh (the login shell on macOS) gives up on a pattern that matches nothing (12-10: no .pi* on intel)
    let find = format!("cd \"$HOME\" && find . -maxdepth 1 \\( -name '.claude*' -o -name '.codex*' -o -name '.pi*' -o -name '.agy*' \\) -type d \
                        -exec find {{}} -maxdepth 8 -name '*{id}*' -prune \\; 2>/dev/null | sed 's|^\\./||' | head -20");
    let found: Vec<String> = crate::host::run(from, &find, 60)?.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
    if found.is_empty() { return Ok(vec![]); }
    let list = found.iter().map(|f| crate::host::quote(f)).collect::<Vec<_>>().join(" ");
    let mut src = crate::host::line(from, &format!("cd \"$HOME\" && tar cf - {list}"));
    src.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut a = src.spawn().map_err(|e| e.to_string())?;
    let out = a.stdout.take().ok_or("no pipe")?;
    let mut dst = crate::host::line(dest, &format!("mkdir -p {t} && tar xf - -C {t}", t = crate::host::quote(to)));
    dst.stdin(Stdio::from(out)).stdout(Stdio::piped()).stderr(Stdio::piped());
    let b = dst.spawn().map_err(|e| e.to_string())?;
    let r = crate::host::wait(b, 600);
    let _ = crate::host::wait(a, 30);
    let o = r?;
    if !o.status.success() { return Err(String::from_utf8_lossy(&o.stderr).trim().to_string()); }
    Ok(found)
}

/// A numbered account whose data directory exterior knows (claude_dir, agy_dir): cc1…, agy1…; not the pickers cc0,
/// agy0 (they run whichever account they pick) and not plain `claude` (its own ~/.claude). 12-06: cc5 → claude copied
/// Scriba's conversation to ~/.claude-claude, and claude found none.
fn account_name(kind: Kind, name: &str) -> bool {
    let pre = match kind { Kind::Claude => "cc", Kind::Agy => "agy", _ => return false };
    name.strip_prefix(pre).is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()) && d.parse::<u32>().is_ok_and(|n| n > 0))
}

/// The sh script that copies an agy conversation from one account's data directory to another's (agy_dir): its
/// database, its brain folder and its annotations; a conversation lives only in the account that held it.
fn agy_copy_script(pattern: &str, from: &str, to: &str, id: &str) -> String {
    let (src, dst) = (pattern.replace("{name}", from), pattern.replace("{name}", to));
    format!("[ -f {src}/conversations/{id}.db ] || {{ echo 'no record of {id} under {src}'; exit 3; }}; \
             mkdir -p {dst}/conversations {dst}/brain {dst}/annotations && cp {src}/conversations/{id}.db* {dst}/conversations/ && \
             {{ [ ! -d {src}/brain/{id} ] || {{ rm -rf {dst}/brain/{id} && cp -R {src}/brain/{id} {dst}/brain/; }}; }} && \
             {{ [ ! -f {src}/annotations/{id}.pbtxt ] || cp {src}/annotations/{id}.pbtxt {dst}/annotations/; }}")
}

/// The topic's account or agent ran out of quota: on to the next one of its fallback list that has quota left
/// (see pick_fallback). Claude to claude and agy to agy keep the session (switch_account); to another kind of agent, the context
/// is handed over as with /exterior_agent. None left: the warning, with the earliest reset and the accounts as
/// buttons.
fn rotate(sessions: &Sessions, own: &Own, tx: &Sender<Ev>, chat: &str, acct: &str, why: &str, user: bool) {
    let n = store::note(chat);
    let Some(dev) = n["device"].as_str().and_then(store::device) else { send(own, sessions, chat, &text::sys_warn(text::NO_DEVICE)); release(sessions, own, tx, chat); return };
    let mut tried: Vec<String> = n["fb_tried"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
    if !tried.iter().any(|t| t == acct) { tried.push(acct.to_string()); }
    let list_of = n["resolved"].as_str().and_then(|r| store::agent(&dev, r)).filter(|r| r["fallback"].is_string())
        .or_else(|| n["agent"].as_str().and_then(|a| store::agent(&dev, a)));
    let list: Vec<String> = list_of.and_then(|r| r["fallback"].as_str().map(|f| f.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect())).unwrap_or_default();
    let usage = cc_usage(&dev);
    match pick_fallback(&dev, &list, &tried, &usage, &store::state("quota"), store::now() as i64) {
        Ok(to) => {
            tried.push(to.clone());
            store::note_set(chat, "fb_tried", json!(tried));
            // the turn that follows is part of this rotation: fb_tried stays (see handle)
            store::note_set(chat, "rotating", json!(true));
            store::log(&format!("{chat}: {acct} out of quota, moving to {to}"));
            let kind = |a: &str| store::agent(&dev, a).and_then(|r| Kind::parse(r["kind"].as_str().unwrap_or("")));
            let cur_kind = kind(acct).or_else(|| n["agent"].as_str().and_then(kind));
            // claude to claude, agy to agy: the conversation is copied to the new account and goes on there
            if cur_kind.is_some_and(|k| matches!(k, Kind::Claude | Kind::Agy)) && kind(&to) == cur_kind
                    && (cur_kind == Some(Kind::Claude) || cur_kind.is_some_and(|k| account_name(k, acct) && account_name(k, &to))) {
                {
                    let mut ss = sessions.lock().unwrap();
                    if let Some(s) = ss.get_mut(chat) { if let Some(a) = s.agent.as_mut() { a.stop(); a.kill(); } s.agent = None; s.gen += 1; s.pending = false; }
                }
                set_status(chat, st::STOPPED);
                send(own, sessions, chat, &text::sys_warn(&text::rotating(acct, why, &to)));
                store::note_set(chat, "retry_raw", json!(true));
                switch_account(sessions, own, tx, chat, Some(dev), acct, &to, n["session"].as_str().map(String::from));
            } else {
                // the context is handed over; the message that ran out of quota follows, first in the queue
                retry_to_queue(chat);
                set_hold(sessions, chat, false);
                send(own, sessions, chat, &text::sys_warn(&text::rotating(acct, why, &to)));
                handle(sessions, own, tx, chat, &format!("/{OWN}agent {to}"), Src::Queued(user));
                dispatch_next(sessions, own, tx, chat);
            }
        }
        Err(soonest) => {
            // tried afresh once the user picks or the quota comes back
            store::note_set(chat, "fb_tried", Value::Null);
            store::note_set(chat, "rotating", Value::Null);
            let b = account_buttons(&dev, acct).ok().map(|(_, b)| b);
            send_with(own, sessions, chat, &text::sys_warn(&text::exhausted_all(acct, why, soonest.map(|t| t - store::now() as i64))), b);
            // the user picks by hand (or waits): what waited for this turn goes on meanwhile
            release(sessions, own, tx, chat);
        }
    }
}

/// "名字 --agent X --model M" → (name, agent, model); the options may come anywhere after the name's words. An option
/// without its value (or followed by another option) is a usage error: nothing is opened.
type OpenArgs = (String, Option<String>, Option<String>, Option<String>, Option<String>);
/// `<name> [--agent X] [--model M] [--device D] [--fork 源话题]` → (name, agent, model, device, fork).
fn open_args(s: &str) -> Result<OpenArgs, String> {
    let w: Vec<&str> = s.split_whitespace().collect();
    let (mut name, mut agent, mut model, mut device, mut fork) = (vec![], None, None, None, None);
    let mut i = 0;
    while i < w.len() {
        match w[i] {
            // a topic name may have spaces: --fork takes the words up to the next option
            "--fork" => {
                let n = w[i + 1..].iter().take_while(|v| !v.starts_with("--")).count();
                if n == 0 { return Err(text::TOPIC_USAGE.into()); }
                fork = Some(w[i + 1..i + 1 + n].join(" "));
                i += 1 + n;
            }
            o @ ("--agent" | "--model" | "--device") => {
                let v = w.get(i + 1).filter(|v| !v.starts_with('-')).ok_or(text::TOPIC_USAGE)?.to_string();
                match o { "--agent" => agent = Some(v), "--model" => model = Some(v), _ => device = Some(v) }
                i += 2;
            }
            x => { name.push(x); i += 1; }
        }
    }
    Ok((name.join(" "), agent, model, device, fork))
}

/// A random id in the form agents use for sessions.
fn uuid() -> String {
    let mut b = [0u8; 16];
    let _ = getrandom::getrandom(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// On the device: copy agy conversation `src` to `new` (the conversation database with its id inside, the brain
/// folder, the annotations). agy keeps them under ~/.gemini/antigravity-cli, or a ~/.agyN-home's for its accounts.
/// The original is only read. On APFS `cp -c` makes clones: the copy shares the original's blocks and takes space
/// only for what changes afterwards (a copy of a 50 MB conversation costs about nothing); elsewhere a plain copy.
/// (No glob that may match nothing: zsh would stop.)
fn agy_fork_cmd(src: &str, new: &str) -> String {
    let t = uuid();
    format!(r#"base=""; for b in "$HOME/.gemini/antigravity-cli" $(find "$HOME" -maxdepth 1 -name '.agy*-home' 2>/dev/null | sed 's|$|/.gemini/antigravity-cli|'); do if [ -f "$b/conversations/{src}.db" ]; then base="$b"; break; fi; done; if [ -z "$base" ]; then echo "no agy conversation {src}" >&2; exit 3; fi; cd "$base" && {{ cp -c "conversations/{src}.db" "conversations/{new}.db" 2>/dev/null || cp "conversations/{src}.db" "conversations/{new}.db"; }} && if [ -f "conversations/{src}.db-wal" ]; then cp "conversations/{src}.db-wal" "conversations/{new}.db-wal"; fi && sqlite3 "conversations/{new}.db" "update trajectory_meta set cascade_id='{new}', trajectory_id='{t}'" && if [ -d "brain/{src}" ]; then cp -cR "brain/{src}" "brain/{new}" 2>/dev/null || cp -R "brain/{src}" "brain/{new}"; fi && if [ -f "annotations/{src}.pbtxt" ]; then cp "annotations/{src}.pbtxt" "annotations/{new}.pbtxt"; fi"#)
}

/// On the device: `dst` becomes a clone of folder `src` (APFS `cp -c`, or a reflink copy on Linux), else an empty
/// folder: a plain copy of a big folder would take the room clones are meant to save.
fn clone_dir_cmd(src: &str, dst: &str) -> String {
    let (s, d) = (crate::host::quote(src), crate::host::quote(dst));
    format!("if [ -e {d} ]; then exit 0; fi; mkdir -p \"$(dirname {d})\" && {{ cp -cR {s} {d} 2>/dev/null || cp -a --reflink=always {s} {d} 2>/dev/null || {{ rm -rf {d}; mkdir -p {d}; }}; }}")
}

/// `topic open <name> --fork <源话题>`: a new topic that goes on from a copy of the source topic's session, on its
/// device, in a folder of its own cloned from the source's, with its agent (model: `model`, else the source's). The source is not touched. claude
/// copies with --fork-session at its first start; agy's conversation is copied on the device here. → (chat, link)
pub fn fork_open(name: &str, src: &str, model: Option<&str>) -> Result<(String, String), String> {
    let sessions = LIVE.lock().unwrap().clone().ok_or(text::NOT_READY)?;
    let (stid, sdev, sdir) = {
        let ss = sessions.lock().unwrap();
        if name_taken(&ss, name) { return Err(text::topic_exists(name)); }
        let s = ss.values().find(|t| !t.deleted && (t.name == src || t.tid == src)).ok_or_else(|| text::relay_to_unknown(src, ""))?;
        (s.tid.clone(), s.dev.clone(), s.dir.clone())
    };
    let n = store::note(&stid);
    let sid = n["session"].as_str().filter(|i| !i.is_empty() && i.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).ok_or_else(|| text::fork_no_session(src))?.to_string();
    let agent = n["agent"].as_str().unwrap_or("").to_string();
    let dev = store::device(&sdev).ok_or_else(|| text::device_missing(&sdev))?;
    let run = n["resolved"].as_str().unwrap_or(&agent).to_string();
    let kind = store::agent(&dev, &run).and_then(|r| Kind::parse(r["kind"].as_str().unwrap_or(""))).ok_or(text::BAD_KIND)?;
    // the copy first: no topic is made when it cannot be
    let session = match kind {
        Kind::Agy => { let id = uuid(); crate::host::run(&dev, &agy_fork_cmd(&sid, &id), 180).map_err(|e| text::fork_failed(src, &e))?; id }
        Kind::Claude => sid.clone(),
        k => return Err(text::fork_kind(k.name())),
    };
    let err = |(c, v): (u16, Value)| format!("{c} {}", v["error"].as_str().or(v["message"].as_str()).map(String::from).unwrap_or_else(|| v.to_string()));
    let v = brief::post("/api/bots/user_topic", json!({"name": name})).map_err(err)?;
    let chat = v["chat"].as_str().filter(|c| !c.is_empty()).ok_or(text::NOT_READY)?.to_string();
    // a folder of its own, not the source's: a clone of it where the file system makes clones (the files are all
    // there and take no room; what either side changes stays its own); elsewhere an empty one, nothing copied
    let dir = dir_for(&sdev, &chat, name);
    let _ = crate::host::run(&dev, &clone_dir_cmd(&sdir, &dir), 180).map_err(|e| store::log(&format!("fork {src}: folder not cloned: {e}")));
    store::note_set(&chat, "device", json!(sdev));
    store::note_set(&chat, "dir", json!(dir));
    store::note_set(&chat, "agent", json!(agent));
    store::note_set(&chat, "session", json!(session));
    if let Some(r) = n["resolved"].as_str() { store::note_set(&chat, "resolved", json!(r)); }
    if let Some(m) = model.or(n["model"].as_str()) { store::note_set(&chat, "model", json!(m)); }
    if kind == Kind::Claude { store::note_set(&chat, "fork_session", json!(true)); }
    store::note_set(&chat, "from", json!(format!("fork:{}", n["name"].as_str().unwrap_or(src))));
    // the timed refresh may have taken it on already, on the default device
    if let Some(t) = sessions.lock().unwrap().get_mut(&chat) { t.dev = sdev.clone(); t.dir = dir.clone(); }
    refresh(&sessions);
    store::log(&format!("fork {src} -> {name} ({chat}): {} session {session}", kind.name()));
    Ok((chat, v["link"].as_str().unwrap_or("").to_string()))
}

/// A topic of this name that is still there.
fn name_taken(ss: &HashMap<String, Session>, name: &str) -> bool { ss.values().any(|t| !t.deleted && t.name == name) }

/// A just opened topic's agent and model, written to its note before anything starts it (the timed refresh may have
/// noted it already, with the first agent): its first process starts on them; no process is started here. A topic
/// that has a session already is left as it is (false).
fn open_note(chat: &str, agent: Option<&str>, model: Option<&str>, claude: bool) -> bool {
    if !store::note(chat)["session"].is_null() { return false; }
    if let Some(a) = agent { store::note_set(chat, "agent", json!(a)); }
    if let Some(m) = model {
        // claude and a relay model: for its first process only, as /model does; otherwise the topic's model
        if claude && agents::looks_relay(m) { agents::set_temp_model(chat, m); } else { store::note_set(chat, "model", json!(m)); }
    }
    true
}

/// A new topic's agent and model: what was given, else the settings (new_topic_agent, new_topic_model; empty is
/// none). The default model goes with the default agent only: a topic opened on another agent gets no model it did
/// not ask for.
fn open_pick(agent: Option<String>, model: Option<String>, def_agent: &str, def_model: &str) -> (Option<String>, Option<String>) {
    let some = |v: &str| Some(v.to_string()).filter(|v| !v.is_empty());
    let default_agent = agent.is_none() || agent.as_deref() == some(def_agent).as_deref();
    let model = model.or_else(|| if default_agent { some(def_model) } else { None });
    (agent.or_else(|| some(def_agent)), model)
}

/// The claude accounts' usage cache (cc_usage): "cc3" → (5h %, 7d %, state, 5h reset, 7d reset).
fn cc_usage(dev: &Value) -> HashMap<String, (i64, i64, String, i64, i64)> {
    let path = params::get("cc_usage");
    let raw = if crate::host::is_local(dev) { crate::host::read_local(&path) } else { crate::host::run(dev, &format!("cat {path}"), 20) }.unwrap_or_default();
    raw.lines().filter(|l| !l.starts_with('#')).filter_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() < 4 { return None; }
        let num = |i: usize| f.get(i).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
        Some((format!("cc{}", f[0]), (num(1), num(2), f[3].to_string(), num(5), num(6))))
    }).collect()
}

/// The first of `list` that is there and has quota: not tried in this turn already, not refused by its own report
/// (quota windows) or the usage cache until a reset still to come, not disabled. Among claude accounts with usage
/// known, one under 80 % of its 5-hour window whose 7-day window resets first is taken first. None: the earliest
/// reset of those that are full, if known.
fn pick_fallback(dev: &Value, list: &[String], tried: &[String], usage: &HashMap<String, (i64, i64, String, i64, i64)>, quota: &Value, now: i64) -> Result<String, Option<i64>> {
    let mut soonest: Option<i64> = None;
    let mut note = |t: i64| if t > now { soonest = Some(soonest.map_or(t, |s| s.min(t))); };
    let mut best: Option<((u8, i64, usize), String)> = None;
    for (i, name) in list.iter().enumerate() {
        if tried.contains(name) || store::agent(dev, name).is_none() { continue; }
        let refused: Vec<i64> = quota[name]["windows"].as_array().into_iter().flatten()
            .filter(|w| w["status"] == "rejected").map(|w| w["resets"].as_i64().unwrap_or(i64::MAX)).filter(|r| *r > now).collect();
        if let Some(r) = refused.iter().min() { note(*r); continue; }
        let key = match usage.get(name) {
            Some((_, _, st, _, _)) if st != "ok" => continue,
            Some((h, w, _, r5, r7)) => {
                let (h, w) = (if *r5 > 0 && *r5 <= now { 0 } else { *h }, if *r7 > 0 && *r7 <= now { 0 } else { *w });
                if h >= 100 { note(*r5); continue; }
                if w >= 100 { note(*r7); continue; }
                (if h < 80 { 0 } else { 1 }, if *r7 > now { *r7 } else { i64::MAX }, i)
            }
            None => (2, 0, i),
        };
        if best.as_ref().is_none_or(|(k, _)| key < *k) { best = Some((key, name.clone())); }
    }
    best.map(|(_, n)| n).ok_or(soonest)
}

/// The 定时消息 setting: "HH:MM|话题名|内容 || …". Each fires once a day, at or up to SCHEDULE_LATE minutes after
/// its time in exterior's time zone (so a restart around that time does not skip it, and setting one up in the
/// evening does not fire it at once). The content goes to the topic's agent as a message from "定时"; exterior only
/// passes it on.
const SCHEDULE_LATE: i64 = 120;

/// A topic was renamed: every setting that names it (schedules, topic_roles, global_topic) is changed to the new name,
/// so nothing goes by the old one. Topics are otherwise kept by their chat id (notes, watches, queues), which a rename
/// does not change. Names inside a setting are matched whole (a schedule's topic field, a role's topic).
fn migrate_name(old: &str, new: &str) {
    let mut c = store::config();
    if !c["params"].is_object() { return; }
    let mut changed = vec![];
    if c["params"]["global_topic"].as_str() == Some(old) { c["params"]["global_topic"] = json!(new); changed.push("global_topic"); }
    if let Some(r) = c["params"]["topic_roles"].as_str() {
        let n = rename_in_roles(r, old, new);
        if n != r { c["params"]["topic_roles"] = json!(n); changed.push("topic_roles"); }
    }
    if let Some(s) = c["params"]["schedules"].as_str() {
        let n = rename_in_schedules(s, old, new);
        if n != s { c["params"]["schedules"] = json!(n); changed.push("schedules"); }
    }
    if !changed.is_empty() {
        store::set_config(&c);
        store::log(&format!("renamed {old} -> {new}: updated {}", changed.join(", ")));
    }
}

fn rename_in_roles(spec: &str, old: &str, new: &str) -> String {
    spec.split(['；', ';', '\n']).filter(|p| !p.trim().is_empty())
        .map(|p| match p.split_once('=') { Some((t, r)) if t.trim() == old => format!("{new}={}", r.trim()), _ => p.trim().to_string() })
        .collect::<Vec<_>>().join("；")
}

fn rename_in_schedules(spec: &str, old: &str, new: &str) -> String {
    spec.split("||").map(|e| e.trim()).filter(|e| !e.is_empty()).map(|e| {
        let mut f = e.splitn(3, '|');
        match (f.next(), f.next(), f.next()) {
            (Some(at), Some(t), Some(body)) if t.trim() == old => format!("{at}|{new}|{body}"),
            _ => e.to_string(),
        }
    }).collect::<Vec<_>>().join(" || ")
}

/// Topic names close to one that does not exist: those that contain it or are contained in it, else those that share
/// most of its characters.
fn near_names(want: &str, names: &[String]) -> Vec<String> {
    let w = want.trim().to_lowercase();
    let mut near: Vec<String> = names.iter().filter(|n| { let l = n.to_lowercase(); !w.is_empty() && (l.contains(&w) || w.contains(&l)) }).cloned().collect();
    if near.is_empty() {
        let wc: HashSet<char> = w.chars().filter(|c| !c.is_whitespace()).collect();
        let mut scored: Vec<(usize, &String)> = names.iter().map(|n| (n.to_lowercase().chars().filter(|c| wc.contains(c)).collect::<HashSet<_>>().len(), n))
            .filter(|(k, _)| *k * 2 >= wc.len().max(1)).collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0));
        near = scored.into_iter().map(|(_, n)| n.clone()).collect();
    }
    near.truncate(8);
    near
}

/// `exterior schedule list | add <HH:MM> <话题名> <内容> | rm <编号>`: the schedules setting, read and written directly
/// (nothing else in the settings changes). Times are exterior's local time (旧金山 on Lazycat).
pub fn schedule_cmd(what: &str, rest: &str) -> Result<String, String> {
    let mut c = store::config();
    let spec = c["params"]["schedules"].as_str().unwrap_or("").to_string();
    let mut entries: Vec<String> = spec.split("||").map(|e| e.trim().to_string()).filter(|e| !e.is_empty()).collect();
    let save = |c: &mut Value, entries: &[String]| {
        if !c["params"].is_object() { c["params"] = json!({}); }
        if entries.is_empty() { c["params"].as_object_mut().unwrap().remove("schedules"); } else { c["params"]["schedules"] = json!(entries.join(" || ")); }
        store::set_config(c);
    };
    match what.trim() {
        "list" | "" => Ok(text::schedule_list(&entries)),
        "add" => {
            let names: Vec<String> = LIVE.lock().unwrap().clone().map(|s| s.lock().unwrap().values().filter(|t| !t.deleted).map(|t| t.name.clone()).collect()).unwrap_or_default();
            let (at, topic, body) = schedule_parse(rest, &names).ok_or(text::SCHEDULE_USAGE)?;
            if !names.contains(&topic) { return Err(text::schedule_no_topic(&topic, &near_names(&topic, &names).join("、"))); }
            if body.contains("||") { return Err(text::SCHEDULE_BARS.into()); }
            let e = format!("{at}|{topic}|{body}");
            if schedules(&e).is_empty() { return Err(text::SCHEDULE_USAGE.into()); }
            entries.push(e.clone());
            save(&mut c, &entries);
            store::log(&format!("schedule add: {}", e.chars().take(80).collect::<String>()));
            Ok(text::schedule_added(entries.len(), &e))
        }
        "rm" => {
            let n: usize = rest.trim().trim_start_matches('#').parse().ok().filter(|n| *n >= 1 && *n <= entries.len()).ok_or_else(|| text::schedule_no(rest.trim(), entries.len()))?;
            let gone = entries.remove(n - 1);
            save(&mut c, &entries);
            store::log(&format!("schedule rm: {}", gone.chars().take(80).collect::<String>()));
            Ok(text::schedule_removed(n, &gone))
        }
        _ => Err(text::SCHEDULE_USAGE.into()),
    }
}

/// "07:30 exterior 开发 内容…" → ("07:30", topic, content). The topic is the longest known topic name the rest starts
/// with, since names may have spaces; else the first word.
fn schedule_parse(s: &str, names: &[String]) -> Option<(String, String, String)> {
    let s = s.trim();
    let (at, rest) = s.split_once(char::is_whitespace)?;
    let (h, m) = at.split_once(':')?;
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    if h > 23 || m > 59 { return None; }
    let rest = rest.trim_start();
    let mut known: Vec<String> = names.to_vec();
    known.sort_by_key(|n| std::cmp::Reverse(n.len()));
    let (topic, body) = known.iter().filter(|n| !n.is_empty())
        .find_map(|n| rest.strip_prefix(n.as_str()).filter(|b| b.starts_with(char::is_whitespace)).map(|b| (n.clone(), b.trim().to_string())))
        .or_else(|| rest.split_once(char::is_whitespace).map(|(t, b)| (t.to_string(), b.trim().to_string())))?;
    if body.is_empty() { return None; }
    Some((format!("{h:02}:{m:02}"), topic, body))
}

fn schedules(spec: &str) -> Vec<(i64, String, String)> {
    spec.split("||").filter_map(|e| {
        let mut f = e.trim().splitn(3, '|');
        let (t, topic, content) = (f.next()?.trim(), f.next()?.trim(), f.next()?.trim());
        let (h, m) = t.split_once(':')?;
        let (h, m): (i64, i64) = (h.trim().parse().ok()?, m.trim().parse().ok()?);
        (h < 24 && m < 60 && !topic.is_empty() && !content.is_empty()).then(|| (h * 60 + m, topic.to_string(), content.to_string()))
    }).collect()
}

/// Which schedules are due now: (minute of day, day number) in local time → entries to fire, given what fired today.
fn due(list: &[(i64, String, String)], minute: i64, day: i64, fired: &Value) -> Vec<(String, String, String)> {
    list.iter().filter(|(at, _, _)| minute >= *at && minute - at <= SCHEDULE_LATE).filter_map(|(at, topic, content)| {
        let key = format!("{at}|{topic}|{content}");
        (fired[&key].as_i64() != Some(day)).then(|| (key, topic.clone(), content.clone()))
    }).collect()
}

fn scheduled(sessions: &Sessions, own: &Own, tx: &Sender<Ev>) {
    let list = schedules(&params::get("schedules"));
    if list.is_empty() { return; }
    let local = store::now() as i64 + crate::web::offset();
    let mut fired = store::state("schedules");
    if !fired.is_object() { fired = json!({}); }
    for (key, topic, content) in due(&list, local % 86400 / 60, local / 86400, &fired) {
        fired[&key] = json!(local / 86400);
        store::set_state("schedules", fired.clone());
        // `--fork <新话题名> [--model M] <内容>`: a copy of the topic is opened ({date} → today) and gets the content
        let (topic, content) = match fork_opts(&content) {
            Some((name, model, rest)) => {
                let base = name.replace("{date}", &month_day(local / 86400));
                let names: Vec<String> = sessions.lock().unwrap().values().filter(|s| !s.deleted).map(|s| s.name.clone()).collect();
                let new = (1..).map(|i| if i == 1 { base.clone() } else { format!("{base}-{i}") }).find(|n| !names.contains(n)).unwrap_or(base);
                match fork_open(&new, &topic, model.as_deref()) {
                    Ok(_) => (new, rest),
                    Err(e) => { store::log(&format!("schedule fork {topic} -> {new} failed: {e}")); continue }
                }
            }
            None => (topic, content),
        };
        let tid = sessions.lock().unwrap().values().find(|s| !s.deleted && s.name == topic).map(|s| s.tid.clone());
        let Some(tid) = tid else { store::log(&format!("schedule: no topic named {topic}")); continue };
        // a topic in focus mode (exterior reject): today's is not handed over
        if reject::refuses(&tid, &[]).is_some() { store::log(&format!("schedule -> {topic}: refused (reject)")); continue; }
        store::log(&format!("schedule -> {topic}: {}", content.chars().take(60).collect::<String>()));
        send(own, sessions, &tid, &text::sys(&text::scheduled(&content)));
        // a scheduled turn is a turn like any other: an idle compaction may follow it (some topics have no other)
        store::note_set(&tid, "idle_compact_wait", Value::Null);
        handle(sessions, own, tx, &tid, &format!("{} {} {content}", text::SCHEDULE_FROM, params::get("relay_mark")), Src::Other);
    }
}

/// `--fork <新话题名> [--model M] <内容>` at the front of a scheduled message → (name, model, content).
fn fork_opts(content: &str) -> Option<(String, Option<String>, String)> {
    let rest = content.strip_prefix("--fork")?.strip_prefix(char::is_whitespace)?.trim_start();
    let (name, mut rest) = rest.split_once(char::is_whitespace)?;
    let mut model = None;
    if let Some(r) = rest.trim_start().strip_prefix("--model").and_then(|r| r.strip_prefix(char::is_whitespace)) {
        let (m, r2) = r.trim_start().split_once(char::is_whitespace)?;
        model = Some(m.to_string());
        rest = r2;
    }
    let rest = rest.trim();
    (!name.is_empty() && !rest.is_empty()).then(|| (name.to_string(), model, rest.to_string()))
}

/// Day number (days since 1970-01-01) → "MM-DD".
fn month_day(days: i64) -> String {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{m:02}-{d:02}")
}

/// When each topic's agent last said anything (any event).
static HEARD: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);
fn heard(tid: &str) { HEARD.lock().unwrap().get_or_insert_with(HashMap::new).insert(tid.to_string(), store::now()); }
fn last_heard(tid: &str) -> Option<u64> { HEARD.lock().unwrap().as_ref()?.get(tid).copied() }

fn ev_tid(ev: &Ev) -> &str {
    match ev {
        Ev::Text { tid, .. } | Ev::Done { tid, .. } | Ev::Session { tid, .. } | Ev::Note { tid, .. } | Ev::Retry { tid, .. } | Ev::Resolved { tid, .. } | Ev::Step { tid, .. }
        | Ev::Exhausted { tid, .. } | Ev::Context { tid, .. } | Ev::Usage { tid, .. } | Ev::Quota { tid, .. } | Ev::Exited { tid, .. } => tid,
    }
}

/// A topic that seems stuck: its turn has said nothing for stuck_min minutes, or its agent stopped mid-turn and has
/// not been taken up again for as long. The global topic is told once (per turn, per stop), with what is known.
fn stuck_check(sessions: &Sessions, own: &Own, tx: &Sender<Ev>) {
    let min = params::num("stuck_min");
    if min == 0 { return; }
    let (now, limit) = (store::now(), min * 60);
    let global = params::get("global_topic");
    let mut warn: Vec<(String, String, String)> = vec![];
    {
        let ss = sessions.lock().unwrap();
        let Some(g) = ss.values().find(|s| !s.deleted && s.name == global).map(|s| s.tid.clone()) else { return };
        for s in ss.values().filter(|s| !s.deleted && s.tid != g) {
            let n = store::note(&s.tid);
            let since = last_heard(&s.tid).unwrap_or(0).max(n["active"].as_u64().unwrap_or(0));
            let (key, why) = if s.pending && now >= since + limit {
                (format!("quiet:{since}"), text::stuck_quiet(&s.name, (now - since) / 60))
            } else if n["wait_msg"].is_string() && now >= n["wait_since"].as_u64().unwrap_or(now) + limit {
                (format!("exited:{}", n["wait_since"]), text::stuck_exited(&s.name, (now - n["wait_since"].as_u64().unwrap_or(now)) / 60, n["last_error"].as_str().unwrap_or("")))
            } else { continue };
            if n["stuck_warned"].as_str() == Some(key.as_str()) { continue; }
            store::note_set(&s.tid, "stuck_warned", json!(key));
            warn.push((g.clone(), s.name.clone(), why));
        }
    }
    for (g, name, why) in warn {
        store::log(&format!("stuck: {name}"));
        send(own, sessions, &g, &text::sys_warn(&why));
        handle(sessions, own, tx, &g, &format!("exterior {} {why}", params::get("relay_mark")), Src::Other);
    }
}

/// Claude Code compacts a long conversation while it sits idle, before the prompt cache expires, so coming back
/// later does not pay for the whole context again; it does that only in its terminal, not in the mode exterior runs
/// it in. exterior does the same through the agent's own /compact, in the open: idle_compact_min minutes after a turn
/// ended, once per turn, when the agent's process is still there and the context is at least idle_compact_tokens.
fn due_compact(n: &Value, now: u64, running: bool, min: u64, tokens: u64) -> bool {
    let end = n["turn_end"].as_u64().unwrap_or(0);
    // after one idle compaction, nothing more until someone talks in the topic again: compacting a conversation
    // nobody came back to only burns tokens
    min > 0 && running && end > 0 && now >= end + min * 60 && n["context"].as_u64().unwrap_or(0) >= tokens
        && n["idle_compacted"].as_u64() != Some(end) && n["status"] == st::IDLE && n["idle_compact_wait"] != true
}

fn idle_compact(sessions: &Sessions, own: &Own, tx: &Sender<Ev>) {
    let (min, tokens, now) = (params::num("idle_compact_min"), params::num("idle_compact_tokens"), store::now());
    if min == 0 { return; }
    let due: Vec<(String, u64)> = sessions.lock().unwrap().values()
        .filter(|s| !s.deleted && s.agent.is_some() && !s.pending)
        .filter_map(|s| { let n = store::note(&s.tid); due_compact(&n, now, true, min, tokens).then(|| (s.tid.clone(), n["context"].as_u64().unwrap_or(0))) })
        .collect();
    for (tid, ctx) in due {
        let end = store::note(&tid)["turn_end"].clone();
        store::note_set(&tid, "idle_compacted", end);
        store::note_set(&tid, "idle_compact_wait", json!(true));
        store::log(&format!("{tid}: idle {min} min, context {ctx} tokens: /compact"));
        send(own, sessions, &tid, &text::sys(&text::idle_compact(min, ctx)));
        handle(sessions, own, tx, &tid, "/compact", Src::Other);
    }
}

/// How often a cut-off turn is sent again for its device: it may drop off twice in a row (11-27: a reboot, then the
/// LazyCat client updating itself), while a message that itself ends the agent must not loop. A restart marks the
/// turn it sends again `true`: once, as a turn that itself restarts exterior must not loop either.
const DEVICE_RESENDS: u64 = 3;
fn resends(v: &Value) -> u64 { if *v == json!(true) { DEVICE_RESENDS } else { v.as_u64().unwrap_or(0) } }
fn may_wait_again(v: &Value) -> bool { resends(v) < DEVICE_RESENDS }

/// What waits for the device once `line` joins what already waited there: each once, in order. A message that was
/// itself being sent again loses its resend note, which goes in front of the whole when it is sent.
fn waiting_with(prev: Option<&str>, line: &str) -> String {
    let note = text::resent("");
    let line = line.strip_prefix(note.as_str()).unwrap_or(line).trim();
    match prev.map(|p| p.strip_prefix(note.as_str()).unwrap_or(p).trim()).filter(|p| !p.is_empty()) {
        Some(p) if p.contains(line) => p.to_string(),
        Some(p) => format!("{p}\n\n{line}"),
        None => line.to_string(),
    }
}

/// A message whose agent could not start because its device does not answer (rebooting, off the network, its ssh
/// entry down; 11-27 the Mac's 8822 for 8 minutes, and a relay, a schedule and the user's question were lost) is
/// kept with what already waited there, and goes once the device is back (retry_waiting). The device is asked in
/// the background: that may take as long as ssh's timeout, and the caller holds the sessions.
fn keep_if_away(sessions: &Sessions, own: &Own, chat: &str, dev: &str, line: &str, user: bool) {
    // a command is the user's to give again
    if line.starts_with('/') { return; }
    static KEEP: Mutex<()> = Mutex::new(());
    let (sessions, own, chat, dev, line) = (sessions.clone(), own.clone(), chat.to_string(), dev.to_string(), line.to_string());
    std::thread::spawn(move || {
        let Some(d) = store::device(&dev) else { return };
        if crate::host::alive(&d) { return; }
        let name = {
            let _k = KEEP.lock().unwrap();
            let n = store::note(&chat);
            if !n["wait_msg"].is_string() { store::note_set(&chat, "wait_since", json!(store::now())); }
            store::note_set(&chat, "wait_msg", json!(waiting_with(n["wait_msg"].as_str(), &line)));
            if user { store::note_set(&chat, "turn_user", json!(true)); }
            n["name"].as_str().unwrap_or(&chat).to_string()
        };
        store::log(&format!("{name}: device {dev} does not answer, message kept until it is back"));
        send(&own, &sessions, &chat, &text::sys(text::KEPT_FOR_DEVICE));
    });
}

/// Topics whose turn was cut off when the agent's process went away (device rebooted, network dropped), or whose
/// message could not start for it (keep_if_away): once the device answers again, send the message again. One check
/// at a time, in the background.
fn retry_waiting(sessions: &Sessions, own: &Own, tx: &Sender<Ev>) {
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let mut waiting: Vec<Value> = store::notes().into_iter().filter(|n| n["wait_msg"].is_string() && n["deleted"] != true).collect();
    // one by one, the pinned topics first (see resume_gap_s)
    waiting.sort_by_key(|n| !is_pinned(n["topic"].as_str().unwrap_or("")));
    if waiting.is_empty() || BUSY.swap(true, std::sync::atomic::Ordering::SeqCst) { return; }
    let (sessions, own, tx) = (sessions.clone(), own.clone(), tx.clone());
    std::thread::spawn(move || {
        let max = params::num("wait_hours") * 3600;
        let mut up: HashMap<String, bool> = HashMap::new();
        let mut resent_any = false;
        for n in waiting {
            let tid = n["topic"].as_str().unwrap_or("").to_string();
            let msg = n["wait_msg"].as_str().unwrap_or("").to_string();
            if store::now().saturating_sub(n["wait_since"].as_u64().unwrap_or(0)) > max {
                store::log(&format!("{}: device did not come back in time, giving up", n["name"]));
                store::note_set(&tid, "wait_msg", Value::Null);
                dispatch_next(&sessions, &own, &tx, &tid);
                continue;
            }
            let dev = n["device"].as_str().unwrap_or("").to_string();
            let ok = *up.entry(dev.clone()).or_insert_with(|| store::device(&dev).map(|d| crate::host::alive(&d)).unwrap_or(false));
            if !ok { continue; }
            // changed in the meantime: a turn started (the user moved on: his newer message stands, nothing to
            // repeat), or another message joined it (keep_if_away): that one goes next round
            if store::note(&tid)["wait_msg"].as_str() != Some(msg.as_str()) { continue; }
            // what the topic still has to send (the notice that it is waiting, among others) goes first: next round
            if owes(&tid) { continue; }
            if resent_any {
                std::thread::sleep(params::secs("resume_gap_s"));
                if store::note(&tid)["wait_msg"].as_str() != Some(msg.as_str()) { continue; }
            }
            resent_any = true;
            store::note_set(&tid, "wait_msg", Value::Null);
            store::log(&format!("{}: device back, resending", n["name"]));
            send(&own, &sessions, &tid, &text::sys(text::DEVICE_BACK));
            let line = if msg.starts_with('/') { msg } else { text::resent(&msg) };
            handle(&sessions, &own, &tx, &tid, &line, Src::Queued(store::note(&tid)["turn_user"] == true));
            // counted (may_wait_again): the device may drop off again before this turn ends
            store::note_set(&tid, "turn_resent", json!(resends(&n["turn_resent"]) + 1));
        }
        BUSY.store(false, std::sync::atomic::Ordering::SeqCst);
    });
}

/// Topics with a role (topic_roles: the coordinators, the recorder, and so on) are pinned like the global topic, so
/// they stay at the top of the group. Only topics that exist are pinned (brief would create a missing one); each once
/// per run, and again when one is renamed or newly given a role.
/// The pinned topics (the global topic and those with a role): their messages go before everyone else's, both ways.
static PINNED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
fn is_pinned(tid: &str) -> bool { PINNED.lock().unwrap().as_ref().is_some_and(|p| p.contains(tid)) }
fn mark_pinned(sessions: &Sessions) {
    let mut want: HashSet<String> = crate::prompt::roles().into_iter().map(|(t, _)| t).collect();
    want.insert(params::get("global_topic"));
    let tids = sessions.lock().unwrap().values().filter(|s| !s.deleted && want.contains(&s.name)).map(|s| s.tid.clone()).collect();
    *PINNED.lock().unwrap() = Some(tids);
}

fn ensure_pins(sessions: &Sessions) {
    mark_pinned(sessions);
    static DONE: Mutex<Option<HashSet<String>>> = Mutex::new(None);
    let names: HashSet<String> = sessions.lock().unwrap().values().filter(|s| !s.deleted).map(|s| s.name.clone()).collect();
    let want: Vec<String> = crate::prompt::roles().into_iter().map(|(t, _)| t).filter(|t| names.contains(t)).collect();
    for name in want {
        if DONE.lock().unwrap().get_or_insert_with(HashSet::new).contains(&name) { continue; }
        match brief::post("/api/bots/user_topic", json!({"name": name, "pin": true})) {
            Ok(_) => { store::log(&format!("pinned {name}")); DONE.lock().unwrap().get_or_insert_with(HashSet::new).insert(name); }
            Err((c, v)) => store::log(&format!("pin {name} failed: {c} {v}")),
        }
    }
}

/// The global topic: created as the user (brief does it with his account, since only his topics are adopted
/// and only he can pin) if he has none with that title, and pinned. Safe to repeat.
fn ensure_global() {
    let name = params::get("global_topic");
    match brief::post("/api/bots/user_topic", json!({"name": name, "pin": true})) {
        Ok(v) => { store::log(&format!("global topic {name}: {}", v["chat"])); store::set_state("global", json!({"ok": true, "time": store::now(), "msg": text::global_ready(&name)})); }
        Err((c, v)) => { store::log(&format!("global topic {name} failed: {c} {v}")); store::set_state("global", json!({"ok": false, "time": store::now(), "msg": text::global_failed(&name, &format!("{c} {v}"))})); }
    }
}

/// "/model@some_bot 3" → "/model 3": in groups Telegram adds the bot's name to commands.
fn strip_bot_mention(t: &str) -> String {
    if !t.starts_with('/') { return t.to_string(); }
    let head = t.split_whitespace().next().unwrap_or("");
    match head.split_once('@') { Some((cmd, _)) => format!("{cmd}{}", &t[head.len()..]), None => t.to_string() }
}

/// The user sent a picture or a file: put it in the topic's folder and tell the agent where it is.
fn with_file(sessions: &Sessions, chat: &str, id: u64, media: &Value, msg: &str) -> String {
    let (dev, dir) = { let ss = sessions.lock().unwrap(); match ss.get(chat) { Some(s) => (s.dev.clone(), s.dir.clone()), None => return msg.to_string() } };
    let kind = text::file_kind(media["kind"] == "image");
    let name: String = media["name"].as_str().unwrap_or("file").chars().map(|c| if c == '/' || c == '\\' || c.is_control() { '_' } else { c }).collect();
    let path = format!("{dir}/files/{id}_{name}");
    let r = store::device(&dev).ok_or_else(|| text::device_missing(&dev))
        .and_then(|d| brief::download(media["url"].as_str().unwrap_or("")).and_then(|b| crate::host::write_bytes(&d, &path, &b)));
    let (base, user) = (msg.trim(), params::get("user_name"));
    let line = match r {
        Ok(()) => { store::log(&format!("file for {chat}: {path}")); text::file_saved(&user, kind, &path) }
        Err(e) => { store::log(&format!("file for {chat} failed: {e}")); text::file_failed(&user, kind, &e) }
    };
    format!("{base}\n\n{line}").trim().to_string()
}

fn agent_names(dev: &str) -> Vec<String> {
    store::device(dev).map(|d| d["agents"].as_array().into_iter().flatten().filter_map(|a| a["name"].as_str().map(String::from)).collect()).unwrap_or_default()
}

fn handle(sessions: &Sessions, own: &Own, tx: &Sender<Ev>, chat: &str, msg: &str, src: Src) {
    // /exterior_reject [on|off|allow|unallow|status …] from the user: answered here, the agent and its turn are left alone
    if src.user() {
        let t = msg.trim();
        let head = t.split_whitespace().next().unwrap_or("");
        if head == format!("/{OWN}reject") {
            store::log(&format!("<- {chat}: {}", t.chars().take(80).collect::<String>()));
            let r = reject_cmd(chat, "", &t[head.len()..], true).unwrap_or_else(|e| e);
            send(own, sessions, chat, &text::sys(&r));
            return;
        }
    }
    let mut src = src;
    let mut plain = false;
    let mut kick = false;
    let mut reply: Option<String> = None;
    let mut reply_buttons: Option<Value> = None;
    let mut reply_raw = false;
    let mut transfer: Option<(String, String)> = None;
    let mut ctl: Option<(agents::Ctl, Kind, &'static str, String)> = None;
    {
        let mut ss = sessions.lock().unwrap();
        let Some(s) = ss.get_mut(chat) else { return };
        s.active = Instant::now();
        store::note_set(chat, "active", json!(store::now()));
        store::log(&format!("<- {}: {}", s.name, msg.chars().take(80).collect::<String>()));
        let t = msg.trim();
        // anything but exterior's own carrying on (a message from the user, /exterior_stop) ends the automatic retries
        let retried = store::note(chat)["net_retry"].as_u64().unwrap_or(0);
        if retried > 0 && t != text::NET_CONTINUE {
            store::note_set(chat, "net_retry", Value::Null);
            // the second before carrying on is over too; on /exterior_stop what waits goes on (below)
            if s.hold && !s.pending { s.hold = false; kick = true; }
        }
        let n = store::note(chat);
        let cur = n["agent"].as_str().unwrap_or("").to_string();
        let dev = store::device(&s.dev);
        let cur_kind = dev.as_ref().and_then(|d| store::agent(d, &cur)).and_then(|r| Kind::parse(r["kind"].as_str().unwrap_or("")));
        let mut say: Option<String> = None;
        let head = t.split_whitespace().next().unwrap_or("");
        let arg = t[head.len()..].trim().to_string();
        // a command: exterior's own (exterior_…), else the current agent's: from the table (pi, codex) or passed on
        // as the agent's own command; anything the agent does not have goes to it as it is
        let own_cmd = head.strip_prefix('/').and_then(|h| h.strip_prefix(OWN));
        let agent_cmd: Option<String> = match (head.strip_prefix('/'), cur_kind) {
            (Some(h), Some(k)) if own_cmd.is_none() => store::state("menu")[h][k.name()].as_str().map(String::from),
            _ => None,
        };
        let builtin = match (&agent_cmd, cur_kind) { (Some(o), Some(k)) => agents::builtin(k, o).map(|n| (k, n)), _ => None };
        // one of agy's command-line commands: run on its own, its output goes to the topic as it is
        let agy_cli = cur_kind == Some(Kind::Agy) && agent_cmd.is_some()
            && head.strip_prefix('/').is_some_and(|h| store::state("agy_cli").as_array().is_some_and(|l| l.iter().any(|x| x == h)));
        if head == "/commands" || own_cmd == Some("commands") {
            match cur_kind {
                Some(k) => { let (t, b) = commands_page(k, &cur, arg.parse().unwrap_or(1)); reply = Some(t); reply_buttons = Some(b); }
                None => reply = Some(text::NO_COMMANDS.into()),
            }
        } else if own_cmd == Some("exit") {
            if let Some(a) = s.agent.as_mut() { a.stop(); a.kill(); }
            s.agent = None; s.gen += 1; s.pending = false;
            store::note_set(chat, "session", Value::Null);
            store::note_set(chat, "resolved", Value::Null);
            store::note_set(chat, "from", Value::Null);
            store::note_set(chat, "turn_msg", Value::Null);
            store::note_set(chat, "turn_msgs", Value::Null);
            set_status(chat, st::NEW);
            reply = Some(text::session_ended(&cur));
        } else if let Some((k, name)) = builtin {
            if agents::is_quit(name) {
                if let Some(a) = s.agent.as_mut() { a.stop(); a.kill(); }
                s.agent = None; s.gen += 1; s.pending = false;
                set_status(chat, st::STOPPED);
                reply = Some(text::QUIT.into());
            } else if name == "copy" && k == Kind::Codex {
                match n["last_answer"].as_str().filter(|a| !a.trim().is_empty()) { Some(a) => { reply = Some(a.to_string()); reply_raw = true; } None => reply = Some(text::NOTHING_TO_COPY.into()) }
            } else {
                if s.agent.is_none() {
                    if let Err(e) = start_agent(s, tx) { reply = Some(text::start_failed(&cur, &e)); }
                }
                if let Some(a) = s.agent.as_ref() { ctl = Some((a.ctl(), k, name, arg.clone())); }
            }
        } else if own_cmd == Some("stop") {
            match s.agent.as_mut() {
                Some(a) if s.pending => a.stop(),
                _ if retried > 0 => reply = Some(text::sys(&text::net_given_up(retried))),
                _ => reply = Some(text::NOTHING_RUNNING.into()),
            }
        } else if own_cmd == Some("agent") && arg.is_empty() {
            reply = Some(text::current_agent(&cur));
            let names: Vec<(String, String)> = agent_names(&s.dev).into_iter().filter(|n| *n != cur).map(|n| (n.clone(), format!("/{OWN}agent {n}"))).collect();
            reply_buttons = Some(buttons(in_rows(names, 4)));
        } else if own_cmd == Some("agent") && arg.split_once('/').is_some_and(|(d, _)| d.trim() != s.dev) {
            // `设备/agent`: the topic moves to another device (Yao 12-10). Its conversation's record is copied there in
            // the background; the new agent gets it with where the topic was; the folder's files stay where they are
            let (dn, want) = arg.split_once('/').map(|(d, a)| (d.trim().to_string(), a.trim().to_string())).unwrap_or_default();
            match store::device(&dn) {
                None => reply = Some(text::device_missing(&dn)),
                Some(nd) if store::agent(&nd, &want).is_none() => reply = Some(text::no_such_agent(&want, &agent_names(&dn).join("、"))),
                Some(nd) => {
                    let sid = n["session"].as_str().map(String::from);
                    let prev = sid.as_ref().and_then(|id| cur_kind.map(|k| agents::resume_line(k, n["resolved"].as_str().unwrap_or(&cur), id)));
                    if let Some(a) = s.agent.as_mut() { a.stop(); a.kill(); }
                    s.agent = None; s.gen += 1; s.pending = false; s.hold = true;
                    let (old_dev, old_dir) = (s.dev.clone(), s.dir.clone());
                    store::note_set(chat, "dir", Value::Null);
                    let new_dir = dir_for(&dn, chat, &s.name);
                    for (k, v) in [("device", json!(dn)), ("dir", json!(new_dir)), ("agent", json!(want)), ("model", Value::Null),
                                   ("session", Value::Null), ("resolved", Value::Null), ("last_error", Value::Null), ("service_tier", Value::Null)] {
                        store::note_set(chat, k, v);
                    }
                    s.dev = dn.clone(); s.dir = new_dir.clone();
                    set_status(chat, st::STOPPED);
                    store::log(&format!("{}: {old_dev}:{cur} -> {dn}:{want} (dir {new_dir}, prev {prev:?})", s.name));
                    reply = Some(text::moving_device(&old_dev, &dn, &want));
                    let (own, sessions, tx, chat, od) = (own.clone(), sessions.clone(), tx.clone(), chat.to_string(), dev.clone());
                    std::thread::spawn(move || move_device(&sessions, &own, &tx, &chat, od, &old_dir, nd, &new_dir, sid, prev, &want));
                }
            }
        } else if own_cmd == Some("agent") {
            // `本设备/agent` is the agent itself
            let want = arg.split_once('/').map(|(_, a)| a.trim().to_string()).unwrap_or_else(|| arg.clone());
            match dev.as_ref().and_then(|d| store::agent(d, &want)) {
                None => reply = Some(text::no_such_agent(&want, &agent_names(&s.dev).join("、"))),
                Some(_) if want == cur => reply = Some(text::already_agent(&cur)),
                // the same program under another name (agy and agy --model x, cx1 and cx1 -c service_tier=fast): the
                // session is the same one, so it is kept; what the old command line set becomes the topic's own choice
                Some(w) if dev.as_ref().and_then(|d| store::agent(d, &cur)).is_some_and(|c| c["kind"] == w["kind"]
                        && agents::same_program(c["command"].as_str().unwrap_or(""), w["command"].as_str().unwrap_or(""))) => {
                    let old_cmd = dev.as_ref().and_then(|d| store::agent(d, &cur)).and_then(|c| c["command"].as_str().map(String::from)).unwrap_or_default();
                    let new_cmd = w["command"].as_str().unwrap_or("").to_string();
                    let mut carried = vec![];
                    if n["model"].as_str().is_none_or(|m| m.is_empty()) && agents::cmd_model(&new_cmd).is_none() {
                        if let Some(m) = agents::cmd_model(&old_cmd) { store::note_set(chat, "model", json!(m)); carried.push(format!("模型 {m}")); }
                    }
                    if n["service_tier"].is_null() && agents::cmd_tier(&new_cmd).is_none() {
                        if let Some(t) = agents::cmd_tier(&old_cmd) { store::note_set(chat, "service_tier", json!(t)); carried.push(format!("service tier {t}")); }
                    }
                    if let Some(a) = s.agent.as_mut() { a.stop(); a.kill(); }
                    s.agent = None; s.gen += 1; s.pending = false;
                    store::note_set(chat, "agent", json!(want));
                    store::note_set(chat, "last_error", Value::Null);
                    store::log(&format!("{}: {cur} -> {want} (same program, session kept; {})", s.name, carried.join(", ")));
                    reply = Some(text::switched_same(&want, &if carried.is_empty() { String::new() } else { format!("，沿用{}", carried.join("、")) }));
                }
                // another account of the same agent (cc1 and cc2, agy1 and agy2): the conversation is copied over and goes on
                Some(w) if n["session"].is_string() && cur_kind.is_some_and(|k| matches!(k, Kind::Claude | Kind::Agy))
                        && Kind::parse(w["kind"].as_str().unwrap_or("")) == cur_kind
                        && cur_kind.is_some_and(|k| account_name(k, n["resolved"].as_str().unwrap_or(&cur)) && account_name(k, &want)) => {
                    let from = n["resolved"].as_str().unwrap_or(&cur).to_string();
                    if let Some(a) = s.agent.as_mut() { a.stop(); a.kill(); }
                    s.agent = None; s.gen += 1; s.pending = false;
                    store::note_set(chat, "agent", json!(want));
                    store::note_set(chat, "last_error", Value::Null);
                    set_status(chat, st::STOPPED);
                    store::log(&format!("{}: {cur} -> {want} (same agent, conversation copied)", s.name));
                    let (own, sessions, tx, chat, d, want) = (own.clone(), sessions.clone(), tx.clone(), chat.to_string(), dev.clone(), want.clone());
                    let sid = n["session"].as_str().map(String::from);
                    std::thread::spawn(move || switch_account(&sessions, &own, &tx, &chat, d, &from, &want, sid));
                }
                Some(_) => {
                    let old_session = n["session"].as_str().map(String::from);
                    let prev = old_session.as_ref().and_then(|id| cur_kind.map(|k| agents::resume_line(k, n["resolved"].as_str().unwrap_or(&cur), id)));
                    if let Some(a) = s.agent.as_mut() { a.stop(); a.kill(); }
                    s.agent = None; s.gen += 1; s.pending = false;
                    store::note_set(chat, "agent", json!(want));
                    store::note_set(chat, "model", Value::Null);
                    store::note_set(chat, "session", Value::Null);
                    store::note_set(chat, "resolved", Value::Null);
                    store::note_set(chat, "last_error", Value::Null);
                    store::log(&format!("{}: {cur} -> {want} (prev {prev:?})", s.name));
                    match prev {
                        None => { set_status(chat, st::NEW); reply = Some(text::switched_agent(&want)); }
                        Some(p) => { store::note_set(chat, "from", json!(p)); transfer = Some((p, want.clone())); }
                    }
                }
            }
        } else if own_cmd == Some("account") {
            let acct = n["resolved"].as_str().unwrap_or(&cur).to_string();
            if cur_kind != Some(Kind::Claude) { reply = Some(text::wrong_agent(Kind::Claude.label(), &cur)); }
            else if arg.is_empty() {
                let (own, sessions, chat, d) = (own.clone(), sessions.clone(), chat.to_string(), dev.clone());
                std::thread::spawn(move || {
                    let r = d.ok_or_else(|| text::NO_DEVICE.to_string()).and_then(|d| account_buttons(&d, &acct));
                    match r {
                        Ok((t, b)) => { send_with(&own, &sessions, &chat, &text::sys(&t), Some(b)); }
                        Err(e) => { send(&own, &sessions, &chat, &text::sys_warn(&e)); }
                    }
                });
            } else {
                let want = if arg.starts_with("cc") { arg.clone() } else { format!("cc{arg}") };
                if dev.as_ref().and_then(|d| store::agent(d, &want)).is_none() { reply = Some(text::no_such_account(&want)); }
                else if want == acct { reply = Some(text::already_account(&want)); }
                else {
                    if let Some(a) = s.agent.as_mut() { a.stop(); a.kill(); }
                    s.agent = None; s.gen += 1; s.pending = false;
                    set_status(chat, st::STOPPED);
                    let (own, sessions, tx, chat, d) = (own.clone(), sessions.clone(), tx.clone(), chat.to_string(), dev.clone());
                    let sid = n["session"].as_str().map(String::from);
                    std::thread::spawn(move || switch_account(&sessions, &own, &tx, &chat, d, &acct, &want, sid));
                }
            }
        } else if let Some(c) = own_cmd {
            reply = Some(text::no_such_command(&format!("{OWN}{c}")));
        } else if agy_cli && builtin.is_none() {
            let row = dev.as_ref().and_then(|d| store::agent(d, n["resolved"].as_str().unwrap_or(&cur)));
            let command = row.map(|r| r["command"].as_str().unwrap_or("").to_string()).unwrap_or_default();
            let (own, sessions, chat, d, dir, orig, arg) = (own.clone(), sessions.clone(), chat.to_string(), dev.clone(), s.dir.clone(), agent_cmd.clone().unwrap_or_default(), arg.clone());
            std::thread::spawn(move || {
                let r = d.ok_or_else(|| text::NO_DEVICE.to_string()).and_then(|d| agents::agy_cli(&d, &dir, &command, &orig, &arg));
                let t = match r {
                    Ok(o) if o.trim().is_empty() => text::sys(&text::no_output(Kind::Agy.label(), &orig)),
                    Ok(o) => format!("```\n{}\n```", o.trim()),
                    Err(e) => text::sys_warn(&e),
                };
                send(&own, &sessions, &chat, &t);
            });
        } else if let Some(orig) = &agent_cmd {
            // the agent's own command (claude's; pi's extensions, templates, skills), under the agent's own name.
            // claude's effort is remembered so a restarted process keeps it
            if cur_kind == Some(Kind::Claude) && orig == "effort" && agents::CLAUDE_EFFORTS.contains(&arg.as_str()) { store::note_set(chat, "effort", json!(arg)); }
            // a button whose value was too long to fit says "/model 3": the value is looked up
            let arg = chosen(chat, orig, &arg).unwrap_or(arg.clone());
            // claude's /model only lasts for its process: kept, so a restart (which resumes) uses it again
            let relay = cur_kind == Some(Kind::Claude) && orig == "model" && dev.as_ref().is_some_and(|d| agents::is_relay_model(d, &arg));
            // a relay model ("provider/model") before the device's relay is known (just after a start): not taken as
            // an Anthropic model either, which would be kept and fail at the next start
            let unknown = !relay && cur_kind == Some(Kind::Claude) && orig == "model" && agents::looks_relay(&arg)
                && dev.as_ref().is_some_and(|d| agents::relay_read_at(d) == 0);
            if unknown {
                if let Some(d) = dev.clone() { std::thread::spawn(move || agents::refresh_relay(&d)); }
                reply = Some(text::relay_unknown(&arg));
            } else if relay {
                // a relay model: for this session only (nothing kept). claude goes through the relay from its next
                // start, which is now if no turn runs (the session is resumed)
                if s.pending { reply = Some(text::relay_model_busy(&arg)); }
                else {
                    agents::set_temp_model(chat, &arg);
                    if let Some(a) = s.agent.as_mut() { a.stop(); a.kill(); }
                    s.agent = None; s.gen += 1;
                    store::log(&format!("{}: relay model {arg} for this session", s.name));
                    reply = Some(text::relay_model_set(&arg));
                }
            } else {
                if cur_kind == Some(Kind::Claude) && orig == "model" && !arg.is_empty() {
                    store::note_set(chat, "model", if arg == "default" { Value::Null } else { json!(arg) });
                    // back from a relay model: claude starts again on the account, with this model
                    if agents::on_relay(chat) && !s.pending {
                        if let Some(a) = s.agent.as_mut() { a.stop(); a.kill(); }
                        s.agent = None; s.gen += 1;
                        store::log(&format!("{}: back from the relay to {arg}", s.name));
                    }
                }
                say = Some(format!("/{orig}{}{arg}", if arg.is_empty() { "" } else { " " }));
            }
        } else {
            say = Some(msg.to_string());
            plain = true;
        }
        if let Some((p, _)) = &transfer { say = Some(p.clone()); }
        // an ordinary message (not a command): the user's go first. While a turn runs, the others wait in the queue;
        // the user's own cut any running turn short and go in at once
        if plain && !matches!(src, Src::Queued(_)) {
            let user = src.user();
            // held (being moved to another account): it waits, and goes once the move is done
            if s.hold && !s.pending { queue_add(chat, msg, user); say = None; }
            else if s.pending && s.agent.is_some() {
                // he wrote again while the turn he cut short is still stopping: it joins the queue, behind his first
                if user && store::note(chat)["cutting"] == true { queue_add(chat, msg, true); say = None; }
                else if user {
                    // the user's message cuts any running turn short (Yao 12-04: his message always goes in at once).
                    // A background turn's messages go back to the queue, right after his; his own cut-off turn is
                    // already in the session, like Esc, and is not repeated
                    let cut: Vec<String> = store::note(chat)["turn_msgs"].as_array().into_iter().flatten().filter_map(|m| m.as_str().map(String::from)).collect();
                    store::note_set(chat, "turn_msgs", Value::Null);
                    store::note_set(chat, "turn_msg", Value::Null);
                    store::note_set(chat, "cutting", json!(true));
                    let mut q = queue_get(chat);
                    let at = q.iter().position(|e| !e.1).unwrap_or(q.len());
                    q.insert(at, (msg.to_string(), true));
                    if !s.user { for (i, m) in cut.iter().enumerate() { q.insert(at + 1 + i, (text::resumed_after_user(m), false)); } }
                    queue_set(chat, &q);
                    store::log(&format!("{}: the user cuts a {} turn short", s.name, if s.user { "running" } else { "background" }));
                    say = None;
                    // every agent is asked to stop (agy answers session/cancel at once, 12-05 test); one that has not
                    // stopped within PREEMPT_WAIT is ended
                    if let Some(a) = s.agent.as_mut() { a.stop(); }
                    // an agent that does not stop: its process is ended; the queue goes on with a new one, which
                    // resumes the session (never pushed into the turn still running)
                    let (sessions, own, tx, chat, gen) = (sessions.clone(), own.clone(), tx.clone(), chat.to_string(), s.gen);
                    std::thread::spawn(move || {
                        std::thread::sleep(PREEMPT_WAIT);
                        let ended = {
                            let mut ss = sessions.lock().unwrap();
                            match ss.get_mut(&chat) {
                                // still the cut-off turn: his own (started from the queue) has cleared "cutting"
                                Some(s) if s.pending && s.gen == gen && store::note(&chat)["cutting"] == true => {
                                    if let Some(a) = s.agent.as_mut() { a.kill(); }
                                    s.agent = None; s.gen += 1; s.pending = false;
                                    true
                                }
                                _ => false,
                            }
                        };
                        if ended {
                            store::log(&format!("{chat}: the cut-off turn did not stop; its process is ended"));
                            set_status(&chat, st::STOPPED);
                            dispatch_next(&sessions, &own, &tx, &chat);
                        }
                    });
                } else {
                    queue_add(chat, msg, user);
                    say = None;
                }
            } else if !queue_get(chat).is_empty() {
                // idle with messages waiting (a turn just ended): this one takes its place among them
                queue_add(chat, msg, user);
                say = queue_pop(chat).map(|(m, u)| { src = Src::Queued(u); m });
            }
        }
        if let Some(line) = say {
            if s.agent.is_none() {
                if let Err(e) = start_agent(s, tx) {
                    reply = Some(text::start_failed(store::note(chat)["agent"].as_str().unwrap_or(""), &e));
                    set_status(chat, st::ERROR); store::note_set(chat, "last_error", json!(e)); transfer = None;
                    keep_if_away(sessions, own, chat, &s.dev, &line, src.user());
                }
            }
            if let Some(a) = s.agent.as_mut() {
                // a new turn takes who started it; a message joining the running one keeps it
                if !s.pending {
                    s.user = src.user();
                    store::note_set(chat, "turn_user", json!(s.user));
                    // a new turn: any cut-off one is over
                    store::note_set(chat, "cutting", Value::Null);
                    // a turn that starts carries on the session, the cut-off turn in it: what waited for the device
                    // need not be repeated (cleared only now: a message whose start fails keeps it, keep_if_away)
                    store::note_set(chat, "wait_msg", Value::Null);
                    // accounts tried for lack of quota count only within one rotation
                    if store::note(chat)["rotating"] == true { store::note_set(chat, "rotating", Value::Null); } else { store::note_set(chat, "fb_tried", Value::Null); }
                }
                s.pending = true;
                if let Err(e) = a.say(&line) { s.pending = false; reply = Some(text::say_failed(&e)); }
                else if transfer.is_some() { set_status(chat, st::MOVING); }
                else {
                    // the agent may already have been running: the turn starts now either way
                    set_status(chat, st::RUNNING);
                    turn_push(chat, if plain { &line } else { msg });
                }
            }
        }
    }
    if let Some((_, want)) = &transfer { send(own, sessions, chat, &text::sys(&text::transferring(want))); }
    if let Some(r) = reply { let r = if reply_raw { r } else { text::as_sys(&r) }; send_with(own, sessions, chat, &r, reply_buttons); }
    if kick { dispatch_next(sessions, own, tx, chat); }
    if let Some((c, kind, name, arg)) = ctl {
        let (own, sessions, chat) = (own.clone(), sessions.clone(), chat.to_string());
        std::thread::spawn(move || {
            let a = control(&c, &chat, kind, name, &arg);
            if let Some(id) = &a.session { store::note_set(&chat, "session", json!(id)); }
            if a.started {
                // /review runs as a turn: its result arrives like an answer
                if let Some(s) = sessions.lock().unwrap().get_mut(&chat) { s.pending = true; }
                set_status(&chat, st::RUNNING);
            }
            let t = if a.raw { a.text.clone() } else { text::as_sys(&a.text) };
            send_with(&own, &sessions, &chat, &t, a.buttons);
        });
    }
}

/// What a table command (pi, codex) answers in the topic, and what it changed.
/// raw: what the agent itself answered, shown as it is; otherwise a notice of exterior's own (a choice to make,
/// or a failure).
struct Answer { text: String, buttons: Option<Value>, session: Option<String>, started: bool, raw: bool }

impl Answer {
    fn say(t: impl Into<String>) -> Answer { Answer { text: t.into(), buttons: None, session: None, started: false, raw: false } }
    fn raw(t: impl Into<String>) -> Answer { Answer { raw: true, ..Answer::say(t) } }
    fn choose(t: impl Into<String>, b: Value) -> Answer { Answer { buttons: Some(b), ..Answer::say(t) } }
}

/// The agent's answer to a request, as it gave it; or a notice that it gave none.
fn agent_said(kind: Kind, name: &str, d: &Value) -> Answer {
    let empty = d.is_null() || d.as_object().map(|o| o.keys().all(|k| k.starts_with('_'))).unwrap_or(false) || d.as_str().map(|t| t.trim().is_empty()).unwrap_or(false);
    if empty { return Answer::say(text::no_output(kind.label(), name)); }
    Answer::raw(match d.as_str() { Some(t) => t.to_string(), None => text::shown(&text::show(d)) })
}

/// The table commands (agents::BUILTINS), answered without holding the sessions lock. What the agent answers is
/// shown as it is; exterior adds only the buttons for a choice the agent offers.
fn control(c: &agents::Ctl, chat: &str, kind: Kind, name: &str, arg: &str) -> Answer {
    let cmd = name;
    match name {
        "model" if arg.is_empty() => match c.models() {
            Err(e) => Answer::say(text::models_failed(&e)),
            Ok(list) if list.is_empty() => Answer::say(text::NO_MODELS),
            Ok(list) => Answer::choose(text::CHOOSE_MODEL, choice_buttons(chat, cmd, list.into_iter().map(|m| (m.label, m.value)).collect(), 2)),
        },
        "model" => {
            let value = match arg.parse::<usize>() {
                Ok(i) => match chosen(chat, cmd, arg).or_else(|| c.models().ok().and_then(|l| l.get(i.wrapping_sub(1)).map(|m| m.value.clone()))) {
                    Some(v) => v,
                    None => return Answer::say(text::no_model_at(i, cmd)),
                },
                Err(_) => arg.to_string(),
            };
            match c.set_model(&value) {
                // codex takes the model with each turn: exterior keeps it, codex has nothing to say yet
                Ok(Value::Null) if kind == Kind::Codex => Answer::say(text::codex_model_kept(&value)),
                Ok(d) => agent_said(kind, name, &d),
                Err(e) => Answer::say(text::model_failed(&e)),
            }
        }
        "thinking" if arg.is_empty() => match c.thinking_levels() {
            Ok(levels) => Answer::choose(text::CHOOSE_THINKING, buttons(in_rows(levels.into_iter().map(|l| (l.clone(), format!("/{cmd} {l}"))).collect(), 3))),
            Err(e) => Answer::say(text::thinking_failed(&e)),
        },
        "name" | "rename" if arg.is_empty() => Answer::say(text::name_needed(cmd)),
        _ => match c.builtin(name, &chosen(chat, cmd, arg).unwrap_or_else(|| arg.to_string())) {
            Err(e) => Answer::say(text::failed(&e)),
            Ok(d) => {
                let mut a = match name {
                    // the choices the agent offers, as buttons
                    "resume" if arg.is_empty() && kind == Kind::Pi => {
                        let dir = d["_dir"].as_str().unwrap_or("");
                        let items: Vec<(String, String)> = d["output"].as_str().unwrap_or("").lines().map(str::trim).filter(|f| f.ends_with(".jsonl"))
                            .map(|f| (f.chars().take(40).collect(), format!("{dir}/{f}"))).collect();
                        if items.is_empty() { agent_said(kind, name, &d) } else { Answer::choose(text::CHOOSE_SESSION, choice_buttons(chat, cmd, items, 1)) }
                    }
                    "resume" if arg.is_empty() => {
                        let items: Vec<(String, String)> = d["data"].as_array().into_iter().flatten().filter_map(|t| {
                            let id = t["id"].as_str()?;
                            let label = t["name"].as_str().or(t["preview"].as_str()).unwrap_or(id).chars().take(40).collect();
                            Some((label, id.to_string()))
                        }).collect();
                        if items.is_empty() { agent_said(kind, name, &d) } else { Answer::choose(text::CHOOSE_SESSION, choice_buttons(chat, cmd, items, 1)) }
                    }
                    "fork" if arg.is_empty() && kind == Kind::Pi => {
                        let items: Vec<(String, String)> = d["messages"].as_array().into_iter().flatten().filter_map(|m| {
                            Some((m["text"].as_str()?.chars().take(30).collect(), m["entryId"].as_str()?.to_string()))
                        }).collect();
                        if items.is_empty() { agent_said(kind, name, &d) } else { Answer::choose(text::CHOOSE_FORK, choice_buttons(chat, cmd, items, 1)) }
                    }
                    // what a command printed, as it printed it
                    "diff" | "copy" => {
                        let out = d["stdout"].as_str().or(d["text"].as_str()).unwrap_or("").trim().to_string();
                        if out.is_empty() { agent_said(kind, name, &d) } else { Answer::raw(out) }
                    }
                    _ => agent_said(kind, name, &d),
                };
                // /review runs as a turn: its result arrives like an answer
                if name == "review" { a.started = true; }
                a.session = d["_session"].as_str().map(String::from);
                a
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn kept_for_the_device() {
        // what waits: each message once, in order, without the resend note in between
        assert_eq!(waiting_with(None, "a"), "a");
        assert_eq!(waiting_with(Some(""), "a"), "a");
        assert_eq!(waiting_with(Some("a"), "b"), "a\n\nb");
        assert_eq!(waiting_with(Some("a\n\nb"), "b"), "a\n\nb");
        assert_eq!(waiting_with(Some("a"), &text::resent("b")), "a\n\nb");
        assert_eq!(waiting_with(Some(&text::resent("a")), "b"), "a\n\nb");
        // sent again a few times for the device; a restart's resend (true) only once
        assert!(may_wait_again(&Value::Null) && may_wait_again(&json!(1)) && may_wait_again(&json!(2)));
        assert!(!may_wait_again(&json!(3)) && !may_wait_again(&json!(true)));
        assert_eq!(resends(&Value::Null) + 1, 1);
        assert_eq!(resends(&json!(2)) + 1, 3);
    }
    #[test]
    fn nothing_is_cut() {
        // a long answer and a huge tool output come out whole, across several messages
        let long: String = (0..5000).map(|i| format!("第 {i} 行\n")).collect();
        let parts = text::step("🔧 Bash · cat big.log", &long);
        assert!(parts.len() > 1 && parts[0].contains("（1/") && parts[0].starts_with("<details><summary><sub><i>"));
        let msgs = text::pack([vec!["开头".to_string()], parts, vec![long.clone()]].concat());
        assert!(msgs.iter().all(|m| m.chars().count() <= text::MESSAGE_MAX));
        let all = msgs.join("\n");
        for i in [0, 2500, 4999] { assert_eq!(all.matches(&format!("第 {i} 行\n")).count(), 2, "line {i}"); }
        // the answer never hides at the end of a message full of folded steps
        let m = text::pack(vec![text::step("💭 思考", "x")[0].clone(), "回答".into(), text::step("🔧 Bash", "y")[0].clone(), text::step("🔧 Bash", "z")[0].clone()]);
        assert_eq!(m.len(), 3);
        assert_eq!(m[1], "回答");
        // a backlog: the words go first, together; the steps after them, together
        let st = |t: &str| text::step(t, "y")[0].clone();
        let b = text::pack_backlog(vec![st("init"), "答一".into(), st("result"), st("init"), "答二".into(), st("result")]);
        assert_eq!(b.len(), 2);
        assert_eq!(b[0], "答一\n\n答二");
        assert!(b[1].starts_with("<details>") && b[1].matches("<details>").count() == 4);
        // one turn as usual: steps, then the answer, in order
        assert_eq!(text::pack_backlog(vec![st("Bash"), "答".into()]).len(), 2);
        assert_eq!(text::pack_backlog(vec![st("Bash"), "答".into()])[1], "答");
        // a blank line early on does not make it cut mid-line
        let body = format!("\n\n── 输出 ──\n{}", "一行代码;\n".repeat(20000));
        for part in text::split_text(&body, 28000) { assert!(part.ends_with(';') || part.ends_with(";\n"), "{}", &part[part.len() - 20..]); }
        // code fences inside the output do not break the block
        assert!(text::step("x", "a ``` b")[0].contains("````\na ``` b\n````"));
        // a long notice keeps its whole text, folded
        let n = text::sys_warn(&format!("出错了\n{}", "细节 ".repeat(100)));
        assert!(n.starts_with("<footer>⚠️ exterior · 出错了</footer>") && n.contains(&"细节 ".repeat(100).trim_end().to_string()));
    }

    #[test]
    fn idle_compaction_rule() {
        let n = json!({"turn_end": 1000, "context": 150000, "status": "idle"});
        assert!(!due_compact(&n, 1000 + 49 * 60, true, 50, 100000));
        assert!(due_compact(&n, 1000 + 50 * 60, true, 50, 100000));
        assert!(!due_compact(&n, 1000 + 50 * 60, false, 50, 100000), "no process, no cache to keep");
        assert!(!due_compact(&n, 1000 + 50 * 60, true, 0, 100000), "off");
        assert!(!due_compact(&json!({"turn_end": 1000, "context": 90000, "status": "idle"}), 9000, true, 50, 100000), "short context");
        assert!(!due_compact(&json!({"turn_end": 1000, "context": 150000, "status": "idle", "idle_compacted": 1000}), 9000, true, 50, 100000), "once per turn");
        assert!(!due_compact(&json!({"turn_end": 1000, "context": 150000, "status": "error"}), 9000, true, 50, 100000));
        // the compaction's own turn ended later, context still reported high: no second compaction without a message
        assert!(!due_compact(&json!({"turn_end": 5000, "context": 150000, "status": "idle", "idle_compacted": 1000, "idle_compact_wait": true}), 99999, true, 50, 100000));
    }

    #[test]
    fn scheduled_fork() {
        assert_eq!(fork_opts("--fork Somnus-{date} --model gemini-4-neon-low 按说明整理"), Some(("Somnus-{date}".into(), Some("gemini-4-neon-low".into()), "按说明整理".into())));
        assert_eq!(fork_opts("--fork 新话题 做事"), Some(("新话题".into(), None, "做事".into())));
        assert_eq!(fork_opts("--fork 只有名字"), None);
        assert_eq!(fork_opts("普通内容 --fork x"), None);
        assert_eq!(month_day(20802), "12-15");
        assert_eq!(month_day(0), "01-01");
        let u = uuid();
        assert!(u.len() == 36 && u.chars().filter(|c| *c == '-').count() == 4);
        assert!(agy_fork_cmd("abc", "def").contains("cascade_id='def'"));
        // an agent that does not answer in time (at start too) is tried again, not given up on
        assert!(agents::transient(&text::no_response(120)));
        assert!(!agents::transient("Authentication required"));
        let c = clone_dir_cmd("/a/src x", "/a/new");
        assert!(c.starts_with("if [ -e '/a/new' ]") && c.contains("cp -cR '/a/src x' '/a/new'") && c.contains("mkdir -p '/a/new'"));
    }

    #[test]
    fn telegram_refusals_not_retried() {
        assert!(refused(502, &json!({"error": "telegram_error", "message": "Bad Request: PHOTO_INVALID_DIMENSIONS"})));
        assert!(refused(502, &json!({"error": "telegram_error", "message": "Forbidden: bot was blocked by the user"})));
        assert!(!refused(502, &json!({"error": "telegram_error", "message": "Internal Server Error"})));
        assert!(!refused(502, &json!({"error": "bad_gateway"})));
        assert!(!refused(500, &json!({"error": "telegram_error", "message": "Bad Request: x"})));
    }

    #[test]
    fn watch_batches_by_chat() {
        let l = vec![("A".to_string(), "[1] x：a1".to_string()), ("B".into(), "[2] y：b1".into()), ("A".into(), "[3] x：a2".into())];
        let t = watch_batch(&l);
        assert!(t.starts_with("A → ") && t.contains("[1] x：a1\n[3] x：a2\n\nB → ") && t.ends_with("[2] y：b1"), "{t}");
    }
    #[test]
    fn watch_batch_option() {
        assert_eq!(split_batch("--batch 30m").unwrap(), (String::new(), Some(1800)));
        assert_eq!(split_batch("--all wechat --batch 2h").unwrap(), ("--all wechat".into(), Some(7200)));
        assert_eq!(split_batch("1@chatroom --batch 90s").unwrap(), ("1@chatroom".into(), Some(90)));
        assert_eq!(split_batch("--batch off").unwrap(), (String::new(), Some(0)));
        assert_eq!(split_batch("1@chatroom").unwrap(), ("1@chatroom".into(), None));
        assert!(split_batch("--batch x").is_err());
        assert_eq!(crate::text::watch_batch_note(1800), "（攒批时长 30 分钟）");
    }
    #[test]
    fn watch_list_changes() {
        let mut l: Vec<String> = vec![];
        assert!(!watch_update(&mut l, "all:wechat", true));
        assert!(watch_update(&mut l, "1@chatroom", false), "unwatching under all mutes");
        assert_eq!(l, vec!["all:wechat", "-1@chatroom"]);
        assert!(!watch_update(&mut l, "1@chatroom", true));
        assert_eq!(l, vec!["all:wechat", "1@chatroom"]);
        watch_update(&mut l, "2@chatroom", false);
        assert!(!watch_update(&mut l, "all:wechat", false));
        assert_eq!(l, vec!["1@chatroom"], "no all left: exclusions go");
        // --all wechat takes over the wechat chats watched one by one, not the Telegram ones
        let mut l: Vec<String> = vec!["1@chatroom".into(), "tg:u1".into(), "wxid_a".into()];
        watch_update(&mut l, "all:wechat", true);
        assert_eq!(l, vec!["tg:u1", "all:wechat"]);
        // unwatching a Telegram chat under all:wechat is just unwatching, no exclusion
        assert!(!watch_update(&mut l, "tg:u1", false));
        assert_eq!(l, vec!["all:wechat"]);
    }
    #[test]
    fn tg_user_chats() {
        assert!(super::tg_user_chat("tg:u9094997560"));
        assert!(!super::tg_user_chat("tgbot:812"));
        assert!(!super::tg_user_chat("wxid_1"));
        assert!(!super::tg_user_chat("all:telegram"));
    }
    #[test]
    fn file_limits() {
        let t = crate::text::file_too_big(42 * 1048576, false, 20 * 1048576);
        assert!(t.contains("42.0MB 超过 20MB 上限") && t.contains("ffmpeg"), "{t}");
        assert!(crate::text::file_too_big(50 * 1048576 + 1, true, 50 * 1048576).contains("大于 50.0MB"));
    }
    #[test]
    fn chat_by_name() {
        let f = vec![("1@chatroom".to_string(), "内存采购".to_string()), ("2@chatroom".into(), "内存采购二群".into()),
                     ("3@chatroom".into(), "同名".into()), ("4@chatroom".into(), "同名".into())];
        assert_eq!(pick_chat("内存采购", &f).unwrap(), "1@chatroom");
        assert_eq!(pick_chat("2@chatroom", &f).unwrap(), "2@chatroom");
        assert!(pick_chat("同名", &f).unwrap_err().contains("3@chatroom"));
        assert!(pick_chat("内存", &f).unwrap_err().contains("内存采购（1@chatroom）"), "a partial name lists candidates");
        assert_eq!(pick_chat("zenghaochen", &[]).unwrap(), "zenghaochen", "an id-like word is an id");
        assert!(pick_chat("不存在的群", &[]).is_err());
    }
    #[test]
    fn schedule_args() {
        let names = vec!["exterior 开发".to_string(), "exterior".to_string(), "主协调".to_string()];
        assert_eq!(schedule_parse("7:30 exterior 开发 看一眼 | 进度", &names), Some(("07:30".into(), "exterior 开发".into(), "看一眼 | 进度".into())));
        assert_eq!(schedule_parse("22:00 新话题 做点事", &names), Some(("22:00".into(), "新话题".into(), "做点事".into())));
        assert_eq!(schedule_parse("08:00 主协调 早报", &names).map(|x| x.1), Some("主协调".into()));
        assert_eq!(schedule_parse("25:00 主协调 x", &names), None);
        assert_eq!(schedule_parse("08:00 主协调", &names), None);
        assert!(crate::text::schedule_list(&["07:30|整理|整理".into()]).contains("1. 07:30 | 整理 | 整理"));
    }
    #[test]
    fn watch_all() {
        assert_eq!(watch_entry("--all"), "all");
        assert_eq!(watch_entry("--all wechat"), "all:wechat");
        assert_eq!(watch_entry("--all source=wechat"), "all:wechat");
        assert_eq!(watch_entry(" 123@chatroom "), "123@chatroom");
        assert!(watch_covers("all:wechat", "999@chatroom", "wechat"));
        assert!(!watch_covers("all:wechat", "tg:u1", "telegram"));
        assert!(watch_covers("all", "tg:u1", "telegram"));
        assert!(!watch_covers("all", "tgbot:5", "telegram"), "exterior's own topics are never watched");
        assert!(watch_covers("1@chatroom", "1@chatroom", "wechat") && !watch_covers("1@chatroom", "2@chatroom", "wechat"));
        assert!(crate::text::watching(&["all:wechat".into(), "tg:u1".into(), "-2@chatroom".into()]).contains("wechat 的全部会话"));
        assert!(crate::text::watching(&["all:wechat".into(), "-2@chatroom".into()]).contains("不盯 1 个：2@chatroom"));
    }
    #[test]
    fn renames() {
        // a rename changes the settings that name the topic, whole names only
        assert_eq!(rename_in_roles("旧主=global；复核 = comes; 旧主二=x", "旧主", "新主"), "新主=global；复核 = comes；旧主二=x");
        assert_eq!(rename_in_schedules("07:30|旧主|报 旧主 || 08:00|旧主二|a|b", "旧主", "新主"), "07:30|新主|报 旧主 || 08:00|旧主二|a|b");
        // an unknown name: the close ones, nothing guessed
        let names: Vec<String> = ["主协调 A", "主协调 B", "书记", "exterior 开发"].iter().map(|x| x.to_string()).collect();
        assert_eq!(near_names("主协调", &names), vec!["主协调 A", "主协调 B"]);
        assert_eq!(near_names("exterior", &names), vec!["exterior 开发"]);
        assert!(near_names("完全无关", &names).is_empty());
    }
    #[test]
    fn open_options() {
        let ok = |n: &str, a: Option<&str>, m: Option<&str>| Ok((n.to_string(), a.map(String::from), m.map(String::from), None, None));
        assert_eq!(open_args("话题 --device intel --agent claude"), Ok(("话题".to_string(), Some("claude".to_string()), None, Some("intel".to_string()), None)));
        assert_eq!(open_args("Somnus-12-15 --fork Polaris B --model m").map(|a| (a.0, a.2, a.4)), Ok(("Somnus-12-15".to_string(), Some("m".to_string()), Some("Polaris B".to_string()))));
        assert_eq!(open_args("美工 新话题 --agent cc3 --model m1"), ok("美工 新话题", Some("cc3"), Some("m1")));
        assert_eq!(open_args("话题 --model x"), ok("话题", None, Some("x")));
        assert_eq!(open_args("只有名字"), ok("只有名字", None, None));
        assert!(open_args("名字 --agent").is_err(), "an option without its value: nothing is opened");
        assert!(open_args("名字 --model --agent cc3").is_err(), "an option is not taken as a value");
        assert!(open_args("名字 --agent -x").is_err());
        let s = |v: &str| Some(v.to_string());
        // the default model goes with the default agent only
        assert_eq!(open_pick(None, None, "a0", "m0"), (s("a0"), s("m0")));
        assert_eq!(open_pick(s("cc3"), None, "a0", "m0"), (s("cc3"), None), "another agent: no default model");
        assert_eq!(open_pick(s("a0"), None, "a0", "m0"), (s("a0"), s("m0")));
        assert_eq!(open_pick(s("cc3"), s("m1"), "a0", "m0"), (s("cc3"), s("m1")));
        assert_eq!(open_pick(None, None, "", ""), (None, None), "nothing set: as before");
        assert_eq!(open_pick(s("cc3"), None, "", "m0"), (s("cc3"), None));
    }
    #[test]
    fn relay_models() {
        let models = vec![json!({"id": "auto", "models": ["kimi/k3.1-pro"]}), json!({"id": "inkling/inkling-2-mini"}),
                          json!({"id": "kimi/kimi-for-coding", "context_length": 1048576}), json!({"id": "plain"})];
        assert!(agents::relay_model_in(&models, "inkling/inkling-2-mini") && agents::relay_model_in(&models, "deepseek/x") && agents::relay_model_in(&models, "plain"));
        assert!(!agents::relay_model_in(&models, "auto") && !agents::relay_model_in(&models, "opus") && !agents::relay_model_in(&models, "claude-opus-5-5")
                && !agents::relay_model_in(&models, "default") && !agents::relay_model_in(&models, ""));
        // only the relay's address and key: nothing per model
        assert_eq!(agents::relay_env("https://r", "k"), vec![("ANTHROPIC_BASE_URL".to_string(), "https://r".to_string()), ("ANTHROPIC_AUTH_TOKEN".to_string(), "k".to_string())]);
    }
    #[test]
    fn same_program_switch() {
        assert!(agents::same_program("agy --model gemini-4-neon-high", "agy"));
        assert!(agents::same_program("cx1 -c service_tier=fast", "cx1"));
        assert!(!agents::same_program("cx1", "cx2") && !agents::same_program("cc1", "cc2") && !agents::same_program("", "agy"));
        assert_eq!(agents::cmd_model("agy --model claude-opus-5-5-high"), Some("claude-opus-5-5-high".into()));
        assert_eq!(agents::cmd_model("pi --model=relay/auto"), Some("relay/auto".into()));
        assert_eq!(agents::cmd_model("agy"), None);
        assert_eq!(agents::cmd_tier("cx1 -c service_tier=fast"), Some("fast".into()));
        assert_eq!(agents::cmd_tier("cx1 -c model=x"), None);
    }
    #[test]
    fn schedule_times() {
        let l = schedules(" 07:30|整理|整理 inbox || bad || 25:00|x|y || 8:05|主协调|a|b ");
        assert_eq!(l, vec![(450, "整理".into(), "整理 inbox".into()), (485, "主协调".into(), "a|b".into())]);
        let none = json!({});
        assert!(due(&l, 449, 10, &none).is_empty());
        assert_eq!(due(&l, 450, 10, &none).len(), 1);
        assert_eq!(due(&l, 450 + SCHEDULE_LATE, 10, &none).len(), 2);
        assert!(due(&l, 450 + SCHEDULE_LATE + 1, 10, &none).iter().all(|d| d.1 == "主协调"));
        // once a day
        let fired = json!({"450|整理|整理 inbox": 10});
        assert!(due(&l, 460, 10, &fired).is_empty());
        assert_eq!(due(&l, 460, 11, &fired).len(), 1);
    }

    #[test]
    fn parsing() {
        assert_eq!(strip_bot_mention("/model@exterior_bot 3"), "/model 3");
        assert_eq!(strip_bot_mention("/stop@x"), "/stop");
        assert_eq!(strip_bot_mention("邮件 a@b.c"), "邮件 a@b.c");
        assert_eq!(relay_split("测试 → 你好"), Some(("测试", "你好")));
        assert_eq!(relay_split("没有分隔符"), None);
        assert_eq!(agents::builtin(Kind::Pi, "thinking"), Some("thinking"));
        assert_eq!(agents::builtin(Kind::Codex, "review"), Some("review"));
        assert_eq!(agents::builtin(Kind::Claude, "model"), None);
        assert_eq!(agents::builtin(Kind::Codex, "thinking"), None);
        assert_eq!(menu_name("design-sync"), "design_sync");
        assert_eq!(menu_name("skill:Foo.Bar"), "skill_foo_bar");
        assert_eq!(agents::review_target("")["type"], "uncommittedChanges");
        assert_eq!(agents::review_target("abc1234")["type"], "commit");
        assert_eq!(agents::review_target("main")["branch"], "main");
        assert_eq!(text::status::from_legacy("运行中"), Some(text::status::RUNNING));
        assert_eq!(text::status::label("stopped"), "进程已关闭");
    }
}

#[cfg(test)]
mod text_tests {
    #[test]
    fn claude_model_answer() {
        let a = "Current model: `Opus 5.5`\nUsage: /model <name>. Available: sonnet, opus, haiku, fable, best, sonnet[1m], opus[1m], fable[1m], opusplan, default, or a full model ID.";
        assert_eq!(crate::text::claude_model_usage(a).unwrap(), vec!["sonnet", "opus", "haiku", "fable", "best", "sonnet[1m]", "opus[1m]", "fable[1m]", "opusplan", "default"]);
        assert_eq!(crate::text::claude_model_usage("Set model to opus"), None);
    }
    #[test]
    fn status() {
        assert_eq!(crate::text::window(Some(300)), "5 小时");
        assert_eq!(crate::text::window(Some(10080)), "7 天");
    }
}

#[cfg(test)]
mod more_tests {
    #[test]
    fn helpers() {
        assert_eq!(crate::brief::base64(b"hello"), "aGVsbG8=");
        assert_eq!(crate::brief::base64(b"ab"), "YWI=");
        assert_eq!(crate::brief::base64(b"abc"), "YWJj");
        let b = super::choice_buttons("tgbot:1", "resume", vec![("a".into(), "x".repeat(80)), ("b".into(), "short".into())], 1);
        assert_eq!(b[0][0]["data"], "/resume 1");
        assert_eq!(b[1][0]["data"], "/resume short");
        assert_eq!(super::chosen("tgbot:1", "resume", "1").as_deref(), Some("x".repeat(80).as_str()));
        assert!(crate::text::show(&serde_json::json!({"a": 1, "b": {"c": "d"}, "_x": 2})).contains("  c：d"));
        // what an agent answers is shown as it is; nothing at all is said to be nothing
        let a = super::agent_said(crate::agents::Kind::Pi, "compact", &serde_json::json!({"summary": "s", "tokensBefore": 5}));
        assert!(a.raw && a.text.contains("summary：s") && a.text.starts_with("```"));
        let a = super::agent_said(crate::agents::Kind::Codex, "compact", &serde_json::json!({}));
        assert!(!a.raw && a.text.contains("Codex 执行了 /compact"));
    }

    #[test]
    fn files_in_answers() {
        use crate::text::{pieces, Piece};
        let file = |a: &str, p: &str| Piece::File { alt: a.into(), path: p.into() };
        assert_eq!(pieces("没有图"), vec![Piece::Text("没有图".into())]);
        assert_eq!(pieces("看图：\n![结果](/tmp/a b.png)\n说明"), vec![Piece::Text("看图：".into()), file("结果", "/tmp/a b.png"), Piece::Text("说明".into())]);
        assert_eq!(pieces("![x](<files/a (1).png>)"), vec![file("x", "files/a (1).png")]);
        // web images, code and inline code are left alone
        let keep = ["![x](https://a.com/b.png)", "```\n![x](/a.png)\n```", "`![x](/a.png)`", "````\n```\n![x](/a.png)\n```\n````"];
        for k in keep { assert_eq!(pieces(k), vec![Piece::Text(k.into())], "{k}"); }
        // a step's folded content is in a fence: never sent as a file
        let step = crate::text::step("🔧 Read", "![x](/a.png)").join("");
        assert_eq!(pieces(&step), vec![Piece::Text(step.clone())]);
    }
}

#[cfg(test)]
mod lane_tests {
    use super::*;

    #[test]
    fn a_failing_send_does_not_stop_its_topic() {
        let mut lanes = Lanes::default();
        let seen = Arc::new(Mutex::new(Vec::new()));
        lanes.push("tgbot:panic", || panic!("boom"));
        let s = seen.clone();
        lanes.push("tgbot:panic", move || s.lock().unwrap().push(2));
        let t = Instant::now();
        while handed("tgbot:panic") > 0 && t.elapsed() < Duration::from_secs(5) { std::thread::sleep(Duration::from_millis(20)); }
        assert_eq!(*seen.lock().unwrap(), vec![2]);
        assert!(!owes("tgbot:panic"));
    }

    type Got = Arc<Mutex<Vec<(String, String)>>>;

    /// A fake brief that answers each request on its own thread; uploading the topic "tgbot:slow"'s file takes 3 s.
    /// It records what arrived (chat, text or file), in the order it was answered. Returns its port.
    fn fake_brief(got: &Got) -> u16 {
        let srv = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = srv.server_addr().to_ip().unwrap().port();
        let g = got.clone();
        std::thread::spawn(move || for mut r in srv.incoming_requests() {
            let g = g.clone();
            std::thread::spawn(move || {
                let mut b = String::new();
                let _ = std::io::Read::read_to_string(r.as_reader(), &mut b);
                let v: Value = serde_json::from_str(&b).unwrap_or(Value::Null);
                let what = v["name"].as_str().map(|n| format!("file {n}")).or(v["text"].as_str().map(String::from)).unwrap_or_default();
                let what = if r.url() == "/api/edit" { format!("edit {what}") } else { what };
                if r.url() == "/api/send_file" && v["chat"] == "tgbot:slow" { std::thread::sleep(Duration::from_secs(3)); }
                g.lock().unwrap().push((v["chat"].as_str().unwrap_or("").to_string(), what));
                let _ = r.respond(tiny_http::Response::from_string(r#"{"id":1}"#));
            });
        });
        port
    }

    #[test]
    fn open_writes_note() {
        let dir = test_dir();
        let (sessions, _tx) = topics(&dir, &[("tgbot:9101", false)]);
        assert!(name_taken(&sessions.lock().unwrap(), "tgbot:9101"), "a name in use: not opened again");
        assert!(!name_taken(&sessions.lock().unwrap(), "新名字"));
        sessions.lock().unwrap().get_mut("tgbot:9101").unwrap().deleted = true;
        assert!(!name_taken(&sessions.lock().unwrap(), "tgbot:9101"), "a deleted one does not count");
        // the timed refresh noted it first, with the first agent: the opened agent and model still win
        store::note_set("tgbot:9102", "agent", json!("first"));
        assert!(open_note("tgbot:9102", Some("a1"), Some("m1"), false));
        assert_eq!((store::note("tgbot:9102")["agent"].clone(), store::note("tgbot:9102")["model"].clone()), (json!("a1"), json!("m1")));
        // claude with a relay model: only for its first process, nothing kept in the note
        assert!(open_note("tgbot:9103", Some("c"), Some("relay/x"), true));
        assert!(store::note("tgbot:9103")["model"].is_null());
        assert_eq!(agents::take_temp_model("tgbot:9103").as_deref(), Some("relay/x"));
        // a topic with a session already: left alone
        store::note_set("tgbot:9104", "session", json!("s")); store::note_set("tgbot:9104", "agent", json!("old"));
        assert!(!open_note("tgbot:9104", Some("a1"), Some("m1"), false));
        assert_eq!(store::note("tgbot:9104")["agent"], json!("old"));
        assert!(store::note("tgbot:9104")["model"].is_null());
    }

    fn test_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("exterior-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("EXTERIOR_VAR", &dir);
        dir
    }

    fn of(got: &Got, chat: &str) -> Vec<String> { got.lock().unwrap().iter().filter(|(c, _)| c == chat).map(|(_, w)| w.clone()).collect() }
    fn wait(what: &dyn Fn() -> bool) { let t = Instant::now(); while !what() && t.elapsed() < Duration::from_secs(10) { std::thread::sleep(Duration::from_millis(20)); } }

    /// Sessions for these topics (turn running or not) and an output thread for them.
    fn topics(dir: &std::path::Path, ts: &[(&str, bool)]) -> (Sessions, Sender<Ev>) {
        let sessions: Sessions = Arc::new(Mutex::new(HashMap::new()));
        for (t, pending) in ts {
            sessions.lock().unwrap().insert(t.to_string(), Session { tid: t.to_string(), name: t.to_string(), dev: "here".into(), dir: dir.display().to_string(),
                agent: None, gen: 1, pending: *pending, deleted: false, active: Instant::now(), user: false, hold: false });
        }
        *LIVE.lock().unwrap() = Some(sessions.clone());
        let (tx, rx) = channel();
        { let (s, t) = (sessions.clone(), tx.clone()); std::thread::spawn(move || output(rx, s, Arc::new(Mutex::new(HashSet::new())), t)); }
        (sessions, tx)
    }

    #[test]
    fn reject_keeps_others_out() {
        let _g = store::TEST.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir();
        let got: Got = Arc::default();
        let port = fake_brief(&got);
        store::set_config(&json!({"brief": {"url": format!("http://127.0.0.1:{port}"), "key": crate::crypt::seal("k")},
            "params": {"tg_gap_ms": "0", "merge_s": "0", "pause_ms": "0"},
            "devices": [{"name": "here", "host": "local", "infra": dir.join("no-knowledge").display().to_string()}]}));
        store::set_state("reject", json!({}));
        let (sessions, tx) = topics(&dir, &[("tgbot:rj1", false), ("tgbot:rj2", false), ("tgbot:rj3", false), ("tgbot:rj4", false)]);
        for (t, n) in [("tgbot:rj1", "专注 话题"), ("tgbot:rj2", "其他"), ("tgbot:rj3", "放行 话题"), ("tgbot:rj4", "接手")] { sessions.lock().unwrap().get_mut(t).unwrap().name = n.into(); }
        // its turn is held: whatever reaches it waits in the queue, where it can be seen
        sessions.lock().unwrap().get_mut("tgbot:rj1").unwrap().hold = true;
        let own: Own = Arc::default();
        *CORE.lock().unwrap() = Some((own.clone(), tx.clone()));
        queue_set("tgbot:rj1", &[]);
        // always one named topic; never several or all at once
        assert_eq!(reject_cmd("tgbot:rj1", "status", "", false).unwrap_err(), text::REJECT_NO_TARGET);
        assert!(reject_cmd("tgbot:rj1", "status", "专注 话题", false).unwrap().contains("没有开启"));
        // (--new-guy naming a topic that does not exist is not refused since 0.9.62: that topic is opened at once)
        for (w, r) in [("on", "--all"), ("on", "*"), ("on", "all"), ("off", "* --approved-by-user"), ("on", "没这个话题"), ("on", "专注 话题 --allow 没这个"),
                       ("allow", "专注 话题"), ("clear", "")] {
            assert!(reject_cmd("tgbot:rj1", w, r, false).is_err(), "{w} {r}");
        }
        assert!(store::state("reject").as_object().is_none_or(|o| o.is_empty()));
        assert!(reject_cmd("tgbot:rj1", "on", "专注 话题 --lock", false).unwrap_err().contains("只能由 Yao"));
        // on, from another topic, with an allow list and no owner
        let st = reject_cmd("tgbot:rj4", "on", "专注 话题 --allow 放行 话题", false).unwrap();
        assert!(st.contains("拒收中") && st.contains("白名单：放行 话题") && st.contains("新负责人：无"), "{st}");
        // not on the list: Yao's words exactly, nothing handed over; the sender goes on
        assert_eq!(relay("tgbot:rj2", "专注 话题", "打扰一下").unwrap_err(), "对方Agent处于专注模式，拒绝接收消息，请自行决策");
        assert!(relay("tgbot:rj2", "专注 话题", "看图 ![x](/nonexistent.png)").is_err(), "with a file mark too");
        assert!(sessions.lock().unwrap().get("tgbot:rj2").is_some_and(|s| !s.deleted && !s.hold && s.agent.is_none()), "the sender is not paused");
        // on the list: it goes
        assert_eq!(relay("tgbot:rj3", "专注 话题", "急事").as_deref(), Ok(text::relayed("专注 话题").as_str()));
        wait(&|| queue_get("tgbot:rj1").len() == 1);
        // other topics are not affected
        assert!(relay("tgbot:rj2", "接手", "找别人").is_ok());
        // a new owner; the allow list stays
        reject_cmd("tgbot:rj1", "on", "专注 话题 --new-guy 接手", false).unwrap();
        assert_eq!(relay("tgbot:rj2", "专注 话题", "再问").unwrap_err(), "对方Agent处于专注模式，拒绝接收消息，请自行决策；请联系新负责人「接手」");
        assert!(relay("tgbot:rj3", "专注 话题", "还能发").is_ok());
        // allow / unallow one topic (names with spaces on both sides)
        assert!(reject_cmd("tgbot:rj1", "allow", "专注 话题 其他", false).unwrap().contains("放行 话题、其他"));
        assert!(relay("tgbot:rj2", "专注 话题", "放行了").is_ok());
        reject_cmd("tgbot:rj1", "unallow", "专注 话题 其他", false).unwrap();
        assert!(relay("tgbot:rj2", "专注 话题", "又被拒").is_err());
        wait(&|| queue_get("tgbot:rj1").len() == 3);
        assert!(!of(&got, "tgbot:rj1").iter().any(|m| ["打扰", "再问", "又被拒"].iter().any(|x| m.contains(x))), "nothing refused in the topic");
        // the user's message always goes in
        handle(&sessions, &own, &tx, "tgbot:rj1", "你好", Src::User);
        assert_eq!(queue_get("tgbot:rj1")[0], ("你好".to_string(), true));
        // a schedule: not handed over
        let local = store::now() as i64 + crate::web::offset();
        let at = format!("{:02}:{:02}", local % 86400 / 3600, local % 3600 / 60);
        let mut c = store::config(); c["params"]["schedules"] = json!(format!("{at}|专注 话题|早报")); store::set_config(&c);
        store::set_state("schedules", json!({}));
        scheduled(&sessions, &own, &tx);
        assert!(!of(&got, "tgbot:rj1").iter().any(|m| m.contains("早报")));
        assert_eq!(queue_get("tgbot:rj1").len(), 4, "not queued either");
        let st = reject_cmd("tgbot:rj2", "status", "专注 话题", false).unwrap();
        assert!(st.contains("已拦截：5 条") && st.contains("新负责人：「接手」"), "{st}");
        // kept in state.json: a restart keeps it
        assert_eq!(store::load(&store::path("state.json"))["reject"]["tgbot:rj1"]["owner"], json!("接手"));
        // turning it off: an agent needs the user's approval
        assert_eq!(reject_cmd("tgbot:rj1", "off", "专注 话题", false).unwrap_err(), text::REJECT_NEEDS_APPROVAL);
        assert!(reject_cmd("tgbot:rj1", "off", "专注 话题 --approved-by-user", false).unwrap().contains("已关闭拒收"));
        assert!(reject_cmd("tgbot:rj1", "off", "专注 话题 --approved-by-user", false).is_err(), "not on");
        assert!(relay("tgbot:rj2", "专注 话题", "现在可以了").is_ok());
        // the user, in Telegram (the topic itself when not named), locks it: no agent changes or ends it, he can
        handle(&sessions, &own, &tx, "tgbot:rj1", "/exterior_reject on --lock", Src::User);
        assert_eq!(reject::get("tgbot:rj1").unwrap()["lock"], json!(true));
        wait(&|| of(&got, "tgbot:rj1").iter().any(|m| m.contains("Yao 已锁定")));
        for (w, r) in [("off", "专注 话题 --approved-by-user"), ("allow", "专注 话题 其他"), ("on", "专注 话题 --new-guy 接手")] {
            assert!(reject_cmd("tgbot:rj1", w, r, false).unwrap_err().contains("锁定"), "{w} {r}");
        }
        handle(&sessions, &own, &tx, "tgbot:rj1", "/exterior_reject off", Src::User);
        assert!(reject::get("tgbot:rj1").is_none());
        let mut c = store::config(); c["params"]["schedules"] = Value::Null; store::set_config(&c);
        *CORE.lock().unwrap() = None;
    }

    #[test]
    fn own_messages_are_not_relays() {
        let _g = store::TEST.lock().unwrap_or_else(|e| e.into_inner());
        test_dir();
        let names = ["exterior 开发", "全局", "T1"];
        // the folded note a new claude session starts with is exterior's own, though it has " → " in it
        assert_eq!(relayed_from("ℹ️ exterior → claude（启动时设置 effort auto…）\n/effort auto", "T1", &names), None);
        assert_eq!(relayed_from("exterior → claude", "T1", &names), None);
        // another topic's message
        assert_eq!(relayed_from("exterior 开发 → 任务：修复", "T1", &names), Some("exterior 开发"));
        assert_eq!(relayed_from("全局 → a → b", "T1", &names), Some("全局"));
        // the topic itself, or no mark at all
        assert_eq!(relayed_from("T1 → 自己", "T1", &names), None);
        assert_eq!(relayed_from("没有分隔符", "T1", &names), None);
    }

    #[test]
    fn file_that_may_have_gone_out_is_not_sent_again() {
        let unsure = json!({"error": "no_answer", "maybe_sent": true});
        assert!(maybe_sent("/api/send_file", 0, &unsure));
        assert!(maybe_sent("/api/send_file", 504, &Value::Null));
        // brief was never reached, or refused it: sending again is safe
        assert!(!maybe_sent("/api/send_file", 0, &json!({"error": "no_answer", "maybe_sent": false})));
        assert!(!maybe_sent("/api/send_file", 502, &Value::Null));
        // a text is sent again as before
        assert!(!maybe_sent("/api/send", 0, &unsure));
    }

    #[test]
    fn own_message_back_before_its_send_returns() {
        let own: Own = Arc::default();
        // brief hands exterior's message back while the send that put it there is still waiting for its answer
        let s = Sending::new("tgbot:own");
        let o = own.clone();
        let h = std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(300)); o.lock().unwrap().insert(42); drop(s); });
        assert!(mine(&own, "tgbot:own", 42));
        h.join().unwrap();
        assert!(SENDING.lock().unwrap().as_ref().is_none_or(|m| !m.contains_key("tgbot:own")));
        // nothing under way: decided at once
        let t = Instant::now();
        assert!(!mine(&own, "tgbot:own", 43));
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    fn done(tid: &str, t: &str) -> Ev { Ev::Done { tid: tid.into(), gen: 1, text: Some(t.into()), stopped: false, error: None } }

    #[test]
    fn slow_topic_does_not_hold_up_others() {
        let _g = store::TEST.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir();
        std::fs::write(dir.join("pic.png"), b"png").unwrap();
        let got: Got = Arc::default();
        let port = fake_brief(&got);
        store::set_config(&json!({"brief": {"url": format!("http://127.0.0.1:{port}"), "key": crate::crypt::seal("k")},
            "params": {"tg_gap_ms": "0", "merge_s": "0", "pause_ms": "0"},
            "devices": [{"name": "here", "host": "local", "infra": dir.join("no-knowledge").display().to_string()}]}));
        let (sessions, tx) = topics(&dir, &[("tgbot:slow", true), ("tgbot:fast", true)]);
        tx.send(done("tgbot:slow", "a1\n\n![图](pic.png)\n\na2")).unwrap();
        tx.send(done("tgbot:fast", "b1")).unwrap();
        let of = |chat: &str| of(&got, chat);
        // the fast topic is answered while the slow one's file is still uploading
        wait(&|| !of("tgbot:fast").is_empty());
        assert_eq!(of("tgbot:fast"), vec!["b1"]);
        assert_eq!(of("tgbot:slow"), vec!["a1"]);
        // its turn is over, but what it still has to send keeps it running (a deploy waits for it)
        assert!(!sessions.lock().unwrap()["tgbot:slow"].pending);
        assert_eq!(running("tgbot:slow"), Some((false, true)));
        // within a topic the order stays: the text after the file waits for the file
        wait(&|| of("tgbot:slow").len() == 3);
        assert_eq!(of("tgbot:slow"), vec!["a1", "file pic.png", "a2"]);
        wait(&|| running("tgbot:slow") == Some((false, false)));
        assert_eq!(running("tgbot:slow"), Some((false, false)));
        assert_eq!(running("tgbot:fast"), Some((false, false)));
    }

    #[test]
    fn commands_list() {
        let _g = store::TEST.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = test_dir();
        let list: Vec<Value> = (0..45).map(|i| json!([format!("c{i}"), format!("does {i}")])).collect();
        store::set_state("commands", json!({"agy": list}));
        let (t, b) = commands_page(Kind::Agy, "agy-claude", 1);
        assert!(t.contains("共 45 条") && t.contains("1/3") && t.contains("/c0 — does 0") && !t.contains("/c20 "), "{t}");
        let rows = b["inline_keyboard"].as_array().or(b.as_array()).cloned().unwrap_or_default();
        let flat: Vec<String> = rows.iter().flat_map(|r| r.as_array().cloned().unwrap_or_default()).map(|x| x.to_string()).collect();
        assert!(flat.iter().any(|x| x.contains("/c19")) && flat.iter().any(|x| x.contains("/commands 2")) && !flat.iter().any(|x| x.contains("上一页")), "{flat:?}");
        let (t, b) = commands_page(Kind::Agy, "agy-claude", 9);
        assert!(t.contains("3/3") && t.contains("/c44") && b.to_string().contains("/commands 2"), "{t}");
    }

    #[test]
    fn finished_topic_goes_first() {
        let _g = store::TEST.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = test_dir();
        let got: Got = Arc::default();
        let port = fake_brief(&got);
        store::set_config(&json!({"brief": {"url": format!("http://127.0.0.1:{port}"), "key": crate::crypt::seal("k")}, "params": {"tg_gap_ms": "300"}}));
        let sessions: Sessions = Arc::new(Mutex::new(HashMap::new()));
        let own: Own = Arc::default();
        let mut lanes = Lanes::default();
        let push = |lanes: &mut Lanes, chat: &'static str, t: String| { let (o, s) = (own.clone(), sessions.clone()); lanes.push(chat, move || { send(&o, &s, chat, &t); }); };
        // a running topic has a lot to say; another one, also running, has two steps queued behind it
        for i in 1..=6 { push(&mut lanes, "tgbot:busy", format!("b{i}")); }
        std::thread::sleep(Duration::from_millis(50));
        push(&mut lanes, "tgbot:ans", "a1".into());
        push(&mut lanes, "tgbot:ans", "a2".into());
        // then its turn ends: its answer is pushed and all it has goes before the busy topic's steps
        std::thread::sleep(Duration::from_millis(50));
        push(&mut lanes, "tgbot:ans", "a3".into());
        hurry("tgbot:ans");
        wait(&|| got.lock().unwrap().len() == 9);
        let order: Vec<String> = got.lock().unwrap().iter().map(|(_, w)| w.clone()).collect();
        let at = |w: &str| order.iter().position(|x| x == w).unwrap();
        // nothing lost, each topic in its own order
        assert_eq!(of(&got, "tgbot:busy"), (1..=6).map(|i| format!("b{i}")).collect::<Vec<_>>(), "{order:?}");
        assert_eq!(of(&got, "tgbot:ans"), vec!["a1", "a2", "a3"], "{order:?}");
        // the finished topic's three overtook most of the queue, but the busy topic still got a slot in between
        assert!(at("a3") < at("b5"), "{order:?}");
        assert!(at("b2") < at("b6"), "{order:?}");
        // what the topic says next (a new turn) is not urgent any more
        push(&mut lanes, "tgbot:ans", "a4".into());
        assert!(!owed(|o| o.urgent["tgbot:ans"] >= o.pushed["tgbot:ans"]));
        wait(&|| handed("tgbot:ans") == 0);
    }

    #[test]
    fn network_errors_carry_on_in_one_status_message() {
        let _g = store::TEST.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir();
        let got: Got = Arc::default();
        let port = fake_brief(&got);
        store::set_config(&json!({"brief": {"url": format!("http://127.0.0.1:{port}"), "key": crate::crypt::seal("k")},
            "params": {"tg_gap_ms": "0", "merge_s": "0", "pause_ms": "0"},
            "devices": [{"name": "here", "host": "local", "infra": dir.join("no-knowledge").display().to_string()}]}));
        let (_sessions, tx) = topics(&dir, &[("tgbot:net", true)]);
        let e = "API Error: Connection dropped (ECONNRESET). Check those or switch networks, then try again.";
        tx.send(Ev::Retry { tid: "tgbot:net".into(), gen: 1, text: "接口请求失败，正在进行第 1/10 次重试".into() }).unwrap();
        tx.send(Ev::Retry { tid: "tgbot:net".into(), gen: 1, text: "接口请求失败，正在进行第 2/10 次重试".into() }).unwrap();
        tx.send(Ev::Text { tid: "tgbot:net".into(), gen: 1, delta: e.into() }).unwrap();
        tx.send(Ev::Done { tid: "tgbot:net".into(), gen: 1, text: None, stopped: false, error: Some(e.into()) }).unwrap();
        wait(&|| store::note("tgbot:net")["net_retry"] == json!(1));
        // the user steps in before the second: no more automatic retries
        store::note_set("tgbot:net", "net_retry", Value::Null);
        wait(&|| handed("tgbot:net") == 0);
        let net = of(&got, "tgbot:net");
        // one status message (the later notices edit it), and the error is not repeated as text
        assert_eq!(net.iter().filter(|m| !m.starts_with("edit ")).count(), 1, "{net:?}");
        assert!(!net.iter().any(|m| m.contains("API Error") && !m.contains("自动续")), "{net:?}");
        assert!(store::note("tgbot:net")["status_msg"].is_u64());
        let k = of(&got, "tgbot:net").len();
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(of(&got, "tgbot:net").len(), k);
    }

    #[test]
    fn a_retried_turn_that_ends_well_does_not_stop_the_output() {
        let _g = store::TEST.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir();
        let got: Got = Arc::default();
        let port = fake_brief(&got);
        store::set_config(&json!({"brief": {"url": format!("http://127.0.0.1:{port}"), "key": crate::crypt::seal("k")},
            "params": {"tg_gap_ms": "0", "merge_s": "0", "pause_ms": "0"},
            "devices": [{"name": "here", "host": "local", "infra": dir.join("no-knowledge").display().to_string()}]}));
        let (_sessions, tx) = topics(&dir, &[("tgbot:ok", true), ("tgbot:other", true)]);
        tx.send(Ev::Retry { tid: "tgbot:ok".into(), gen: 1, text: "接口请求失败，正在进行第 1/2 次重试".into() }).unwrap();
        tx.send(done("tgbot:ok", "好了")).unwrap();
        tx.send(Ev::Note { tid: "tgbot:other".into(), gen: 1, text: "别的话题".into() }).unwrap();
        wait(&|| !of(&got, "tgbot:other").is_empty());
        assert!(!of(&got, "tgbot:other").is_empty());
        wait(&|| handed("tgbot:ok") == 0 && of(&got, "tgbot:ok").iter().any(|m| m == "好了"));
        assert!(of(&got, "tgbot:ok").iter().any(|m| m == "好了"), "{:?}", of(&got, "tgbot:ok"));
        assert!(store::note("tgbot:ok")["status_msg"].is_null());
    }

    #[test]
    fn account_names() {
        assert!(account_name(Kind::Claude, "cc5") && account_name(Kind::Agy, "agy2"));
        for n in ["claude", "cc0", "cc", "agy0", "cx1", "cc5x"] { assert!(!account_name(Kind::Claude, n) && !account_name(Kind::Agy, n), "{n}"); }
    }

    #[test]
    fn agy_conversation_copied_between_accounts() {
        let base = std::env::temp_dir().join(format!("exterior-agy-copy-{}", std::process::id()));
        let a = base.join("agy1/conversations"); std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(base.join("agy1/brain/c1")).unwrap();
        std::fs::write(a.join("c1.db"), "x").unwrap(); std::fs::write(a.join("c1.db-wal"), "y").unwrap();
        std::fs::write(base.join("agy1/brain/c1/note"), "z").unwrap();
        let pat = format!("{}/{{name}}", base.display());
        let run = |id: &str| std::process::Command::new("sh").arg("-c").arg(agy_copy_script(&pat, "agy1", "agy2", id)).output().unwrap();
        assert!(run("c1").status.success());
        for f in ["agy2/conversations/c1.db", "agy2/conversations/c1.db-wal", "agy2/brain/c1/note"] { assert!(base.join(f).is_file(), "{f}"); }
        let o = run("c2");
        assert!(!o.status.success() && String::from_utf8_lossy(&o.stdout).contains("no record of c2"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn queue_and_fallback() {
        let _g = store::TEST.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir();
        store::set_config(&json!({"devices": [{"name": "here", "host": "local", "agents": [
            {"name": "cc1", "kind": "claude", "command": "cc1", "fallback": "cc2,cc3,cc4,cc5,cx0"},
            {"name": "cc2", "kind": "claude", "command": "cc2"}, {"name": "cc3", "kind": "claude", "command": "cc3"},
            {"name": "cc4", "kind": "claude", "command": "cc4"}, {"name": "cc5", "kind": "claude", "command": "cc5"},
            {"name": "cx0", "kind": "codex", "command": "cx0"}]}]}));
        let _ = dir;
        // the queue: the user's before the others, each in order of arrival
        queue_set("tgbot:q", &[]);
        queue_add("tgbot:q", "b1", false); queue_add("tgbot:q", "u1", true); queue_add("tgbot:q", "b2", false); queue_add("tgbot:q", "u2", true);
        let order: Vec<String> = std::iter::from_fn(|| queue_pop("tgbot:q").map(|e| e.0)).collect();
        assert_eq!(order, vec!["u1", "u2", "b1", "b2"]);
        assert!(store::note("tgbot:q")["queue"].is_null());
        // the fallback: disabled, full and tried ones are skipped; under 80 % of 5h with the earliest 7d reset wins
        let dev = store::device("here").unwrap();
        let now = 1_000_000;
        let list: Vec<String> = ["cc2", "cc3", "cc4", "cc5", "cx0"].iter().map(|x| x.to_string()).collect();
        let mut u = HashMap::new();
        u.insert("cc2".to_string(), (0, 0, "disabled".to_string(), 0, 0));
        u.insert("cc3".to_string(), (90, 10, "ok".to_string(), now + 100, now + 500));
        u.insert("cc4".to_string(), (10, 50, "ok".to_string(), now + 100, now + 900));
        u.insert("cc5".to_string(), (10, 60, "ok".to_string(), now + 100, now + 800));
        let none = json!({});
        assert_eq!(pick_fallback(&dev, &list, &["cc1".into()], &u, &none, now), Ok("cc5".into()));
        // cc5 refused until a reset still to come (its own report): the next
        let q = json!({"cc5": {"windows": [{"name": "7d", "status": "rejected", "resets": now + 300}]}});
        assert_eq!(pick_fallback(&dev, &list, &["cc1".into()], &u, &q, now), Ok("cc4".into()));
        // a refusal whose reset has passed does not count
        let old = json!({"cc5": {"windows": [{"name": "7d", "status": "rejected", "resets": now - 1}]}});
        assert_eq!(pick_fallback(&dev, &list, &["cc1".into()], &u, &old, now), Ok("cc5".into()));
        // claude accounts all tried: another kind of agent; and nothing left: the earliest reset
        let tried: Vec<String> = ["cc1", "cc3", "cc4", "cc5"].iter().map(|x| x.to_string()).collect();
        assert_eq!(pick_fallback(&dev, &list, &tried, &u, &none, now), Ok("cx0".into()));
        u.insert("cc4".to_string(), (100, 50, "ok".to_string(), now + 100, now + 900));
        let tried: Vec<String> = ["cc1", "cc3", "cc5", "cx0"].iter().map(|x| x.to_string()).collect();
        assert_eq!(pick_fallback(&dev, &list, &tried, &u, &none, now), Err(Some(now + 100)));
        // the priorities
        assert_eq!((prio(true, "答"), prio(true, "<details>x"), prio(false, "答"), prio(false, "<details>x")), (0, 1, 1, 2));
    }

    #[test]
    fn relay_copies_hold_nothing_back() {
        let _g = store::TEST.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir();
        let got: Got = Arc::default();
        let port = fake_brief(&got);
        store::set_config(&json!({"brief": {"url": format!("http://127.0.0.1:{port}"), "key": crate::crypt::seal("k")},
            "params": {"tg_gap_ms": "300", "merge_s": "0", "pause_ms": "0"},
            "devices": [{"name": "here", "host": "local", "infra": dir.join("no-knowledge").display().to_string()}]}));
        let (sessions, tx) = topics(&dir, &[("tgbot:hub2", false)]);
        let own: Own = Arc::default();
        // copies waiting in line do not count as the topic having something to send: its answer is not held back
        for i in 0..5 { queue_copy(&sessions, &own, "tgbot:hub2", &format!("Sub → 留痕 {i}")); }
        assert_eq!(handed("tgbot:hub2"), 0);
        assert!(COPIES_LEFT.load(std::sync::atomic::Ordering::SeqCst) > 0);
        tx.send(done("tgbot:hub2", "回 Yao")).unwrap();
        wait(&|| of(&got, "tgbot:hub2").iter().any(|m| m == "回 Yao"));
        let hub = of(&got, "tgbot:hub2");
        let at = hub.iter().position(|m| m == "回 Yao").unwrap();
        assert!(at < 5, "{hub:?}");
        wait(&|| COPIES_LEFT.load(std::sync::atomic::Ordering::SeqCst) == 0);
        // a copy that comes back is known, once
        assert!(copy_seen("tgbot:hub2", "Sub → 留痕 4"));
        assert!(!copy_seen("tgbot:hub2", "Sub → 留痕 4"));
        assert!(!copy_seen("tgbot:other", "Sub → 留痕 3"));
    }

    #[test]
    fn the_queue_goes_on_when_the_agent_exits_or_is_released() {
        let _g = store::TEST.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir();
        let got: Got = Arc::default();
        let port = fake_brief(&got);
        store::set_config(&json!({"brief": {"url": format!("http://127.0.0.1:{port}"), "key": crate::crypt::seal("k")},
            "params": {"tg_gap_ms": "0", "merge_s": "0", "pause_ms": "0"},
            "devices": [{"name": "here", "host": "local", "infra": dir.join("no-knowledge").display().to_string()}]}));
        let (sessions, tx) = topics(&dir, &[("tgbot:ex", true), ("tgbot:hold", false)]);
        // a background turn the user cut short exits without its Done: what waits is not stuck
        store::note_set("tgbot:ex", "turn_msg", Value::Null);
        queue_set("tgbot:ex", &[("Yao 的话".into(), true), ("后台续".into(), false)]);
        tx.send(Ev::Exited { tid: "tgbot:ex".into(), gen: 1, why: "killed".into() }).unwrap();
        wait(&|| queue_get("tgbot:ex").len() < 2);
        assert_eq!(queue_get("tgbot:ex").first().map(|e| e.0.clone()), Some("后台续".into()));
        // a held topic (moving to another account) keeps its queue until it is released
        let own: Own = Arc::default();
        queue_set("tgbot:hold", &[("等着".into(), false)]);
        set_hold(&sessions, "tgbot:hold", true);
        dispatch_next(&sessions, &own, &tx, "tgbot:hold");
        assert_eq!(queue_get("tgbot:hold").len(), 1);
        release(&sessions, &own, &tx, "tgbot:hold");
        wait(&|| queue_get("tgbot:hold").is_empty());
        assert!(queue_get("tgbot:hold").is_empty());
    }

    #[test]
    fn running_topic_merges_longer_while_busy() {
        let _g = store::TEST.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir();
        let got: Got = Arc::default();
        let port = fake_brief(&got);
        store::set_config(&json!({"brief": {"url": format!("http://127.0.0.1:{port}"), "key": crate::crypt::seal("k")},
            "params": {"tg_gap_ms": "0", "merge_s": "0", "pause_ms": "0", "busy_merge_s": "60"},
            "devices": [{"name": "here", "host": "local", "infra": dir.join("no-knowledge").display().to_string()}]}));
        let (sessions, tx) = topics(&dir, &[("tgbot:run", true), ("tgbot:idle", false)]);
        let step = |tid: &str, b: &str| Ev::Step { tid: tid.into(), gen: 1, title: "t".into(), body: b.into() };
        brief::BUSY_TEST.store(true, std::sync::atomic::Ordering::SeqCst);
        tx.send(step("tgbot:run", "s1")).unwrap();
        tx.send(Ev::Note { tid: "tgbot:idle".into(), gen: 1, text: "n1".into() }).unwrap();
        // a topic whose turn is over still goes out after merge_s; the running one waits for busy_merge_s
        wait(&|| !of(&got, "tgbot:idle").is_empty());
        tx.send(step("tgbot:run", "s2")).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        assert!(of(&got, "tgbot:run").is_empty());
        assert_eq!(running("tgbot:run"), Some((false, true)));
        // its turn ends: everything goes out at once: the steps as one message, the answer as its own
        tx.send(Ev::Text { tid: "tgbot:run".into(), gen: 1, delta: "ans".into() }).unwrap();
        tx.send(done("tgbot:run", "ans")).unwrap();
        wait(&|| of(&got, "tgbot:run").len() >= 2);
        let run = of(&got, "tgbot:run");
        assert_eq!(run.len(), 2, "{run:?}");
        assert!(run[0].contains("s1") && run[0].contains("s2") && run[1] == "ans", "{run:?}");
        // not busy: merge_s again
        brief::BUSY_TEST.store(false, std::sync::atomic::Ordering::SeqCst);
        sessions.lock().unwrap().get_mut("tgbot:run").unwrap().pending = true;
        tx.send(step("tgbot:run", "s3")).unwrap();
        wait(&|| of(&got, "tgbot:run").len() == 3);
        assert!(of(&got, "tgbot:run")[2].contains("s3"));
        wait(&|| running("tgbot:run") == Some((false, false)) || handed("tgbot:run") == 0);
    }

    #[test]
    fn a_topic_behind_sends_answers_first_merged() {
        let _g = store::TEST.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir();
        let got: Got = Arc::default();
        let port = fake_brief(&got);
        store::set_config(&json!({"brief": {"url": format!("http://127.0.0.1:{port}"), "key": crate::crypt::seal("k")},
            "params": {"tg_gap_ms": "700", "merge_s": "0", "pause_ms": "0", "busy_merge_s": "0"},
            "devices": [{"name": "here", "host": "local", "infra": dir.join("no-knowledge").display().to_string()}]}));
        let (_sessions, tx) = topics(&dir, &[("tgbot:hub", true)]);
        let step = |b: &str| Ev::Step { tid: "tgbot:hub".into(), gen: 1, title: "t".into(), body: b.into() };
        let text = |t: &str| Ev::Text { tid: "tgbot:hub".into(), gen: 1, delta: t.into() };
        // three short turns, one after another, faster than the queue lets their messages out
        for i in 1..=3 {
            tx.send(step(&format!("s{i}"))).unwrap();
            tx.send(text(&format!("ans{i}"))).unwrap();
            tx.send(done("tgbot:hub", &format!("ans{i}"))).unwrap();
            std::thread::sleep(Duration::from_millis(100));
        }
        wait(&|| of(&got, "tgbot:hub").len() >= 4);
        std::thread::sleep(Duration::from_millis(1000));
        let hub = of(&got, "tgbot:hub");
        // the first turn as it was; the two that piled up behind it: their answers together, then their steps
        assert_eq!(hub.len(), 4, "{hub:?}");
        assert!(hub[0].contains("s1") && hub[1] == "ans1", "{hub:?}");
        assert_eq!(hub[2], "ans2\n\nans3", "{hub:?}");
        assert!(hub[3].contains("s2") && hub[3].contains("s3"), "{hub:?}");
        wait(&|| handed("tgbot:hub") == 0 && !owes("tgbot:hub"));
    }
}

#[cfg(test)]
mod folder_tests {
    #[test]
    fn folder_names() {
        // as before for Linux and macOS devices; Windows names lose what Windows does not allow
        assert_eq!(super::safe("a/b:c?*<>|\"d.", false), "a_b_c?*<>|\"d");
        assert_eq!(super::safe("a/b:c?*<>|\"d. ", true), "a_b_c______d");
        assert_eq!(super::safe("..", true), crate::text::UNNAMED_TOPIC);
    }
}
