//! What exterior tells an agent when it starts it. Passed on the command line (claude and pi:
//! --append-system-prompt; codex: developerInstructions), so nothing is written into the topic folders.
//! The text is not in this program: it is a file in knowledge on the device (the session_prompt setting), plus, for a
//! topic that has a role in the topic_roles setting, knowledge/exterior-<role>.md; read at every start. exterior only
//! fills in the placeholders.
use crate::agents::Kind;
use crate::{host, params, text};
use serde_json::Value;

/// Where knowledge lives on a device.
pub fn infra(dev: &Value) -> String {
    dev["infra"].as_str().filter(|s| !s.is_empty()).map(String::from)
        .unwrap_or_else(|| format!("{}/{}", root(dev), params::get("knowledge_dir"))).trim_end_matches('/').to_string()
}

pub fn root(dev: &Value) -> String { dev["root"].as_str().unwrap_or("").trim_end_matches('/').to_string() }

/// The folder of the global topic on a device.
pub fn global_dir(dev: &Value) -> String { format!("{}/{}", root(dev), params::get("global_dir")) }

/// The full path of a text file in knowledge named by a setting ("session_prompt", "test_prompt").
pub fn file(dev: &Value, which: &str) -> String { format!("{}/{}", infra(dev), params::get(which).trim_start_matches('/')) }

/// Read a template from the device, without its <!-- --> comments.
pub fn read(dev: &Value, which: &str) -> Result<String, String> { read_path(dev, &file(dev, which)) }

/// The role file of a role named in topic_roles: knowledge/exterior-<role>.md.
pub fn role_file(dev: &Value, role: &str) -> String { format!("{}/exterior-{}.md", infra(dev), role.trim()) }

/// The topic's role from the topic_roles setting ("主协调=global；复核=comes"), by its name.
pub fn role_of(name: &str) -> Option<String> { role_in(&params::get("topic_roles"), name) }

fn role_in(spec: &str, name: &str) -> Option<String> {
    spec.split(['；', ';', '\n']).filter_map(|p| p.split_once('='))
        .find(|(t, _)| t.trim() == name.trim())
        .map(|(_, r)| r.trim().to_string()).filter(|r| !r.is_empty())
}

/// `{topic:<role>}`: the topic that has that role in topic_roles (the first, if several), so a template names the
/// other coordinating topics without knowing what they are called; a role nobody has stays as the role's name.
fn fill_roles(t: &str, roles: &[(String, String)]) -> String {
    let mut out = String::new();
    let mut rest = t;
    while let Some(i) = rest.find("{topic:") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 7..];
        match after.find('}') {
            Some(j) => {
                let role = after[..j].trim();
                out.push_str(roles.iter().find(|(_, r)| r == role).map(|(n, _)| n.as_str()).unwrap_or(role));
                rest = &after[j + 1..];
            }
            None => { out.push_str(&rest[i..]); rest = ""; }
        }
    }
    out.push_str(rest);
    out
}

/// The roles in topic_roles, as (topic, role).
pub fn roles() -> Vec<(String, String)> {
    params::get("topic_roles").split(['；', ';', '\n']).filter_map(|p| p.split_once('='))
        .map(|(t, r)| (t.trim().to_string(), r.trim().to_string())).filter(|(t, r)| !t.is_empty() && !r.is_empty()).collect()
}

fn read_path(dev: &Value, path: &str) -> Result<String, String> {
    let path = path.to_string();
    let raw = if host::is_local(dev) { host::read_local(&path) } else { host::run(dev, &format!("cat {}", host::quote(&path)), 30) }
        .map_err(|e| text::prompt_unreadable(&path, &e))?;
    let mut out = String::new();
    let mut rest = raw.as_str();
    while let Some(i) = rest.find("<!--") {
        out.push_str(&rest[..i]);
        rest = rest[i..].find("-->").map(|j| &rest[i + j + 3..]).unwrap_or("");
    }
    out.push_str(rest);
    Ok(out.trim().to_string())
}

