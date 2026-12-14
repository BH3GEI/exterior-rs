//! Every sentence exterior shows to people (Telegram messages, errors, status names, menu descriptions).
//! Written in standard written Chinese. The web page's own labels are in web.rs.

// ---- session status: stored as the key, shown as the label ----

pub mod status {
    pub const NEW: &str = "new";
    pub const RUNNING: &str = "running";
    pub const MOVING: &str = "moving";
    pub const IDLE: &str = "idle";
    pub const ERROR: &str = "error";
    pub const STOPPED: &str = "stopped";
    pub const DELETED: &str = "deleted";

    pub fn label(key: &str) -> &'static str {
        match key {
            RUNNING => "运行中",
            MOVING => "转移中",
            IDLE => "空闲",
            ERROR => "出错",
            STOPPED => "进程已关闭",
            DELETED => "已删除",
            _ => "未启动",
        }
    }

    /// Values written by versions before 0.7, which stored the label itself.
    pub fn from_legacy(v: &str) -> Option<&'static str> {
        Some(match v {
            "未启动" => NEW, "运行中" => RUNNING, "转移中" => MOVING, "空闲" => IDLE,
            "出错" => ERROR, "未运行" => STOPPED, "已删除" => DELETED, _ => return None,
        })
    }
}

// ---- "/" menu ----

pub const MENU_STOP: &str = "exterior · 停止当前回合";
pub const MENU_EXIT: &str = "exterior · 结束当前会话，下一条消息将开启新会话";
pub const MENU_AGENT: &str = "exterior · 切换 agent";
pub const MENU_COMMANDS: &str = "列出本话题当前 agent 的全部命令（按钮）";
pub const PAGE_PREV: &str = "◀ 上一页";
pub const PAGE_NEXT: &str = "下一页 ▶";
pub fn commands_head(agent: &str, kind: &str, n: usize, page: usize, pages: usize) -> String {
    let p = if pages > 1 { format!("，第 {page}/{pages} 页") } else { String::new() };
    format!("{agent}（{kind}）的命令，共 {n} 条{p}。点按钮即原样发出；不在列表里的命令手动输入也照样转发。")
}
pub const MENU_REJECT: &str = "exterior · 本话题专注模式：拒收其他话题的消息（on / off / allow / unallow / status）";
pub const MENU_ACCOUNT: &str = "exterior · 换一个 claude 账号继续当前会话";
pub fn choose_account(cur: &str, age_min: u64) -> String { format!("当前账号 {cur}。选择要换到的账号（用量是 {age_min} 分钟前的数据）：") }
pub const NO_ACCOUNTS: &str = "没有其他可用的 claude 账号。";
pub fn accounts_failed(e: &str) -> String { format!("读不到各账号的用量：{e}") }
pub fn account_label(n: &str, h5: &str, d7: &str) -> String { format!("cc{n} · 5h {h5}% · 7d {d7}%") }
pub fn no_such_account(a: &str) -> String { format!("没有名为 {a} 的 claude 账号。") }
pub fn already_account(a: &str) -> String { format!("当前已在使用 {a}。") }
pub fn account_switched(a: &str) -> String { format!("已换到 {a}，会话保持不变。") }
pub fn account_switched_resend(a: &str) -> String { format!("已换到 {a}，会话保持不变，正在重发上一条消息。") }
pub fn account_copy_failed(e: &str) -> String { format!("换账号失败，会话记录复制不过去：{e}") }

/// What the commands of exterior's table (pi, codex) do; the agents' own commands come with their own descriptions.
pub fn builtin_desc(name: &str) -> String {
    match name {
        "model" => "切换模型", "thinking" => "设置思考强度", "compact" => "压缩上下文", "new" | "clear" => "开启新会话",
        "name" => "设置会话名称", "rename" => "重命名会话", "session" => "查看会话统计", "fork" => "分叉出新会话",
        "clone" => "复制当前会话", "tree" => "查看会话树", "export" => "导出会话", "copy" => "复制上一条回答",
        "resume" => "恢复其他会话", "import" => "导入会话文件", "quit" | "exit" => "退出 agent 进程（会话保留）",
        "status" => "查看模型和用量", "usage" => "查看用量", "review" => "审查代码改动", "diff" => "查看工作目录的改动",
        "archive" => "归档当前会话", "goal" => "查看或设置目标", "mcp" => "查看 MCP 服务", "apps" => "查看应用",
        "plugins" => "查看插件", "skills" => "查看技能", "hooks" => "查看 hook", "logout" => "退出登录",
        other => other,
    }.to_string()
}

// ---- Telegram messages ----

pub const WARN: &str = "⚠️";
/// a tool call the turn ended without a result for; the result follows later under the same title
pub fn tool_waiting(title: &str) -> String { format!("{title}（结果稍后）") }
/// exterior's own "/effort auto" to claude at start (claude has no command-line form for it), and claude's reply
pub const EFFORT_AUTO_SENT: &str = "exterior → claude（启动时设置 effort auto，claude 没有对应的启动参数）";
pub const EFFORT_AUTO_REPLY: &str = "claude 对 /effort auto 的回复";
/// Folded: what claude says again, after the user's /compact, of what its last local command said.
pub const COMPACT_REPEAT: &str = "claude 在压缩回合中重复输出的内容（不是回答）";
/// pi's agent_end in short: the conversation it carries was shown message by message already.
pub fn agent_end(n: usize, last: Option<(&str, String, bool)>, rest: &str) -> String {
    let mut s = format!("本回合结束，会话共 {n} 条消息（各条已逐条转发，此处不重复）。");
    if let Some((role, head, more)) = last { s.push_str(&format!("\n最后一条（{role}）：{head}{}", if more { "…" } else { "" })); }
    if !rest.is_empty() { s.push_str(&format!("\n{rest}")); }
    s
}
pub const THINKING: &str = "💭 思考";
pub const STDERR: &str = "🖥 stderr";
pub const STDOUT: &str = "🖥 stdout";
pub const THINKING_HIDDEN: &str = "（模型没有给出思考内容）";
pub fn event_title(kind: &str) -> String { format!("ℹ️ {kind}") }
/// exterior's own notices, set apart from what the agent says: small grey text (a rich message footer).
pub fn sys(t: &str) -> String { footer("⚙️", t) }
pub fn sys_warn(t: &str) -> String { footer(WARN, t) }
/// a reply of exterior's own, as a notice unless it already is one
pub fn as_sys(t: &str) -> String { if t.starts_with("<footer>") { t.to_string() } else { sys(t) } }
fn footer(icon: &str, t: &str) -> String {
    let t = t.trim();
    // a long or multi-line notice: its first line as the footer, the whole text folded below
    if t.contains('\n') || t.chars().count() > 200 {
        let first: String = t.lines().next().unwrap_or("").chars().take(150).collect();
        return format!("<footer>{icon} exterior · {}</footer>\n\n{}", esc(&first), step(DETAILS, t).join("\n\n"));
    }
    format!("<footer>{icon} exterior · {}</footer>", esc(t))
}

