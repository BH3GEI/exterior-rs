//! Agents on a remote device run in tmux there, under a small hub (hub.py) that exterior talks to over one ssh session
//! per device: as many agents as the device can hold, whatever the ssh server's limits on connections and sessions
//! (LazyCat's terminal-core took some 34 connections and some 10 sessions on each; 12-01, 12-05). When the ssh session
//! drops the agents go on running; exterior connects again and picks up their output where it left off. A device
//! where the hub cannot run (no python3, no tmux, Windows) runs its agents directly over ssh as before.
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{ChildStdin, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const PY: &str = include_str!("hub.py");

struct Slot { out: Sender<Vec<u8>>, err: Sender<Vec<u8>>, off_out: u64, off_err: u64, unsent: Vec<String> }

struct Hub {
    dev: Value,
    /// the running hub's stdin; None while there is no connection
    conn: Mutex<Option<ChildStdin>>,
    slots: Mutex<HashMap<String, Slot>>,
    /// agents ended while there was no connection: ended on the device once there is one
    kills: Mutex<Vec<String>>,
    /// one connection attempt at a time
    connecting: Mutex<()>,
    /// the hub could not run on this device (no tmux…): not tried again until then
    unusable_until: Mutex<Option<Instant>>,
    reconnecting: std::sync::atomic::AtomicBool,
}

fn hubs() -> &'static Mutex<HashMap<String, Arc<Hub>>> { static H: OnceLock<Mutex<HashMap<String, Arc<Hub>>>> = OnceLock::new(); H.get_or_init(Default::default) }

fn key(dev: &Value) -> String { format!("{}@{}:{}", dev["user"].as_str().unwrap_or(""), dev["host"].as_str().unwrap_or(""), dev["port"].as_u64().unwrap_or(22)) }

fn hub_for(dev: &Value) -> Arc<Hub> {
    hubs().lock().unwrap().entry(key(dev)).or_insert_with(|| Arc::new(Hub {
        dev: dev.clone(), conn: Mutex::new(None), slots: Mutex::new(HashMap::new()), kills: Mutex::new(vec![]),
        connecting: Mutex::new(()), unusable_until: Mutex::new(None), reconnecting: std::sync::atomic::AtomicBool::new(false),
    })).clone()
}

/// Whether agents on this device go through the hub: a remote device (not this machine), the setting on, and the hub
/// not found unusable there in the last while.
pub fn wanted(dev: &Value) -> bool {
    if crate::host::is_local(dev) || crate::params::get("agent_tmux") != "1" { return false; }
    hub_for(dev).unusable_until.lock().unwrap().is_none_or(|t| Instant::now() >= t)
}

/// A stream fed by the hub's messages: reads end when the agent has ended (its sender is dropped).
pub struct Feed { rx: Receiver<Vec<u8>>, buf: Vec<u8>, pos: usize }

impl Read for Feed {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        while self.pos >= self.buf.len() {
            match self.rx.recv() { Ok(b) => { self.buf = b; self.pos = 0; } Err(_) => return Ok(0) }
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// The agent's stdin: each complete line goes to the hub (kept, and sent once connected again, while there is none).
pub struct Input { hub: Arc<Hub>, id: String, line: Vec<u8> }

impl Write for Input {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if !self.hub.slots.lock().unwrap().contains_key(&self.id) { return Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "agent ended")); }
        self.line.extend_from_slice(b);
        while let Some(k) = self.line.iter().position(|&c| c == b'\n') {
            let l: Vec<u8> = self.line.drain(..=k).collect();
            self.hub.input(&self.id, String::from_utf8_lossy(&l).into_owned());
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

/// An agent running under the hub.
pub struct Handle { hub: Arc<Hub>, id: String }

impl Handle {
    /// End the agent (and what it started) on the device; its output ends here at once.
    pub fn kill(&self) {
        self.hub.slots.lock().unwrap().remove(&self.id);
        if !self.hub.send(&json!({"op": "kill", "id": self.id})) { self.hub.kills.lock().unwrap().push(self.id.clone()); }
    }
}

impl Hub {
    fn send(&self, v: &Value) -> bool {
        let mut g = self.conn.lock().unwrap();
        let Some(w) = g.as_mut() else { return false };
        if writeln!(w, "{v}").and_then(|_| w.flush()).is_ok() { return true; }
        *g = None;
        false
    }

    fn input(&self, id: &str, line: String) {
        if self.send(&json!({"op": "in", "id": id, "data": line})) { return; }
        if let Some(s) = self.slots.lock().unwrap().get_mut(id) { s.unsent.push(line); }
    }

    /// Connected, or connect now (waiting for the hub to say it is ready).
    fn up(self: &Arc<Self>) -> Result<(), String> {
        if self.conn.lock().unwrap().is_some() { return Ok(()); }
        let _one = self.connecting.lock().unwrap();
        if self.conn.lock().unwrap().is_some() { return Ok(()); }
        let script = format!("PATH=\"$PATH:/usr/bin:/usr/local/bin:/opt/homebrew/bin\" exec python3 -u -c {}", crate::host::quote(PY));
        let mut c = crate::host::line(&self.dev, &script);
        let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
        let stdin = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let err = child.stderr.take().unwrap();
        let errs = Arc::new(Mutex::new(String::new()));
        { let errs = errs.clone(); std::thread::spawn(move || for l in BufReader::new(err).lines().map_while(Result::ok) {
            crate::store::log(&format!("hub: {l}"));
            let mut e = errs.lock().unwrap(); if e.len() < 2000 { e.push_str(&l); e.push('\n'); }
        }); }
        // the first line says whether it runs; a hung connection is given up on (ssh's ConnectTimeout is 20 s)
        let (tx, rx) = channel();
        let reader = std::thread::spawn(move || { let first = lines.next(); let _ = tx.send(first.and_then(Result::ok)); lines });
        let first = rx.recv_timeout(Duration::from_secs(60)).ok().flatten();
        let hello: Value = first.as_deref().and_then(|l| serde_json::from_str(l).ok()).unwrap_or(Value::Null);
        if hello["hub"] != "ready" {
            crate::host::kill(&mut child);
            let why = hello["why"].as_str().map(String::from).unwrap_or_else(|| errs.lock().unwrap().trim().to_string());
            // python3 or tmux missing (a reply came, or the shell said so): direct ssh for the next hour; the device
            // not reached: tried again with the next agent
            if hello["hub"] == "error" || why.contains("not found") || why.contains("No such file") {
                *self.unusable_until.lock().unwrap() = Some(Instant::now() + Duration::from_secs(3600));
            }
            crate::store::log(&format!("hub on {}: not running ({})", key(&self.dev), crate::agents::last_lines(&why)));
            return Err(why);
        }
        let lines = reader.join().map_err(|_| "hub reader".to_string())?;
        *self.conn.lock().unwrap() = Some(stdin);
        // what this exterior does not know of is left over from before it restarted: ended; the agents it knows go on
        // where their output got to, and what was said to them meanwhile follows
        let keep: Vec<String> = self.slots.lock().unwrap().keys().cloned().collect();
        self.send(&json!({"op": "reap", "keep": keep}));
        for id in std::mem::take(&mut *self.kills.lock().unwrap()) { self.send(&json!({"op": "kill", "id": id})); }
        let resend: Vec<(String, u64, u64, Vec<String>)> = self.slots.lock().unwrap().iter_mut()
            .map(|(id, s)| (id.clone(), s.off_out, s.off_err, std::mem::take(&mut s.unsent))).collect();
        for (id, o, e, unsent) in resend {
            self.send(&json!({"op": "attach", "id": id, "out": o, "err": e}));
            for l in unsent { self.send(&json!({"op": "in", "id": id, "data": l})); }
        }
        crate::store::log(&format!("hub on {}: connected, {} agents", key(&self.dev), keep.len()));
        let me = self.clone();
        std::thread::spawn(move || {
            for l in lines.map_while(Result::ok) { me.take(&l); }
            let _ = child.wait();
            *me.conn.lock().unwrap() = None;
            crate::store::log(&format!("hub on {}: connection ended", key(&me.dev)));
            me.reconnect();
        });
        Ok(())
    }

    /// One message from the hub: an agent's output (passed on, its offset kept) or its end.
    fn take(&self, l: &str) {
        let Ok(v) = serde_json::from_str::<Value>(l) else { return };
        let Some(id) = v["id"].as_str() else { return };
        let mut slots = self.slots.lock().unwrap();
        if v.get("exit").is_some() { slots.remove(id); return; }
        let Some(s) = slots.get_mut(id) else { return };
        let off = v["off"].as_u64().unwrap_or(0);
        if let Some(t) = v["out"].as_str() { s.off_out = off; let _ = s.out.send(t.as_bytes().to_vec()); }
        if let Some(t) = v["err"].as_str() { s.off_err = off; let _ = s.err.send(t.as_bytes().to_vec()); }
    }

    /// The connection dropped: connect again while agents are waiting for it (every few seconds, then less often).
    fn reconnect(self: &Arc<Self>) {
        if self.reconnecting.swap(true, std::sync::atomic::Ordering::SeqCst) { return; }
        let me = self.clone();
        std::thread::spawn(move || {
            let mut wait = 3;
            while !me.slots.lock().unwrap().is_empty() || !me.kills.lock().unwrap().is_empty() {
                std::thread::sleep(Duration::from_secs(wait));
                if me.up().is_ok() { break; }
                wait = (wait * 2).min(60);
            }
            me.reconnecting.store(false, std::sync::atomic::Ordering::SeqCst);
        });
    }
}

/// The agent's id on the device: the topic's, with the time (letters, digits and - only).
fn agent_id(tid: &str) -> String {
    let t: String = tid.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!("{t}-{}-{}", crate::store::now(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

/// Start an agent under the device's hub: `script` is the shell line that runs it (host::agent_script). Its stdin,
/// stdout and stderr, and the handle that ends it.
pub fn start(dev: &Value, tid: &str, script: &str) -> Result<(Input, Feed, Feed, Handle), String> {
    let hub = hub_for(dev);
    hub.up()?;
    let id = agent_id(tid);
    let (otx, orx) = channel();
    let (etx, erx) = channel();
    hub.slots.lock().unwrap().insert(id.clone(), Slot { out: otx, err: etx, off_out: 0, off_err: 0, unsent: vec![] });
    if !hub.send(&json!({"op": "start", "id": id, "script": script})) {
        hub.slots.lock().unwrap().remove(&id);
        return Err(crate::text::NOT_RUNNING.into());
    }
    crate::store::log(&format!("hub on {}: started {id}", key(dev)));
    Ok((Input { hub: hub.clone(), id: id.clone(), line: vec![] }, Feed { rx: orx, buf: vec![], pos: 0 }, Feed { rx: erx, buf: vec![], pos: 0 },
        Handle { hub, id }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_feed() {
        let id = agent_id("tgbot:-100123/45");
        assert!(id.starts_with("tgbot--100123-45-") && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'), "{id}");
        assert_ne!(agent_id("x"), agent_id("x"));
        let (tx, rx) = channel();
        tx.send(b"ab\n".to_vec()).unwrap(); tx.send(b"cd\n".to_vec()).unwrap(); drop(tx);
        let got: Vec<String> = BufReader::new(Feed { rx, buf: vec![], pos: 0 }).lines().map_while(Result::ok).collect();
        assert_eq!(got, ["ab", "cd"]);
    }

    /// The hub itself, on this machine with a tmux of its own (skipped where there is no tmux or python3): an agent
    /// that echoes its input, its output passed on, its exit code; after the hub went away the agent goes on, and the
    /// next hub attaches from the offset given.
    #[test]
    fn hub_runs_agents_in_tmux() {
        if !crate::host::on_path("tmux") || !crate::host::on_path("python3") { return; }
        let home = std::env::temp_dir().join(format!("exterior-hub-test-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let hub = || {
            let mut p = std::process::Command::new("python3").args(["-u", "-c", PY]).env("HOME", &home).env("TMUX_TMPDIR", &home)
                .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
            let (tx, rx) = channel::<String>();
            let out = p.stdout.take().unwrap();
            std::thread::spawn(move || for l in BufReader::new(out).lines().map_while(Result::ok) { let _ = tx.send(l); });
            (p, rx)
        };
        let until = |rx: &Receiver<String>, what: &str| -> String {
            let mut s = String::new();
            while let Ok(l) = rx.recv_timeout(Duration::from_secs(10)) { s.push_str(&l); s.push('\n'); if l.contains(what) { break; } }
            s
        };
        let (mut p, rx) = hub();
        let mut i = p.stdin.take().unwrap();
        assert!(until(&rx, "ready").contains("\"hub\": \"ready\""));
        writeln!(i, r#"{{"op":"start","id":"t1","script":"while read l; do echo \"got $l\"; [ \"$l\" = end ] && exit 7; done"}}"#).unwrap();
        writeln!(i, r#"{{"op":"in","id":"t1","data":"hello\n"}}"#).unwrap();
        writeln!(i, r#"{{"op":"in","id":"t1","data":"end\n"}}"#).unwrap();
        let s = until(&rx, "\"exit\"");
        assert!(s.contains("got hello") && s.contains("got end") && s.contains("\"exit\": 7"), "{s}");
        writeln!(i, r#"{{"op":"start","id":"t2","script":"echo one; read l; echo two $l; exit 0"}}"#).unwrap();
        assert!(until(&rx, "one").contains("\"off\": 4"));
        drop(i); let _ = p.wait();
        let (mut p, rx) = hub();
        let mut i = p.stdin.take().unwrap();
        until(&rx, "ready");
        writeln!(i, r#"{{"op":"attach","id":"t2","out":4,"err":0}}"#).unwrap();
        writeln!(i, r#"{{"op":"in","id":"t2","data":"go\n"}}"#).unwrap();
        let s = until(&rx, "\"exit\"");
        assert!(s.contains("two go") && !s.contains("one") && s.contains("\"exit\": 0"), "{s}");
        writeln!(i, r#"{{"op":"reap","keep":[]}}"#).unwrap();
        drop(i); let _ = p.wait();
        for sock in ["exterior2", "exterior"] { let _ = std::process::Command::new("tmux").args(["-L", sock, "kill-server"]).env("TMUX_TMPDIR", &home).status(); }
        let _ = std::fs::remove_dir_all(&home);
    }
}