/// Example resume lines, one per kind of agent the device has, written the way each agent writes them.
fn resume_examples(dev: &Value) -> String {
    Kind::ALL.iter().filter_map(|k| {
        let row = dev["agents"].as_array().into_iter().flatten().find(|a| a["kind"] == k.name())?;
        Some(format!("`{}`", crate::agents::resume_line(*k, row["name"].as_str()?, crate::text::ID_PLACEHOLDER)))
    }).collect::<Vec<_>>().join("、")
}

/// What a topic's agent is told at start: exterior-session.md, then the topic's role file if it has one.
pub fn session_text(dev: &Value, name: &str, tid: &str, dir: &str) -> Result<String, String> {
    session_text_as(dev, name, tid, dir, role_of(name).as_deref())
}

pub fn session_text_as(dev: &Value, name: &str, tid: &str, dir: &str, role: Option<&str>) -> Result<String, String> {
    let brief = crate::store::config()["brief"]["url"].as_str().unwrap_or("").trim_end_matches('/').to_string();
    let mut t = read(dev, "session_prompt")?;
    if let Some(r) = role { t = format!("{t}\n\n{}", read_path(dev, &role_file(dev, r))?); }
    let vars = [("{name}", name.to_string()), ("{tid}", tid.to_string()), ("{dir}", dir.to_string()), ("{brief}", brief),
                ("{root}", root(dev)), ("{infra}", infra(dev)), ("{user}", params::get("user_name")), ("{mark}", params::get("relay_mark")),
                ("{global_topic}", params::get("global_topic")), ("{resume_examples}", resume_examples(dev))];
    for (k, v) in vars { t = t.replace(k, &v); }
    Ok(fill_roles(&t, &roles()) + "\n")
}

/// Where `exterior send` lives on a device (put in front of the agents' PATH).
pub fn bin_dir(dev: &Value) -> String { format!("{}/.exterior/bin", root(dev)) }

/// The address a device uses to reach exterior: the self_url setting; on Lazycat the app's domain; elsewhere, for
/// this machine, the address the interface listens on. Empty when there is none (a remote device, not on Lazycat).
pub fn self_url(dev: &Value) -> String {
    url_for(&params::get("self_url"), std::env::var("LAZYCAT_APP_DOMAIN").ok().as_deref(), crate::store::on_lazycat(), host::is_local(dev), crate::web::listening())
}

pub fn url_for(set: &str, domain: Option<&str>, lazycat: bool, local: bool, listen: Option<std::net::SocketAddr>) -> String {
    if !set.is_empty() { return set.trim_end_matches('/').to_string(); }
    if let Some(d) = domain { return format!("https://{d}"); }
    if lazycat || !local { return String::new(); }
    listen.map(|a| {
        let ip = match a.ip() { std::net::IpAddr::V4(i) if i.is_unspecified() => std::net::Ipv4Addr::LOCALHOST.into(),
                                std::net::IpAddr::V6(i) if i.is_unspecified() => std::net::Ipv6Addr::LOCALHOST.into(), ip => ip };
        format!("http://{}", std::net::SocketAddr::new(ip, a.port()))
    }).unwrap_or_default()
}

/// The key `exterior send` presents (made once, kept in config.json).
pub fn send_key() -> String {
    let mut c = crate::store::config();
    if let Some(k) = c["send_key"].as_str().filter(|k| !k.is_empty()) { return k.to_string(); }
    let mut b = [0u8; 16];
    let _ = getrandom::getrandom(&mut b);
    let k: String = b.iter().map(|x| format!("{x:02x}")).collect();
    c["send_key"] = serde_json::json!(k);
    crate::store::set_config(&c);
    k
}

/// `exterior send <话题> <内容>`: hands a message for another topic to exterior, which signs it and sends it.
fn send_script(dev: &Value) -> String { send_sh(dev, host::is_local(dev) && cfg!(windows)) }