fn esc(t: &str) -> String { t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;") }

pub const DETAILS: &str = "完整内容";
/// Longest text one message carries (Telegram allows 32768 characters in a rich message; markup needs room too).
pub const MESSAGE_MAX: usize = 30000;
const CHUNK: usize = 28000;

/// A step shown folded: a small italic title, the full content in a code block below it. Nothing is cut: content
/// too long for one message becomes several folded parts, (1/3), (2/3)…
pub fn step(title: &str, body: &str) -> Vec<String> {
    let body = body.trim_end();
    let mut run = 0; let mut longest = 0;
    for c in body.chars() { if c == '`' { run += 1; longest = longest.max(run); } else { run = 0; } }
    let fence = "`".repeat(longest.max(2) + 1);
    let parts = split_text(body, CHUNK);
    let n = parts.len();
    parts.iter().enumerate().map(|(i, p)| {
        let part = if n > 1 { format!("（{}/{n}）", i + 1) } else { String::new() };
        if p.trim().is_empty() { format!("<details><summary><sub><i>{}{part}</i></sub></summary>\n\n（无内容）\n\n</details>", esc(title)) }
        else { format!("<details><summary><sub><i>{}{part}</i></sub></summary>\n\n{fence}\n{p}\n{fence}\n\n</details>", esc(title)) }
    }).collect()
}

/// Cut text into pieces of at most `n` characters, at a paragraph or line break where possible. Nothing is dropped.
pub fn split_text(t: &str, n: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest: Vec<char> = t.chars().collect();
    while rest.len() > n {
        let head: String = rest[..n].iter().collect();
        // a blank line, else a line break, if one is in the second half; only then mid-line
        let late = |b: Option<usize>| b.map(|b| head[..b].chars().count()).filter(|c| *c > n / 2);
        let cut = late(head.rfind("\n\n")).or_else(|| late(head.rfind('\n'))).unwrap_or(n);
        out.push(rest[..cut].iter().collect::<String>());
        rest = rest[cut..].to_vec();
        while rest.first() == Some(&'\n') { rest.remove(0); }
    }
    if !rest.is_empty() || out.is_empty() { out.push(rest.into_iter().collect()); }
    out
}

/// Pieces (paragraphs, folded steps) → messages of at most MESSAGE_MAX characters, in order. Folded steps and what
/// the agent says are never in the same message: an answer after a long run of steps would be easy to miss.
pub fn pack(pieces: Vec<String>) -> Vec<String> {
    let mut msgs: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut cur_step = false;
    for p in pieces {
        let step = p.starts_with("<details>");
        if !cur.is_empty() && step != cur_step { msgs.push(std::mem::take(&mut cur)); }
        cur_step = step;
        for p in if p.chars().count() > MESSAGE_MAX { split_text(&p, MESSAGE_MAX) } else { vec![p] } {
            if !cur.is_empty() && cur.chars().count() + 2 + p.chars().count() > MESSAGE_MAX { msgs.push(std::mem::take(&mut cur)); }
            if !cur.is_empty() { cur.push_str("\n\n"); }
            cur.push_str(&p);
        }
    }
    if !cur.is_empty() { msgs.push(cur); }
    msgs
}
/// What a topic has waiting, as messages. Normally `pack`, in order. When it has fallen behind (steps and words take
/// turns more than once: several paragraphs and runs of steps piled up while its last message waited for a slot),
/// what the agent said goes first, all in one message, and the folded steps after it: each message waits a whole
/// round of the shared queue, so a backlog cut at every switch would keep the answers minutes late.
pub fn pack_backlog(pieces: Vec<String>) -> Vec<String> {
    let is_step = |p: &String| p.starts_with("<details>");
    let runs = pieces.windows(2).filter(|w| is_step(&w[0]) != is_step(&w[1])).count() + 1;
    if runs <= 2 { return pack(pieces); }
    let (steps, words): (Vec<String>, Vec<String>) = pieces.into_iter().partition(is_step);
    let mut m = pack(words);
    m.extend(pack(steps));
    m
}
/// A message as it goes out: text, or a file the agent pointed to with `![说明](路径)`.
#[derive(Debug, PartialEq)]
pub enum Piece { Text(String), File { alt: String, path: String } }

/// Split a message at the agent's `![说明](路径)` references to local files (not inside code), so each file goes out
/// in its place. Web addresses are left as they are. A message without such references comes back whole.
pub fn pieces(msg: &str) -> Vec<Piece> {
    fn find(line: &str) -> Option<(usize, usize, String, String)> {
        let mut from = 0;
        while let Some(i) = line[from..].find("![").map(|i| i + from) {
            from = i + 2;
            // inside `inline code`
            if line[..i].matches('`').count() % 2 == 1 { continue; }
            let Some(j) = line[i + 2..].find("](").map(|j| j + i + 2) else { return None };
            let rest = &line[j + 2..];
            let (path, len) = if let Some(r) = rest.strip_prefix('<') {
                match r.find(">)") { Some(k) => (&r[..k], k + 3), None => continue }
            } else {
                match rest.find(')') { Some(k) => (&rest[..k], k + 1), None => continue }
            };
            let path = path.trim();
            if path.is_empty() || path.contains("://") || path.starts_with("data:") || path.starts_with('#') { continue; }
            return Some((i, j + 2 + len, line[i + 2..j].to_string(), path.to_string()));
        }
        None
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut fence: Option<usize> = None;
    for line in msg.split_inclusive('\n') {
        let t = line.trim_start();
        let ticks = t.chars().take_while(|c| *c == '`').count();
        if let Some(n) = fence {
            if ticks >= n && t.trim_end().chars().all(|c| c == '`') { fence = None; }
            cur.push_str(line);
            continue;
        }
        if ticks >= 3 { fence = Some(ticks); cur.push_str(line); continue; }
        let mut rest = line;
        while let Some((a, b, alt, path)) = find(rest) {
            cur.push_str(&rest[..a]);
            if !cur.trim().is_empty() { out.push(Piece::Text(cur.trim().to_string())); }
            cur.clear();
            out.push(Piece::File { alt: alt.trim().to_string(), path });
            rest = &rest[b..];
        }
        cur.push_str(rest);
    }
    if out.is_empty() { return vec![Piece::Text(msg.to_string())]; }
    if !cur.trim().is_empty() { out.push(Piece::Text(cur.trim().to_string())); }
    out
}

/// Kinds of file the user is shown when an answer names them (Yao 12-10: a path in the answer shows up as the file).
/// Only finished things: code, notes, logs and data are mentioned all the time and stay text.
const SHOWN_EXT: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "svg", "pdf", "docx", "xlsx", "pptx", "html", "csv",
                             "mp4", "mov", "mp3", "wav", "m4a", "ogg", "zip", "stl"];
/// At most this many files go out with one message.
const SHOWN_MAX: usize = 10;

/// Files of the kinds above that a message names, in order, each once: in `inline code`, as a Markdown link
/// target, as a `file://` link, or as a bare absolute path (`/…`, `~/…`). Not inside code blocks, not `![…](…)`
/// (sent where they are), not web addresses. Relative paths count in code and links only.
pub fn mentioned(msg: &str) -> Vec<String> {
    fn pct(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
            if b[i] == b'%' && i + 2 < b.len() {
                if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) { out.push(h * 16 + l); i += 3; continue; }
            }
            out.push(b[i]);
            i += 1;
        }
        String::from_utf8(out).unwrap_or_else(|_| s.to_string())
    }
    /// A candidate as written to a path, or None. `bare`: found in running text (only absolute paths).
    fn clean(raw: &str, bare: bool) -> Option<String> {
        const LEAD: &[char] = &['(', '（', '「', '『', '"', '\'', '“', '‘', '<', '[', '【'];
        const TRAIL: &[char] = &['。', '，', '、', '；', '：', '）', ')', '」', '』', '"', '\'', '”', '’', '>', ']', '】', '.', ',', ';', ':', '!', '?', '！', '？'];
        let mut p = raw.trim().trim_start_matches(LEAD).trim_end_matches(TRAIL).to_string();
        if let Some(r) = p.strip_prefix("file://") { p = pct(r); }
        else if p.contains("://") || p.starts_with("data:") { return None; }
        // a line anchor (#L12, #L1-L2) is not part of the file's name
        if let Some(i) = p.rfind("#L").filter(|&i| p[i + 2..].starts_with(|c: char| c.is_ascii_digit())) { p.truncate(i); }
        let abs = p.starts_with('/') || p.starts_with("~/");
        if (bare && !abs) || p.is_empty() || p.contains('\n') { return None; }
        let name = p.rsplit('/').next().unwrap_or("");
        let ext = name.rsplit_once('.').map(|(a, e)| (!a.is_empty()).then(|| e.to_ascii_lowercase())).flatten()?;
        SHOWN_EXT.contains(&ext.as_str()).then_some(p)
    }
    let mut out: Vec<String> = vec![];
    let mut push = |p: Option<String>| if let Some(p) = p { if !out.contains(&p) { out.push(p); } };
    let mut fence: Option<usize> = None;
    for line in msg.lines() {
        let t = line.trim_start();
        let ticks = t.chars().take_while(|c| *c == '`').count();
        if let Some(n) = fence { if ticks >= n && t.trim_end().chars().all(|c| c == '`') { fence = None; } continue; }
        if ticks >= 3 { fence = Some(ticks); continue; }
        // inline code spans first; what is left is running text
        let mut text = String::new();
        for (i, part) in line.split('`').enumerate() {
            if i % 2 == 1 { push(clean(part, false)); text.push(' '); } else { text.push_str(part); }
        }
        // Markdown links [..](target) — images ![..](..) are sent in their places already
        let mut rest = text.as_str();
        let mut plain = String::new();
        while let Some(j) = rest.find("](") {
            let close = rest[j + 2..].find(')').map(|k| j + 2 + k);
            let Some(k) = close else { break };
            let open = rest[..j].rfind('[');
            let image = open.is_some_and(|o| o > 0 && rest.as_bytes()[o - 1] == b'!');
            if !image { push(clean(rest[j + 2..k].trim_start_matches('<').trim_end_matches('>'), false)); }
            plain.push_str(&rest[..open.unwrap_or(j)]);
            plain.push(' ');
            rest = &rest[k + 1..];
        }
        plain.push_str(rest);
        for mut w in plain.split_whitespace() {
            // a path may sit in Chinese text with no space: it starts at file://, ~/ or a / after a non-ASCII letter,
            // and ends at Chinese punctuation
            loop {
                let start = w.find("file://").or_else(|| w.find("~/")).or_else(|| w.char_indices()
                    .find(|&(i, c)| c == '/' && (i == 0 || !w[..i].chars().last().is_some_and(|p| p.is_ascii())))
                    .map(|(i, _)| i));
                let Some(i) = start else { break };
                let end = w[i..].find(|c: char| "。，、；：！？）」』】".contains(c)).map_or(w.len(), |e| i + e);
                push(clean(&w[i..end], true));
                if end >= w.len() { break; }
                w = &w[end..];
                w = &w[w.chars().next().map_or(0, |c| c.len_utf8())..];
            }
        }
    }
    out.truncate(SHOWN_MAX);
    out
}