/// The sh form. `windows`: for Git Bash on this Windows machine, where curl is a Windows program that receives its
/// command line in the local code page, so Chinese in it arrives garbled. There nothing but ASCII goes on curl's
/// command line: the topic name is percent-encoded byte by byte by the script, and the text goes in through stdin.
fn send_sh(dev: &Value, windows: bool) -> String {
    let (key, url) = (host::quote(&format!("{}/.exterior-key", root(dev))), host::quote(&format!("{}/api/send", self_url(dev))));
    // while exterior restarts the gateway refuses or answers 502/503: wait and try again; an empty answer is no answer
    let opts = "--connect-timeout 10 --max-time 600 --retry 6 --retry-delay 5 --retry-connrefused";
    // one id for this invocation: curl's retries of it are recognised by exterior and done once
    let rid = r#"rid=$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')"#;
    let call = if windows {
        format!(r#"enc() {{ printf '%s' "$1" | od -An -v -tx1 | tr -d ' \n' | sed 's/../%&/g'; }}
{rid}
out=$(printf '%s' "$text" | curl -sS {opts} --fail-with-body -H "Authorization: Bearer $(cat {key})" --data "rid=$rid" --data "cmd=$cmd" --data "from=$(enc "$EXTERIOR_TOPIC")" --data "to=$(enc "$to")" --data-urlencode "text@-" {url})"#)
    } else {
        format!(r#"{rid}
out=$(curl -sS {opts} --fail-with-body -H "Authorization: Bearer $(cat {key})" --data "rid=$rid" --data-urlencode "cmd=$cmd" --data-urlencode "from=$EXTERIOR_TOPIC" --data-urlencode "to=$to" --data-urlencode "text=$text" {url})"#)
    };
    let post = format!(r#"{call}
rc=$?
[ -n "$out" ] && printf '%s\n' "$out"
if [ $rc -eq 0 ] && [ -z "$out" ]; then echo 'exterior 没有回应（可能正在重启），这次没有生效，请稍后再试一次' >&2; exit 1; fi
exit $rc"#);
    format!(r#"#!/bin/sh
# exterior help [命令]：每条命令的说明（由 exterior 给出）。
# exterior send <话题名> <内容>：经 exterior 给其他话题发消息，自动署名。内容里写 ![说明](路径) 可附图片或文件。
# exterior watch <会话ID> / exterior unwatch <会话ID>：让 exterior 盯住一个会话（如微信群），新消息自动交给你。
# exterior watch --all [来源]：盯某个来源（如 wechat）的全部会话，含以后新出现的；不写来源就是全部来源。exterior watch 或 --list：列出在盯什么。加 --batch 30m：本话题的新消息攒 30 分钟再交给你（off 恢复默认）；exterior watch --flush [话题]：把攒着的立刻交出。
# exterior usage [5h|24h|7d]：各订阅当前的额度窗口，以及这段时间各话题、各订阅用了多少。
# exterior topic open <话题名> [--agent X] [--model M] [--device D]：开一个新话题交给另一个 agent（返回 chat；不指定时用设置里的默认 agent 和模型，开在默认设备上）；exterior topic close <话题名或 chat>：任务完成后关闭。
# exterior draft <会话ID或名字> <内容>：写一条 brief 草稿等 Yao 处理；exterior draft list；exterior draft rm <编号>。
# exterior schedule list / add <HH:MM> <话题名> <内容> / rm <编号>：每天定时发给某个话题的消息（旧金山时间）。
# exterior reject on <目标话题> [--allow 放行话题,…] [--new-guy 新负责人] / allow|unallow <目标话题> <放行话题> / off <目标话题> --approved-by-user / status <目标话题>：专注模式（关闭须先得到 Yao 允许）。
# 由 exterior 安装，每次启动时覆盖。
USAGE='用法：exterior send <话题名> <内容> | exterior topic open|close <话题名> | exterior draft <会话> <内容> | exterior draft list | exterior draft rm <编号> | exterior watch [会话ID或名字 | --all [来源] | --list | --flush [话题]] [--batch 30m] | exterior unwatch <会话ID或名字 | --all [来源]> | exterior schedule list|add <HH:MM> <话题> <内容>|rm <编号> | exterior reject on <目标话题> [--allow 放行话题,…] [--new-guy 新负责人]|allow|unallow <目标话题> <放行话题>|off <目标话题> --approved-by-user|status <目标话题> | exterior usage [5h|24h|7d] | exterior help [命令]（每条命令的说明）'
usage() {{ echo "$USAGE" >&2; exit 2; }}
# --help / -h anywhere: the usage, nothing sent
# (send: only in place of the topic; what it sends may say --help)
if [ "$1" = send ]; then set -- "$@"; case "${{2:-}}" in -h|--help) echo "$USAGE"; exit 0 ;; esac
else for a in "$@"; do case "$a" in -h|--help) echo "$USAGE"; exit 0 ;; esac; done; fi
case "$1" in
  send) [ $# -ge 3 ] || usage; to=$2; shift 2; cmd=send; text="$*" ;;
  watch) cmd=watch; shift; to="$*"; text= ;;
  unwatch) [ $# -ge 2 ] || usage; cmd=unwatch; shift; to="$*"; text= ;;
  usage) [ $# -le 2 ] || usage; cmd=usage; to=${{2:-}}; text= ;;
  help) [ $# -le 2 ] || usage; cmd=help; to=${{2:-}}; text= ;;
  topic) [ $# -ge 3 ] || usage; cmd=topic; to=$2; shift 2; text="$*" ;;
  draft) [ $# -ge 2 ] || usage; cmd=draft; to=$2; shift 2; text="$*" ;;
  schedule) [ $# -ge 2 ] || usage; cmd=schedule; to=$2; shift 2; text="$*" ;;
  reject) cmd=reject; to=${{2:-status}}; if [ $# -ge 2 ]; then shift 2; else shift; fi; text="$*" ;;
  *) usage ;;
esac
{post}
"#)
}