pub const STOPPED_SUFFIX: &str = "本回合已停止。";
pub const CUT_SUFFIX: &str = "输出中断。";
pub const DONE_EMPTY: &str = "本回合已完成，没有文字输出。";
pub const NOTHING_RUNNING: &str = "当前没有正在执行的任务。";
pub const CHOOSE_MODEL: &str = "请选择模型：";
pub const NO_MODELS: &str = "该 agent 没有可选的模型。";

/// claude's answer to a bare /model: "Current model: … Usage: /model <name>. Available: sonnet, opus, …, or a full
/// model ID." → the names it lists (Some even when none can be read: it is that answer).
pub fn claude_model_usage(answer: &str) -> Option<Vec<String>> {
    if !answer.contains("/model <name>") { return None; }
    let list = answer.split_once("Available:").map(|x| x.1).unwrap_or("");
    let list = list.lines().next().unwrap_or("").trim().trim_end_matches('.');
    Some(list.split(',').map(|n| n.trim().trim_start_matches("or ").trim().to_string())
        .filter(|n| !n.is_empty() && !n.contains(' ')).collect())
}
pub const CHOOSE_THINKING: &str = "请选择思考强度：";
pub const RESTART_CUT: &str = "exterior 重启时本回合尚未完成，请重新发送该消息。";
pub const RESTART_RESEND: &str = "exterior 重启打断了本回合，已自动重新发送上一条消息。";
/// what the agent gets when its turn is re-sent after a restart
pub fn resent(msg: &str) -> String { format!("（exterior 重启打断了上一回合，下面是同一条消息，请接着处理，已做完的部分不必重做。）\n\n{msg}") }

pub fn exited_waiting(why: &str) -> String {
    let tail = if why.is_empty() { String::new() } else { format!("\n\n{why}") };
    sys_warn(&format!("agent 进程中断（可能是设备重启或断网）。设备恢复后会自动接着处理上一条消息，不必重发。{tail}"))
}
pub const DEVICE_BACK: &str = "设备已恢复，正在接着处理上一条消息。";
/// a message whose agent could not start because its device does not answer: kept (daemon::keep_if_away)
pub const KEPT_FOR_DEVICE: &str = "设备暂时连不上，这条消息已保留，设备恢复后会自动补发，不必重发。";
pub fn exited(why: &str) -> String {
    let tail = if why.is_empty() { String::new() } else { format!("\n\n{why}") };
    sys_warn(&format!("agent 进程意外退出。下一条消息将恢复原会话。{tail}"))
}
/// a table command the agent answered with nothing
pub fn no_output(agent: &str, name: &str) -> String { format!("{agent} 执行了 /{name}，没有返回内容。") }
/// an agent's structured answer, shown as it is (key: value lines)
pub fn shown(t: &str) -> String { format!("```\n{t}\n```") }
pub fn codex_model_kept(v: &str) -> String { format!("codex 没有切换模型的请求，模型随每一轮发送：从下一轮起使用 {v}。") }
pub fn file_not_sent(path: &str, e: &str) -> String { sys_warn(&format!("文件没有发出去：{path}：{e}")) }
pub const FILE_MISSING: &str = "文件不存在";
/// A file upload that brief received but did not answer in time: brief may still send it, so it is not sent again.
pub const FILE_MAYBE_SENT: &str = "上传后没有收到 brief 的应答，文件可能已经发出；为避免重复发送，没有重发";
pub fn file_unsure(path: &str) -> String { sys_warn(&format!("文件可能没有发出去：{path}：{FILE_MAYBE_SENT}")) }
/// Shown before a remote device's test result when its password cannot be used on this machine.
pub const NO_SSHPASS: &str = "本机没有 sshpass，无法使用密码，已改用 SSH 密钥登录；";
pub const ACCOUNT_SWITCH_WINDOWS: &str = "切换 claude 账号需要复制会话记录，目前只支持 Linux 和 macOS 设备";
/// A file over the limit where it goes: how big it is (or "over" when it was not read to the end), the limit, what to do.
pub fn file_too_big(len: usize, more: bool, max: usize) -> String {
    let mb = |n: usize| format!("{:.1}MB", n as f64 / 1048576.0);
    format!("文件{} {} 超过 {}MB 上限，请先压缩或拆分再发（视频可用 ffmpeg 降分辨率或码率，例如 -vf scale=-2:720 -crf 28）",
        if more { "大于" } else { "" }, if more { mb(len - 1) } else { mb(len) }, max >> 20)
}
pub fn relay_from_unknown(from: &str) -> String { format!("exterior 不认识发送方话题「{from}」（`exterior send` 要在 exterior 启动的 agent 中运行）") }
pub fn relay_to_unknown(to: &str, near: &str) -> String {
    if near.is_empty() { format!("没有名为「{to}」的话题，没有发送。") } else { format!("没有名为「{to}」的话题，没有发送。相近的话题：{near}") }
}
pub const RELAY_EMPTY: &str = "内容为空";
pub fn relayed(to: &str) -> String { format!("已发送到「{to}」") }
pub const NOT_READY: &str = "exterior 尚未就绪";
/// a scheduled message handed to a topic's agent (the 定时消息 setting)
pub fn scheduled(content: &str) -> String { format!("定时消息已交给 agent：{content}") }
pub const SCHEDULE_FROM: &str = "定时";
/// A watch entry as said to the agent: "all" and "all:wechat" in words.
fn watch_name(c: &str) -> String {
    if c == "all" { "所有来源的全部会话（含以后新出现的）".into() }
    else if let Some(s) = c.strip_prefix("all:") { format!("{s} 的全部会话（含以后新出现的）") } else { c.to_string() }
}
/// After a topic's own list: which other topics watch something (each topic's list is its own).
pub fn watch_others(o: &[(String, usize)]) -> String {
    if o.is_empty() { return String::new(); }
    format!("\n（以上只是本话题的。其他话题在盯：{}）", o.iter().map(|(n, k)| format!("{n} {k} 项")).collect::<Vec<_>>().join("、"))
}

pub fn watching(list: &[String]) -> String {
    if list.is_empty() { return "没有在盯的会话".into(); }
    let all: Vec<String> = list.iter().filter(|c| c.starts_with("all")).map(|c| watch_name(c)).collect();
    let one: Vec<&String> = list.iter().filter(|c| !c.starts_with("all") && !c.starts_with('-')).collect();
    let out: Vec<&str> = list.iter().filter_map(|c| c.strip_prefix('-')).collect();
    let mut t = String::from("正在盯：");
    if !all.is_empty() { t.push_str(&all.join("、")); }
    if !one.is_empty() {
        if !all.is_empty() { t.push_str("；另外单独挂的 "); }
        t.push_str(&format!("{} 个会话：{}", one.len(), one.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("、")));
    }
    if !out.is_empty() { t.push_str(&format!("；不盯 {} 个：{}", out.len(), out.join("、"))); }
    t
}
pub fn watch_on(c: &str) -> String { format!("开始盯 {}：有新消息时，exterior 会攒一小批交给你", watch_name(c)) }
pub fn watch_off(c: &str) -> String { format!("不再盯 {}", watch_name(c)) }
pub fn watch_muted(c: &str) -> String { format!("已排除（静音）{c}：盯全部会话时不再收到它的消息；再 exterior watch 它一次即恢复") }
pub const SCHEDULE_USAGE: &str = "用法：exterior schedule list | exterior schedule add <HH:MM> <话题名> <内容> | exterior schedule rm <编号>（时间按 exterior 所在机器的时区，懒猫上是旧金山时间）";
pub const SCHEDULE_BARS: &str = "内容里不能有「||」（它是定时消息之间的分隔符）";
pub fn schedule_list(entries: &[String]) -> String {
    if entries.is_empty() { return "没有定时消息".into(); }
    let mut t = String::from("定时消息（每天一次，时间按 exterior 所在机器的时区，懒猫上是旧金山时间）：");
    for (i, e) in entries.iter().enumerate() {
        let mut f = e.splitn(3, '|');
        let (at, topic, body) = (f.next().unwrap_or("").trim(), f.next().unwrap_or("").trim(), f.next().unwrap_or("").trim());
        t.push_str(&format!("\n{}. {at} | {topic} | {body}", i + 1));
    }
    t
}
pub fn schedule_added(n: usize, e: &str) -> String { format!("已添加第 {n} 条：{}", e.replace('|', " | ")) }
pub fn schedule_removed(n: usize, e: &str) -> String { format!("已删除第 {n} 条：{}", e.replace('|', " | ")) }
pub fn schedule_no_topic(t: &str, near: &str) -> String {
    if near.is_empty() { format!("没有叫「{t}」的话题；话题名要和 Telegram 里的一致（含空格）") } else { format!("没有叫「{t}」的话题。名字相近的有：{near}") }
}
pub fn schedule_no(arg: &str, n: usize) -> String { format!("没有第「{arg}」条定时消息（现有 {n} 条，编号见 exterior schedule list）") }
pub fn relay_files_failed(to: &str, why: &str) -> String { format!("文字已发送到「{to}」，但有文件没发出去：{why}") }
pub fn drained(left: usize) -> String { if left == 0 { "所有话题的输出都已发出".into() } else { format!("等待超时，还有 {left} 个话题的输出没发完") } }
/// Messages not yet answered, as one text to send again after a restart.
pub fn turn_msgs(l: &[String]) -> String {
    if l.len() == 1 { return l[0].clone(); }
    let mut t = format!("（以下 {} 条是连续发来、重启时还没处理完的消息；其中可能有已经处理过的，请按内容判断，别重复做）", l.len());
    for (i, m) in l.iter().enumerate() { t.push_str(&format!("\n\n{}) {m}", i + 1)); }
    t
}
pub fn stuck_quiet(name: &str, m: u64) -> String { format!("话题「{name}」的回合已经 {m} 分钟没有任何输出（还在运行中），可能卡住了。可以去看看，或在那个话题里发 /exterior_stop 停下重来。") }
pub fn stuck_exited(name: &str, m: u64, why: &str) -> String {
    format!("话题「{name}」的 agent 在回合中途退出，{m} 分钟了还没续上{}。exterior 会在设备恢复后自动重发那条消息；一直不恢复的话需要人看一下。", if why.is_empty() { String::new() } else { format!("（{why}）") })
}
pub const SEND_STILL_RUNNING: &str = "这条请求还在处理中（exterior 已收到，不会重复发送），请不要再发一次";
/// `exterior help [命令]`: what each command is for and how to use it (Yao 12-10: the start text only says this exists).
const HELP: &[(&str, &str)] = &[
    ("send", "exterior send <话题名> <内容>
  给另一个话题发消息，对方的 agent 会收到。exterior 自动署名（「本话题名 → 内容」），内容开头不要再写自己的名字。
  内容里写 ![说明](文件路径) 可以附文件（路径不存在时原样当文字发）。话题名也可以写 brief 的会话 ID（如 tg:me）。
  例：exterior send Polaris Ab 任务完成，报告在 /path/report.pdf"),
    ("topic", "exterior topic open <话题名> [--agent <agent>] [--model <模型>] [--device <设备>]
  开一个新话题交给另一个 agent，返回它的 chat。不指定时用默认 agent、默认模型、默认设备；重活难活显式指定 cc 或 cx。
  派任务：1. topic open 开话题；2. exterior send <话题名> <任务>，写清背景、要求、交付物，并要求对方完成后用 exterior send <你的话题名> <结果> 回报；3. 对方回报完成后 topic close。
  不要用 subagent（Agent 工具、Workflow 等），也不要自己在后台起 agent（claude -p、codex exec、nohup 脚本等），要别的 agent 干活一律开话题。
exterior topic close <话题名或 tgbot:编号>：关闭话题。
exterior topic agent <话题名> [设备/]<agent>：给话题换 agent（写设备名就搬到那台设备），上下文会转交。
exterior topic model <话题名> <模型>：给话题换模型。
exterior topic open <新话题名> --fork <源话题> [--model <模型>]：复制一个话题：新话题接着源话题的上下文往下做（同一 agent 和设备），源话题不受影响；会话是独立副本，文件夹是源话题文件夹的克隆（文件都在、不占空间，各改各的；设备不支持克隆时是空文件夹，源文件按原路径读）。目前支持 claude 和 agy。"),
    ("draft", "exterior draft <会话ID或名字> <内容>：给微信或 Telegram 的某个会话写一条草稿，等 Yao 在 brief 页面确认后才发出。
exterior draft list：列出草稿。exterior draft rm <编号>：撤回。"),
    ("watch", "exterior watch <会话ID或名字>：盯住一个会话（如微信群），有新消息时攒成一批交给你（以「群名 → …」开头），没有新消息不打扰。
  名字是群名或私聊备注名，重名时会列出候选，改用会话 ID（见 brief 的 /api/chats，微信群以 @chatroom 结尾）。
exterior watch --all [来源]：盯某个来源（如 wechat）的全部会话，含以后新出现的；开着时 unwatch <会话ID> 可排除单个。
exterior watch 或 --list：列出在盯什么。加 --batch 30m：新消息攒 30 分钟再交给你（--batch off 恢复默认）。
exterior watch --flush [话题]：把攒着的立刻交出。
exterior unwatch <会话ID或名字 | --all [来源]>：不再盯。
  不要自己写轮询脚本或定时任务。"),
    ("schedule", "exterior schedule add <HH:MM> <话题名> <内容>：每天到点（旧金山时间）把内容交给该话题。
exterior schedule add <HH:MM> <源话题> --fork <新话题名> [--model <模型>] <内容>：每天到点先复制源话题出一个新话题（名字里的 {date} 换成当天日期，如 Somnus-{date}），再把内容交给新话题。新话题做完要自己运行 exterior topic close 关掉。
exterior schedule list：带编号列出全部。exterior schedule rm <编号>：删除。
  不要用 cron、launchd 或会话内的定时工具。"),
    ("usage", "exterior usage [5h|24h|7d]：各订阅当前的额度窗口，以及这段时间各话题、各订阅用了多少。"),
    ("reject", "exterior reject on <目标话题> [--allow <放行话题1,放行话题2>] [--new-guy <新负责人话题>]：目标话题进入专注模式（每次只能写一个目标话题）。--new-guy 指定的话题不存在时当场新建。
  拒收期间：白名单以外的话题 exterior send 过去发不出去（命令非零退出），收到「对方Agent处于专注模式，拒绝接收消息，请自行决策」，设了 --new-guy 时为「；请联系新负责人「…」」；发送方照常运行。目标话题盯的会话的新消息和定时消息也不送达。
  Yao 本人的消息永远照常送达。已开启时再次 on 可改白名单（--allow 整体替换）和新负责人。
exterior reject allow <目标话题> <放行话题> / exterior reject unallow <目标话题> <放行话题>：白名单加入或移除一个话题。
exterior reject off <目标话题> --approved-by-user：关闭拒收。必须先得到 Yao 明确允许才能关闭，得到允许后再加 --approved-by-user。
exterior reject status <目标话题>：看拒收状态、白名单、新负责人、已拦截条数。
  Yao 在 Telegram 话题里发 /exterior_reject on|off|allow|unallow|status …（同样的参数，可加 --lock；不写目标话题时就是当前话题）直接生效；Yao 锁定后只有 Yao 本人能修改或关闭。
  例：exterior reject on Polaris Aa --allow wxbrief --new-guy 另一话题"),
];

pub fn help(cmd: &str) -> String {
    let names = HELP.iter().map(|(n, _)| *n).collect::<Vec<_>>().join("、");
    let cmd = match cmd.trim() { "unwatch" => "watch", c => c };
    if cmd.is_empty() {
        return format!("exterior 命令（exterior help <命令> 只看一条：{names}）\n\n{}", HELP.iter().map(|(_, t)| *t).collect::<Vec<_>>().join("\n\n"));
    }
    HELP.iter().find(|(n, _)| *n == cmd).map(|(_, t)| t.to_string()).unwrap_or_else(|| format!("没有命令「{cmd}」。有：{names}"))
}

pub fn fork_no_session(src: &str) -> String { format!("话题「{src}」还没有会话，没法复制") }
pub fn fork_failed(src: &str, e: &str) -> String { format!("复制话题「{src}」的会话失败，没有开新话题：{e}") }
pub fn fork_kind(kind: &str) -> String { format!("目前只能复制 claude 和 agy 的话题，这个话题是 {kind}") }
pub const FORK_OPTS: &str = "--fork 复制出的话题沿用源话题的 agent 和设备，只能另配 --model";
pub const TOPIC_USAGE: &str = "用法：exterior topic open <话题名> [--agent <agent>] [--model <模型>] [--device <设备>] | exterior topic open <新话题名> --fork <源话题> [--model <模型>] | exterior topic close <话题名或 tgbot:编号> | exterior topic agent <话题名> [设备/]<agent> | exterior topic model <话题名> <模型>";
pub fn topic_exists(t: &str) -> String { format!("已有话题「{t}」，没有再开；换个名字，或用 exterior send {t} <任务> 交给它。") }
pub fn topic_busy(t: &str) -> String { format!("「{t}」正在执行回合，没有切换；等它这一轮结束后再试。") }
pub fn topic_agent_set(t: &str, a: &str) -> String { format!("「{t}」已切换到 {a}，上下文正在转交。") }
pub fn topic_agent_same(t: &str, a: &str) -> String { format!("「{t}」已切换到 {a}（同一程序，保留原会话）。") }
pub fn topic_model_set(t: &str, m: &str) -> String { format!("已在「{t}」执行 /model {m}，结果见该话题。") }
pub fn topic_opened(name: &str, chat: &str, link: &str) -> String { format!("已开话题「{name}」：{chat} {link}（exterior 会接管并启动 agent；用 exterior send {name} <任务> 交代任务）") }
pub fn topic_closed(name: &str, chat: &str) -> String { format!("已关闭话题「{name}」（{chat}）") }
pub const DRAFT_USAGE: &str = "用法：exterior draft <会话ID或名字> <内容> | exterior draft list | exterior draft rm <草稿编号>";
pub const NO_DRAFTS: &str = "没有待处理的草稿";
pub fn draft_saved(chat: &str, id: &str) -> String { format!("已写入草稿 #{id}（{chat}），等 Yao 在 brief 上处理") }
pub fn draft_removed(id: &str) -> String { format!("已忽略草稿 #{id}") }
pub fn draft_no_chat(c: &str) -> String { format!("brief 里没有名为「{c}」的会话；请用会话 ID（GET /api/chats 可查）") }
pub fn draft_many_chats(c: &str, ids: &str) -> String { format!("名为「{c}」的会话不止一个：{ids}；请改用其中一个会话 ID") }
pub fn chat_candidates(c: &str, l: &str) -> String { format!("没有正好叫「{c}」的会话。名字相近的有：{l}；请用完整名字或会话 ID") }
pub const WATCH_USAGE: &str = "用法：exterior watch [会话ID或名字 | --all [来源] | --list | --flush [话题]] [--batch 30m] | exterior unwatch <会话ID或名字 | --all [来源]>";
pub const WATCH_BATCH_USAGE: &str = "用法：exterior watch [会话ID | --all 来源] --batch 30m（单位 s、m、h；off 恢复默认）";
pub fn watch_batch_set(secs: u64) -> String {
    if secs == 0 { "攒批恢复默认：会话静下来 20 秒（最长 2 分钟）就交给你".into() } else { format!("攒批时长设为 {}：这段时间内的新消息攒成一批交给你", dur(secs)) }
}
pub fn watch_flushed(topic: Option<&str>, n: usize) -> String {
    let who = topic.map(|t| format!("「{t}」")).unwrap_or_else(|| "你".into());
    if n == 0 { format!("{who}当前没有攒着的新消息") } else { format!("已把{who}攒着的 {n} 条新消息交出，几秒内送到") }
}
pub fn watch_batch_note(secs: u64) -> String { if secs == 0 { String::new() } else { format!("（攒批时长 {}）", dur(secs)) } }
fn dur(s: u64) -> String { if s % 3600 == 0 { format!("{} 小时", s / 3600) } else if s % 60 == 0 { format!("{} 分钟", s / 60) } else { format!("{s} 秒") } }
pub const WATCH_TOPIC: &str = "Telegram 话题之间请用 exterior send";
pub const WATCH_HEADER: &str = "（exterior watch 收到的新消息）";
pub fn idle_compact(min: u64, ctx: u64) -> String { format!("exterior 闲置压缩：本话题已闲置 {min} 分钟，上下文约 {} 万 token，在缓存过期前发送 /compact（设置项 idle_compact_min、idle_compact_tokens）", ctx / 10000) }
pub fn session_ended(agent: &str) -> String { format!("会话已结束。下一条消息将开启新的 {agent} 会话。") }
pub fn wrong_agent(owner: &str, cur: &str) -> String { format!("该命令只适用于 {owner}，当前话题使用的是 {cur}。") }
pub fn start_failed(agent: &str, e: &str) -> String { sys_warn(&format!("无法启动 {agent}：{e}")) }
pub fn current_agent(cur: &str) -> String { format!("当前使用 {cur}。请选择要切换到的 agent：") }
pub fn no_such_agent(want: &str, list: &str) -> String { format!("不存在名为「{want}」的 agent。可用的 agent：{list}") }
pub fn already_agent(cur: &str) -> String { format!("当前已在使用 {cur}。") }
pub fn switched_agent(want: &str) -> String { format!("已切换到 {want}。") }
pub fn switched_same(want: &str, carried: &str) -> String { format!("已切换到 {want}，同一程序，保留原会话{carried}。") }
pub fn relay_model_set(m: &str) -> String { format!("已临时切到 relay 模型 {m}：只对本次会话有效，claude 从下一条消息起经 relay 运行（续接原会话）；进程或 exterior 重启后回到 agent 默认。") }
pub fn relay_unknown(m: &str) -> String { format!("还没读到本设备的 relay 配置，没有切到 {m}；正在读取，几秒后再试。") }
pub fn relay_model_busy(m: &str) -> String { format!("正在执行回合，没有切到 {m}；等这一轮结束后再切。") }
pub fn fast_set(on: bool) -> String { if on { "本话题 Fast 模式已开（service tier fast），从下一轮起生效。".into() } else { "本话题 Fast 模式已关（default）。".into() } }
pub fn fast_usage(a: &str) -> String { format!("不认识「{a}」：/fast on 或 /fast off（不带参数是切换）") }
/// /exterior_agent 设备/agent: the topic is being moved to another device.
pub fn moving_device(from: &str, to: &str, want: &str) -> String { format!("正在把本话题从设备「{from}」搬到「{to}」，交给 {want}：先复制原会话的记录，期间的新消息排队，搬完按顺序发。文件夹里的文件不搬。") }
/// The first message to the agent a topic was moved to on another device: the conversation as a switch hands it over,
/// and where the topic was.
pub fn device_handoff(resume: &str, dev: &str, dir: &str, to: &str, copied: Option<&[String]>) -> String {
    let rec = match copied {
        Some(f) => format!("该会话的记录已从「{dev}」复制到本设备的 {to}/ 下（{}），请读这份副本。", f.join("、")),
        None => format!("该会话的记录没能复制过来（原设备上没找到，或原设备不在线），只能按本话题已有的内容继续。"),
    };
    format!("{resume}\n\n（本话题刚从设备「{dev}」搬到这台设备。上面是原来的会话，在「{dev}」上，原文件夹是「{dev}」的 {dir}，文件没有搬过来。{rec}）")
}
pub fn transferring(want: &str) -> String { format!("正在将上下文转交给 {want}。") }
pub fn no_such_command(head: &str) -> String { format!("不存在命令 /{head}。") }
pub fn say_failed(e: &str) -> String { sys_warn(&format!("无法将消息交给 agent：{e}")) }
pub fn models_failed(e: &str) -> String { sys_warn(&format!("无法获取模型列表：{e}")) }
pub fn no_model_at(i: usize, cmd: &str) -> String { sys_warn(&format!("不存在第 {i} 个模型，请重新发送 /{cmd} 进行选择。")) }
pub fn name_needed(cmd: &str) -> String { format!("请在命令后写出名称，例如：/{cmd} 项目调研") }
pub const CHOOSE_FORK: &str = "请选择从哪条消息处分叉：";
/// A rate-limit window's length, e.g. 「5 小时」「7 天」.
pub fn window(mins: Option<i64>) -> String {
    match mins {
        Some(m) if m > 0 && m % 1440 == 0 => format!("{} 天", m / 1440),
        Some(m) if m > 0 && m % 60 == 0 => format!("{} 小时", m / 60),
        Some(m) if m > 0 => format!("{m} 分钟"),
        _ => String::new(),
    }
}
pub const NO_SESSIONS: &str = "没有找到其他会话。";
pub const CHOOSE_SESSION: &str = "请选择要恢复的会话：";
pub const QUIT: &str = "agent 进程已退出。下一条消息将恢复原会话。";
pub const NOTHING_TO_COPY: &str = "还没有可复制的回答。";
pub const EMPTY_RESULT: &str = "（无内容）";

/// A result from an agent, shown as indented key: value lines (for the commands that only display information).
pub fn show(v: &serde_json::Value) -> String {
    fn walk(v: &serde_json::Value, depth: usize, out: &mut String) {
        let pad = "  ".repeat(depth);
        match v {
            serde_json::Value::Object(m) => for (k, x) in m {
                if k.starts_with('_') || x.is_null() { continue; }
                if x.is_object() || x.is_array() { out.push_str(&format!("{pad}{k}：\n")); walk(x, depth + 1, out); }
                else { out.push_str(&format!("{pad}{k}：{}\n", scalar(x))); }
            },
            serde_json::Value::Array(a) => for x in a {
                if x.is_object() || x.is_array() { out.push_str(&format!("{pad}-\n")); walk(x, depth + 1, out); }
                else { out.push_str(&format!("{pad}- {}\n", scalar(x))); }
            },
            x => out.push_str(&format!("{pad}{}\n", scalar(x))),
        }
    }
    fn scalar(x: &serde_json::Value) -> String { x.as_str().map(String::from).unwrap_or_else(|| x.to_string()) }
    let mut out = String::new();
    walk(v, 0, &mut out);
    let out = out.trim_end().to_string();
    if out.is_empty() { EMPTY_RESULT.into() } else { out }
}
pub fn model_failed(e: &str) -> String { sys_warn(&format!("模型切换失败：{e}")) }
pub fn thinking_failed(e: &str) -> String { sys_warn(&format!("无法获取思考强度选项：{e}")) }
pub fn failed(e: &str) -> String { sys_warn(e) }
pub fn note(t: &str) -> String { sys_warn(t) }

pub fn file_kind(image: bool) -> &'static str { if image { "图片" } else { "文件" } }
pub fn file_saved(user: &str, kind: &str, path: &str) -> String { format!("[{user} 发送了一个{kind}，已保存至：{path}]") }
pub fn file_failed(user: &str, kind: &str, e: &str) -> String { format!("[{user} 发送了一个{kind}，但 exterior 未能下载：{e}]") }

// ---- connection status (会话 and 设置 pages) ----

pub const TG_ADOPTED: &str = "已接管群组中新建的话题";
pub const TG_CONNECTED: &str = "已连接";
pub const TG_NOT_SET: &str = "尚未设置 brief 地址和密钥，或尚未添加设备";
pub fn tg_adopt_failed(e: &str) -> String { format!("接管话题失败：{e}") }
pub fn tg_unreachable(e: &str) -> String { format!("无法连接 brief：{e}") }
pub fn global_ready(name: &str) -> String { format!("「{name}」话题已存在并已置顶") }
pub fn global_failed(name: &str, e: &str) -> String { format!("无法创建或置顶「{name}」话题：{e}") }

// ---- errors ----

pub const NO_DEVICE: &str = "尚未添加设备";
pub const BAD_KIND: &str = "agent 类型无效";
pub const NO_COMMANDS: &str = "未能获取 agent 的命令列表：agent 没有响应";
pub const NOT_RUNNING: &str = "agent 未在运行";
pub const AGENT_ERROR: &str = "agent 返回了错误，但未说明原因";
pub const MODEL_ERROR: &str = "模型返回了错误，但未说明原因";
pub const PI_REJECTED: &str = "pi 拒绝了该请求";
pub const CODEX_UNHANDLED: &str = "exterior 不处理该类请求";
pub const CODEX_ERROR: &str = "codex 返回了错误，但未说明原因";
pub const CODEX_NO_THREAD: &str = "codex 未返回会话编号";
pub const CODEX_NOT_READY: &str = "codex 尚未就绪";
pub const SET_MODEL_FAILED: &str = "agent 拒绝了模型切换，但未说明原因";
pub const NOT_SUPPORTED: &str = "该 agent 不支持此命令";
pub const BUILTIN_FAILED: &str = "命令执行失败，但 agent 未说明原因";
pub const NO_ROOT: &str = "设备未设置根目录";
pub const BRIEF_NOT_SET: &str = "brief 尚未设置";
pub const BAD_COMMIT: &str = "提交编号无效";
pub const PUSH_OK: &str = "推送检查通过";
pub const PUSHED: &str = "已推送";
pub const REVERTED: &str = "已撤回并推送";
pub const KEY_WRITTEN: &str = "已写入";

pub fn device_missing(d: &str) -> String { format!("设备「{d}」不存在") }
pub fn agent_missing(d: &str, a: &str) -> String { format!("设备「{d}」上没有名为「{a}」的 agent") }
pub fn no_response(secs: u64) -> String { format!("agent 在 {secs} 秒内没有响应") }
pub fn codex_start_failed(e: &str) -> String { format!("codex 启动失败：{e}") }
pub fn agy_start_failed(e: &str) -> String { format!("agy 启动失败：{e}") }
pub fn agy_resume_failed(id: &str, e: &str) -> String { format!("agy 无法续接对话 {id}（{e}），已开新对话") }
pub fn agy_model_set(v: &str) -> String { format!("已切换到 {v}，本话题之后都用它") }
pub fn agy_stopped_by(why: &str) -> String { format!("agy 结束了这一轮：{why}") }
pub const AGY_NO_SESSION: &str = "agy 未返回会话编号";
pub const AGY_NOT_READY: &str = "agy 尚未就绪";
pub fn model_unknown(agent: &str, v: &str) -> String { format!("{agent} 的模型列表中没有「{v}」") }
/// Whose request failed, for retry notices.
pub enum Source { Model, Api, Codex, Compaction }

pub fn retrying(src: Source, a: i64, max: i64, e: &str) -> String {
    // a turn the agent's own retries could not save is carried on by exterior (daemon: net_retry); a compaction is not
    let then = match (&src, max) { (Source::Compaction, _) => String::new(), (_, m) if m > 0 => format!("\n{m} 次都失败后由 exterior 接续，每秒一次。"),
        _ => "\n仍失败时由 exterior 接续，每秒一次。".into() };
    let who = match src { Source::Model => "模型", Source::Api => "接口", Source::Codex => "codex ", Source::Compaction => "上下文压缩" };
    if max > 0 { format!("{who}请求失败，正在进行第 {a}/{max} 次重试：{e}{then}") } else { format!("{who}请求失败，正在重试：{e}{then}") }
}
pub fn extension_error(e: &str) -> String { format!("pi 扩展出错：{e}") }
pub fn extension_notice(m: &str) -> String { format!("pi 扩展提示：{m}") }
pub fn dialog_cancelled(kind: &str, title: &str) -> String {
    let what = match kind { "select" => "选择", "confirm" => "确认", _ => "输入" };
    format!("pi 扩展请求你进行{what}：「{title}」。exterior 目前无法转交此类请求，已将其取消。")
}
pub fn resumed_after_user(m: &str) -> String { format!("（这条消息刚才处理到一半，被 Yao 的消息打断了，现在接着处理，已做完的部分不必重做。）\n\n{m}") }
pub fn rotating(from: &str, why: &str, to: &str) -> String { format!("{from} 的额度已用完（{why}），自动换到 {to} 继续。") }
pub fn exhausted_all(acct: &str, why: &str, left: Option<i64>) -> String {
    let when = left.filter(|l| *l > 0).map(|l| format!("最早约 {} 小时 {} 分钟后有账号恢复。", l / 3600, l % 3600 / 60)).unwrap_or_default();
    format!("{acct} 的额度已用完：{why}。备选账号也都没有余量了。{when}可以手动换一个账号继续当前会话，上一条消息会自动重发；也可以等额度重置。")
}
pub const QUOTA_CONTINUE: &str = "继续（上一轮因账号额度用完中断，exterior 已换账号，请接着做完）";
/// What exterior says to the agent to carry on a turn that a network error cut off.
pub const NET_CONTINUE: &str = "继续（上一轮因网络或服务错误中断，exterior 自动续上）";
pub fn net_retrying(n: u64, e: &str) -> String { format!("本轮因网络或服务错误中断（{e}），exterior 每秒自动续一次，已续 {n} 次。发 /exterior_stop 停止。") }
pub fn net_recovered(n: u64) -> String { format!("网络已恢复，exterior 自动续了 {n} 次后本轮正常结束。") }
pub fn net_given_up(n: u64) -> String { format!("已停止自动重试（共续 {n} 次）。") }
pub fn compaction_failed(e: &str) -> String { format!("上下文压缩失败：{e}") }
pub fn codex_request_declined(method: &str) -> String { format!("codex 发出了 exterior 不支持的请求（{method}），已拒绝。") }
pub fn mcp_failed(name: &str, e: &str) -> String { if e.is_empty() { format!("MCP 服务 {name} 启动失败") } else { format!("MCP 服务 {name} 启动失败：{e}") } }
pub fn auth_recovery(provider: &str, m: &str) -> String { format!("模型服务 {provider} 认证失效，正在恢复：{m}") }
pub fn auth_error(e: &str) -> String { format!("claude 登录状态出错：{e}") }
pub fn hook_failed(name: &str, e: &str) -> String { format!("hook {name} 执行失败：{e}") }
pub fn instructions_too_long(total: u64, limit: u64) -> String { format!("说明文件总长度为 {total} 字符，超过上限 {limit} 字符") }
pub fn tool_denied(tool: &str, why: &str) -> String { if why.is_empty() { format!("claude 拒绝调用工具 {tool}") } else { format!("claude 拒绝调用工具 {tool}（{why}）") } }
pub fn writes_lost(code: &str) -> String { format!("会话记录写入失败（{code}），部分记录已丢失") }
pub fn mirror_failed(e: &str) -> String { format!("会话记录同步失败：{e}") }
pub const REFUSED_NO_FALLBACK: &str = "模型拒绝了该请求，且没有可用的备用模型";
pub const CODEX_SYSTEM_ERROR: &str = "codex 会话出现系统错误";
pub fn result_error(subtype: &str) -> String {
    match subtype {
        "error_max_turns" => "已达到最大回合数".into(),
        "error_max_budget_usd" => "已达到费用上限".into(),
        "error_max_structured_output_retries" => "结构化输出的重试次数已用完".into(),
        "error_during_execution" => "执行过程中出错".into(),
        _ => AGENT_ERROR.into(),
    }
}
pub fn fallback(from: &str, to: &str) -> String { format!("模型已从 {from} 切换为 {to}") }
pub fn limit_reached(kind: &str, when: &str) -> String { format!("用量已达上限（{kind}）{when}") }
pub fn limit_near(kind: &str, pct: &str, when: &str) -> String { format!("用量接近上限（{kind}）{pct}{when}") }
pub fn resets_in(h: i64, m: i64) -> String { format!("，预计 {h} 小时 {m} 分钟后恢复") }
pub fn used_pct(p: f64) -> String { format!("，已使用 {p:.0}%") }
pub fn picked(command: &str, n: &str) -> String { format!("（{command} 选用了 {n}）") }
pub fn exit_code(code: Option<i32>, tail: &str) -> String {
    match code { Some(c) => format!("退出码 {c}：{tail}"), None => format!("进程被终止：{tail}") }
}
pub fn exec_failed(e: &str) -> String { format!("命令无法执行：{e}") }
pub fn timed_out(secs: u64) -> String { format!("执行超时（{secs} 秒）") }
pub fn download_failed(code: Option<i32>) -> String { format!("文件下载失败（curl 退出码 {code:?}）") }
pub fn read_failed(e: &str) -> String { format!("读取失败：{e}") }
pub fn prompt_unreadable(path: &str, e: &str) -> String { format!("无法读取启动说明 {path}：{e}") }
pub fn menu_set(n: usize) -> String { format!("已设置 {n} 条命令") }

/// Folder name for a topic whose title has no usable characters.
pub const UNNAMED_TOPIC: &str = "话题";
/// Stands for a session id in the example resume lines of the start text.
pub const ID_PLACEHOLDER: &str = "<编号>";
/// Sample values for the 启动说明 page.
pub const SAMPLE_TOPIC: &str = "示例话题";
pub const SAMPLE_TID: &str = "tgbot:编号";

pub const USAGE_SPAN: &str = "时间范围写成 5h、24h、7d 这样（数字加 m、h 或 d）";

#[cfg(test)]
mod mention_tests {
    use super::{help, mentioned};

    #[test]
    fn named_files() {
        let m = mentioned("图在 /Users/yao/a b/x.png 和 `/Users/yao/Polaris Aa/files/图 1.png`，报告见（/tmp/r.pdf）。\n\
                           源码 /Users/yao/src/main.rs、笔记 `NOTES.md`、网页 https://a.com/x/y.png 都不发。\n\
                           链接 [报告](file:///Users/yao/a%20b/r.pdf#L3) 和 [相对](out/c.jpg)，已发的 ![图](/tmp/s.png) 不重复。\n\
                           中文紧贴路径：结果在/tmp/z.svg。重复：/tmp/r.pdf\n\
                           ```\n/tmp/in-code.png\n```\n~/Desktop/d.PNG");
        assert_eq!(m, vec!["/Users/yao/Polaris Aa/files/图 1.png", "/tmp/r.pdf", "/Users/yao/a b/r.pdf", "out/c.jpg", "/tmp/z.svg", "~/Desktop/d.PNG"]);
    }

    #[test]
    fn no_paths() {
        assert!(mentioned("版本 0.9.57，3/5 完成，/model 切换，a/b.png 是相对的").is_empty());
    }

    #[test]
    fn help_text() {
        assert!(help("").contains("exterior topic open"));
        assert!(help("unwatch").starts_with("exterior watch"));
        assert!(help("nope").starts_with("没有命令"));
    }
}

pub const REJECT_USAGE: &str = "用法：exterior reject on <目标话题> [--allow <放行话题1,放行话题2>] [--new-guy <新负责人话题>] | exterior reject allow <目标话题> <放行话题> | exterior reject unallow <目标话题> <放行话题> | exterior reject off <目标话题> --approved-by-user | exterior reject status <目标话题>（每次只能写一个目标话题）";
pub const REJECT_NO_TARGET: &str = "必须写明一个目标话题名，例如：exterior reject status <目标话题>";
pub const REJECT_ALLOW_ARGS: &str = "用法：exterior reject allow|unallow <目标话题> <放行话题>（两个都要是现有话题的名字）";
pub const REJECT_LOCK_USER: &str = "--lock 只能由 Yao 本人在 Telegram 话题里用 /exterior_reject 设置";
pub const REJECT_NEEDS_APPROVAL: &str = "解除拒收必须先得到 Yao 明确允许；得到允许后加 --approved-by-user 再运行";
/// What the sender of a refused `exterior send` is told (Yao's words, 12-13).
pub fn rejected(owner: &str) -> String {
    let base = "对方Agent处于专注模式，拒绝接收消息，请自行决策";
    if owner.trim().is_empty() { base.to_string() } else { format!("{base}；请联系新负责人「{}」", owner.trim()) }
}
pub fn reject_locked(name: &str) -> String { format!("「{name}」的拒收已被 Yao 锁定，只有 Yao 本人能在 Telegram 用 /exterior_reject 修改或解除") }
pub fn reject_new_guy_failed(who: &str, e: &str) -> String { format!("新负责人话题「{who}」不存在，自动新建失败：{e}；拒收没有开启") }
pub fn reject_not_on(name: &str) -> String { format!("「{name}」没有开启拒收") }
/// `exterior reject status` (and what on, allow and unallow say).
pub fn reject_status(name: &str, r: Option<&serde_json::Value>) -> String {
    let Some(r) = r else { return format!("「{name}」没有开启拒收，消息照常接收。") };
    let allow: Vec<&str> = r["allow"].as_array().into_iter().flatten().filter_map(|e| e[1].as_str()).collect();
    let owner = r["owner"].as_str().filter(|o| !o.is_empty()).map(|o| format!("「{o}」")).unwrap_or_else(|| "无".into());
    format!("「{name}」拒收中（自 {} 起，{}）：其他话题的消息、盯群消息和定时消息都不送达，Yao 本人的消息照常送达。\n白名单：{}\n新负责人：{owner}\n已拦截：{} 条\n解除须先得到 Yao 明确允许：exterior reject off {name} --approved-by-user",
        crate::web::fmt_time(r["since"].as_u64().unwrap_or(0)), if r["lock"] == true { "Yao 已锁定" } else { "未锁定" },
        if allow.is_empty() { "无".to_string() } else { allow.join("、") }, r["count"].as_u64().unwrap_or(0))
}
pub fn reject_off(name: &str, old: &serde_json::Value) -> String {
    format!("「{name}」已关闭拒收，恢复接收。拒收期间共拦截 {} 条。", old["count"].as_u64().unwrap_or(0))
}