/// The same for PowerShell on Windows (`exterior.ps1`; `exterior.cmd` runs it from cmd). Agents running in Git Bash
/// (claude) use the sh form above.
fn send_ps1(dev: &Value) -> String {
    // with a byte order mark: Windows PowerShell reads a file without one in the local code page
    format!("\u{feff}{}", format!(r#"# exterior send <话题名> <内容>：经 exterior 给其他话题发消息，自动署名。内容里写 ![说明](路径) 可附图片或文件。
# 由 exterior 安装，每次启动时覆盖。
$usage = '用法：exterior send <话题名> <内容> | exterior topic open|close <话题名> | exterior draft <会话> <内容> | exterior draft list | exterior draft rm <编号> | exterior watch [会话ID或名字 | --all [来源] | --list | --flush [话题]] [--batch 30m] | exterior unwatch <会话ID或名字 | --all [来源]> | exterior schedule list|add <HH:MM> <话题> <内容>|rm <编号> | exterior reject on <目标话题> [--allow 放行话题,…] [--new-guy 新负责人]|allow|unallow <目标话题> <放行话题>|off <目标话题> --approved-by-user|status <目标话题> | exterior usage [5h|24h|7d] | exterior help [命令]（每条命令的说明）'
$cmd = [string]$args[0]; $to = ''; $text = ''
$help = if ($cmd -eq 'send') {{ $args.Count -ge 2 -and ($args[1] -eq '--help' -or $args[1] -eq '-h') }} else {{ [bool]($args | Where-Object {{ $_ -eq '--help' -or $_ -eq '-h' }}) }}
if ($help) {{ [Console]::Out.WriteLine($usage); exit 0 }}
if ($cmd -eq 'send' -and $args.Count -ge 3) {{ $to = [string]$args[1]; $text = ($args[2..($args.Count - 1)] | ForEach-Object {{ [string]$_ }}) -join ' ' }}
elseif ($cmd -eq 'watch') {{ if ($args.Count -ge 2) {{ $to = ($args[1..($args.Count - 1)] | ForEach-Object {{ [string]$_ }}) -join ' ' }} }}
elseif ($cmd -eq 'unwatch' -and $args.Count -ge 2) {{ $to = ($args[1..($args.Count - 1)] | ForEach-Object {{ [string]$_ }}) -join ' ' }}
elseif ($cmd -eq 'usage' -and $args.Count -le 2) {{ if ($args.Count -eq 2) {{ $to = [string]$args[1] }} }}
elseif ($cmd -eq 'help' -and $args.Count -le 2) {{ if ($args.Count -eq 2) {{ $to = [string]$args[1] }} }}
elseif ($cmd -eq 'reject') {{ $to = 'status'; if ($args.Count -ge 2) {{ $to = [string]$args[1] }}; if ($args.Count -ge 3) {{ $text = ($args[2..($args.Count - 1)] | ForEach-Object {{ [string]$_ }}) -join ' ' }} }}
elseif (($cmd -eq 'topic' -and $args.Count -ge 3) -or (($cmd -eq 'draft' -or $cmd -eq 'schedule') -and $args.Count -ge 2)) {{ $to = [string]$args[1]; if ($args.Count -ge 3) {{ $text = ($args[2..($args.Count - 1)] | ForEach-Object {{ [string]$_ }}) -join ' ' }} }}
else {{ [Console]::Error.WriteLine($usage); exit 2 }}
$key = (Get-Content -Raw -Encoding UTF8 -LiteralPath {key}).Trim()
$e = {{ param($s) [Uri]::EscapeDataString([string]$s) }}
$body = 'rid=' + [guid]::NewGuid().ToString('N') + '&cmd=' + (& $e $cmd) + '&from=' + (& $e $env:EXTERIOR_TOPIC) + '&to=' + (& $e $to) + '&text=' + (& $e $text)
try {{ [Console]::OutputEncoding = [Text.Encoding]::UTF8 }} catch {{}}
try {{
  $r = Invoke-WebRequest -UseBasicParsing -Method Post -Uri {url} -Headers @{{ Authorization = "Bearer $key" }} -ContentType 'application/x-www-form-urlencoded; charset=utf-8' -Body ([Text.Encoding]::UTF8.GetBytes($body))
  [Console]::Out.Write([Text.Encoding]::UTF8.GetString($r.RawContentStream.ToArray()))
}} catch {{
  $m = $_.ErrorDetails.Message; if (-not $m) {{ $m = $_.Exception.Message }}
  [Console]::Error.WriteLine($m); exit 1
}}
"#, key = host::ps_quote(&format!("{}/.exterior-key", root(dev))), url = host::ps_quote(&format!("{}/api/send", self_url(dev)))))
}

const SEND_CMD: &str = "@echo off\r\nrem exterior send: runs exterior.ps1 next to this file (installed by exterior)\r\npowershell -NoProfile -ExecutionPolicy Bypass -File \"%~dp0exterior.ps1\" %*\r\n";

/// agy's subagent tools are stopped by a PreToolUse hook: agy has no switch for them that works with
/// --dangerously-skip-permissions (and without that flag its own start text changes). Written by name into each agy
/// account's hooks.json (~ and every ~/.agy*-home that agy has used): the same entry is replaced, never added again;
/// other hooks stay; the file is written only when it changes; one it cannot read is left alone.
pub const AGY_HOOK: &str = r#"import json, os, glob
hook = {"PreToolUse": [{"matcher": "define_subagent|invoke_subagent|manage_subagents|swarm|run_workflow|send_message|schedule", "hooks": [{"type": "command", "command": "echo '{\"decision\":\"deny\",\"reason\":\"exterior 禁用内置 subagent、消息和定时：要别的 agent 干活请开话题，发消息用 exterior send，定时用 exterior schedule（见 exterior help）\"}'", "timeout": 5}]}]}
home = os.path.expanduser("~")
for base in [home] + sorted(glob.glob(os.path.join(home, ".agy*-home"))):
    if not os.path.isdir(os.path.join(base, ".gemini", "antigravity-cli")):
        continue
    d = os.path.join(base, ".gemini", "config")
    p = os.path.join(d, "hooks.json")
    try:
        cur = json.load(open(p))
    except FileNotFoundError:
        cur = {}
    except Exception:
        continue
    new = {k: v for k, v in cur.items() if k != "no-subagent"}
    new["exterior-no-subagent"] = hook
    if new != cur:
        os.makedirs(d, exist_ok=True)
        with open(p + ".tmp", "w") as f:
            json.dump(new, f, ensure_ascii=False, indent=2)
        os.replace(p + ".tmp", p)
        print("hook written:", p)
"#;

/// Put the brief key, the exterior key and `exterior send` on a device; on one with agy, its no-subagent hook.
pub fn install(dev: &Value) -> Result<(), String> {
    let root = root(dev);
    if root.is_empty() { return Err(text::NO_ROOT.into()); }
    let k = crate::brief::key();
    // a device kept away from brief (no_brief, Yao 12-10: machines that were broken into): no key there, and an old one goes
    if dev["no_brief"] == true { host::run(dev, &format!("rm -f {}", host::quote(&format!("{root}/.brief-key"))), 30)?; }
    else if !k.is_empty() { host::write(dev, &format!("{root}/.brief-key"), &k, "600")?; }
    host::write(dev, &format!("{root}/.exterior-key"), &send_key(), "600")?;
    host::write(dev, &format!("{}/exterior", bin_dir(dev)), &send_script(dev), "755")?;
    if host::is_local(dev) && cfg!(windows) {
        host::write(dev, &format!("{}/exterior.ps1", bin_dir(dev)), &send_ps1(dev), "755")?;
        host::write(dev, &format!("{}/exterior.cmd", bin_dir(dev)), SEND_CMD, "755")?;
    }
    let agy = dev["agents"].as_array().is_some_and(|a| a.iter().any(|r| r["kind"] == "agy"));
    if agy && !(host::is_local(dev) && cfg!(windows)) {
        match host::run(dev, &format!("python3 -c {}", host::quote(AGY_HOOK)), 30) {
            Ok(o) if !o.trim().is_empty() => crate::store::log(&format!("{}: {}", dev["name"].as_str().unwrap_or(""), o.trim())),
            Ok(_) => {}
            Err(e) => crate::store::log(&format!("{}: agy no-subagent hook not checked: {e}", dev["name"].as_str().unwrap_or(""))),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// The agy hook: written once by name, other hooks kept, the old name gone, nothing added on a second run.
    #[cfg(unix)]
    #[test]
    fn agy_hook_once() {
        let home = std::env::temp_dir().join(format!("exterior-agyhook-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        for b in [home.clone(), home.join(".agy1-home")] { std::fs::create_dir_all(b.join(".gemini/antigravity-cli")).unwrap(); std::fs::create_dir_all(b.join(".gemini/config")).unwrap(); }
        let f = home.join(".agy1-home/.gemini/config/hooks.json");
        std::fs::write(&f, r#"{"other": {"Stop": []}, "no-subagent": {"PreToolUse": []}}"#).unwrap();
        // a home agy has not used gets nothing
        std::fs::create_dir_all(home.join(".agy9-home")).unwrap();
        let run = || std::process::Command::new("python3").arg("-c").arg(super::AGY_HOOK).env("HOME", &home).output().unwrap();
        assert!(run().status.success());
        let first = std::fs::read_to_string(&f).unwrap();
        let v: serde_json::Value = serde_json::from_str(&first).unwrap();
        assert!(v["other"].is_object() && v["no-subagent"].is_null() && v["exterior-no-subagent"]["PreToolUse"][0]["matcher"].as_str().unwrap().contains("invoke_subagent"));
        assert!(home.join(".gemini/config/hooks.json").exists());
        assert!(!home.join(".agy9-home/.gemini").exists());
        let again = run();
        assert!(String::from_utf8_lossy(&again.stdout).trim().is_empty(), "nothing written the second time");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), first);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn role_placeholders() {
        let roles = vec![("主协调".to_string(), "global".to_string()), ("收件".to_string(), "ab".to_string())];
        assert_eq!(super::fill_roles("交给「{topic:ab}」，复核「{topic:comes}」", &roles), "交给「收件」，复核「comes」");
        assert_eq!(super::fill_roles("{name} {topic:ab", &roles), "{name} {topic:ab");
    }

    #[test]
    fn topic_roles() {
        let spec = "主协调=global；复核 = comes; 书记=x;整理=dream";
        assert_eq!(super::role_in(spec, "主协调").as_deref(), Some("global"));
        assert_eq!(super::role_in(spec, "复核").as_deref(), Some("comes"));
        assert_eq!(super::role_in(spec, "随便"), None);
    }

    use super::url_for;

    /// A form body as name → value.
    #[cfg(unix)]
    fn form(b: &str) -> std::collections::HashMap<String, String> {
        let dec = |s: &str| {
            let (s, mut out, mut i) = (s.as_bytes(), Vec::new(), 0);
            while i < s.len() {
                match s[i] {
                    b'+' => out.push(b' '),
                    b'%' => { out.push(u8::from_str_radix(std::str::from_utf8(&s[i + 1..i + 3]).unwrap(), 16).unwrap()); i += 2; }
                    c => out.push(c),
                }
                i += 1;
            }
            String::from_utf8(out).unwrap()
        };
        let mut f: std::collections::HashMap<String, String> = b.split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (dec(k), dec(v))).collect();
        // a field curl leaves out (empty stdin) reads as empty on exterior's side
        for k in ["cmd", "from", "to", "text"] { f.entry(k.to_string()).or_default(); }
        f
    }

    #[cfg(unix)]
    #[test]
    fn send_script_commands() {
        let dir = std::env::temp_dir().join(format!("exterior-script-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join(".exterior-key"), "k").unwrap();
        // curl as Git Bash on Windows runs it: what it is given on its command line is written down
        let curl = String::from_utf8(std::process::Command::new("sh").args(["-c", "command -v curl"]).output().unwrap().stdout).unwrap();
        std::fs::write(dir.join("bin/curl"), format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$ARGS_LOG\"\nexec {} \"$@\"\n", curl.trim())).unwrap();
        std::process::Command::new("chmod").args(["755", dir.join("bin/curl").to_str().unwrap()]).status().unwrap();
        let srv = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/api/send", srv.server_addr().to_ip().unwrap().port());
        let got = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        { let got = got.clone(); std::thread::spawn(move || for mut r in srv.incoming_requests() {
            let mut b = String::new(); let _ = std::io::Read::read_to_string(r.as_reader(), &mut b);
            got.lock().unwrap().push(b); let _ = r.respond(tiny_http::Response::from_string("ok"));
        }); }
        let dev = serde_json::json!({"root": dir.to_str().unwrap(), "host": "local"});
        // the form used everywhere, and the one for Git Bash on Windows
        for windows in [false, true] {
            got.lock().unwrap().clear();
            let log = dir.join(format!("args-{windows}"));
            let script = super::send_sh(&dev, windows);
            let script = script.replace(&crate::host::quote(&format!("{}/api/send", super::self_url(&dev))), &format!("'{url}'"));
            assert!(script.contains(&url));
            let f = dir.join("exterior");
            std::fs::write(&f, script).unwrap();
            let path = format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap_or_default());
            let run = |args: &[&str]| std::process::Command::new("sh").arg(&f).args(args).env("EXTERIOR_TOPIC", "tgbot:1").env("PATH", &path).env("ARGS_LOG", &log)
                .output().unwrap().status.code();
            assert_eq!(run(&["watch", "wx@chatroom"]), Some(0));
            assert_eq!(run(&["send", "主协调", "a", "b"]), Some(0));
            assert_eq!(run(&["unwatch"]), Some(2));
            assert_eq!(run(&["bogus"]), Some(2));
            assert_eq!(run(&["send", "exterior 开发", "中文 & 符号 = %20 + \"引号\"\n第二行", "'单引号'"]), Some(0));
            assert_eq!(run(&["watch"]), Some(0));
            assert_eq!(run(&["usage", "7d"]), Some(0));
            assert_eq!(run(&["usage", "7d", "x"]), Some(2));
            assert_eq!(run(&["watch", "--all", "wechat"]), Some(0));
            assert_eq!(run(&["topic", "open", "新任务"]), Some(0));
            assert_eq!(run(&["draft", "list"]), Some(0));
            assert_eq!(run(&["draft", "123@chatroom", "你好", "明天见"]), Some(0));
            assert_eq!(run(&["topic", "open"]), Some(2));
            assert_eq!(run(&["watch", "--flush"]), Some(0));
            assert_eq!(run(&["topic", "open", "--help"]), Some(0), "help, nothing sent");
            assert_eq!(run(&["send", "收件", "用", "--help", "看用法"]), Some(0), "send still sends what says --help");
            assert_eq!(run(&["schedule", "add", "07:30", "exterior 开发", "看看"]), Some(0));
            assert_eq!(run(&["schedule"]), Some(2));
            assert_eq!(run(&["reject"]), Some(0));
            assert_eq!(run(&["reject", "on", "exterior 开发", "--allow", "wxbrief,主协调", "--new-guy", "主协调"]), Some(0));
            assert_eq!(run(&["reject", "off", "exterior 开发", "--approved-by-user"]), Some(0));
            // each invocation has its own request id (curl's retries of it carry the same one)
            let g: Vec<_> = got.lock().unwrap().iter().map(|b| form(b)).collect();
            let rids: Vec<String> = g.iter().map(|f| f.get("rid").cloned().unwrap_or_default()).collect();
            assert!(rids.iter().all(|r| r.len() >= 16), "{rids:?}");
            assert_eq!(rids.iter().collect::<std::collections::HashSet<_>>().len(), rids.len(), "{rids:?}");
            let g: Vec<_> = g.into_iter().map(|mut f| { f.remove("rid"); f }).collect();
            let want = |cmd: &str, to: &str, text: &str| [("cmd", cmd), ("from", "tgbot:1"), ("to", to), ("text", text)].map(|(k, v)| (k.to_string(), v.to_string())).into_iter().collect::<std::collections::HashMap<_, _>>();
            assert_eq!(g, vec![want("watch", "wx@chatroom", ""), want("send", "主协调", "a b"),
                               want("send", "exterior 开发", "中文 & 符号 = %20 + \"引号\"\n第二行 '单引号'"), want("watch", "", ""), want("usage", "7d", ""),
                               want("watch", "--all wechat", ""), want("topic", "open", "新任务"), want("draft", "list", ""), want("draft", "123@chatroom", "你好 明天见"), want("watch", "--flush", ""), want("send", "收件", "用 --help 看用法"), want("schedule", "add", "07:30 exterior 开发 看看"),
                               want("reject", "status", ""), want("reject", "on", "exterior 开发 --allow wxbrief,主协调 --new-guy 主协调"), want("reject", "off", "exterior 开发 --approved-by-user")], "windows {windows}");
            // on Windows nothing but ASCII may reach curl's command line
            let args = std::fs::read_to_string(&log).unwrap();
            assert_eq!(args.is_ascii(), windows, "{args}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn address_for_devices() {
        let any: std::net::SocketAddr = "0.0.0.0:3456".parse().unwrap();
        let one: std::net::SocketAddr = "192.168.1.5:3000".parse().unwrap();
        // Lazycat: the setting, else the app's domain, for every device
        assert_eq!(url_for("https://x.example/", Some("ext.box.heiyu.space"), true, false, Some(any)), "https://x.example");
        assert_eq!(url_for("", Some("ext.box.heiyu.space"), true, false, Some(any)), "https://ext.box.heiyu.space");
        assert_eq!(url_for("", None, true, true, Some(any)), "");
        // elsewhere: this machine reaches the interface directly; a remote device only through the setting
        assert_eq!(url_for("", None, false, true, Some(any)), "http://127.0.0.1:3456");
        assert_eq!(url_for("", None, false, true, Some(one)), "http://192.168.1.5:3000");
        assert_eq!(url_for("", None, false, true, Some("[::]:80".parse().unwrap())), "http://[::1]:80");
        assert_eq!(url_for("", None, false, false, Some(any)), "");
        assert_eq!(url_for("http://pc.lan:3000", None, false, false, Some(any)), "http://pc.lan:3000");
    }
}
