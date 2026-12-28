//! 仅在用户请求时采样。参数和连接地址只在本地解析，不进入结果或日志。
use crate::metrics;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Debug, Default)]
pub(crate) struct Sample {
    pub(crate) pid: u32,
    pub(crate) members: Vec<(u32, u64)>,
    pub(crate) start: u64,
    pub(crate) parent: u32,
    pub(crate) responsible: Option<u32>,
    pub(crate) owner: Option<String>,
    pub(crate) name: String,
    pub(crate) exe: PathBuf,
    pub(crate) mem_bytes: u64,
    pub(crate) cpu_ns: u64,
    pub(crate) kind: &'static str,
    pub(crate) disabled: bool,
    pub(crate) duplicate: bool,
    pub(crate) detached_stdio: bool,
    pub(crate) protected: bool,
    pub(crate) connected: Option<bool>,
    pub(crate) ports: Vec<u16>,
}

pub(crate) fn user_process(pid: u32) -> Option<(u64, u32)> {
    if !(2..=i32::MAX as u32).contains(&pid) {
        return None;
    }
    let info = metrics::process_info(pid)?;
    // SAFETY: getuid 不接收参数。排除其他用户、提权进程、系统服务。
    let uid = unsafe { libc::getuid() };
    let start = info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec;
    (uid != 0 && info.pbi_uid == uid && info.pbi_ruid == uid && info.pbi_svuid == uid && info.pbi_pid == pid && start > 0)
        .then_some((start, info.pbi_ppid))
}

pub(crate) fn identity(pid: u32) -> Option<(u64, PathBuf)> {
    let (start, _) = user_process(pid)?;
    let exe = metrics::kernel_path(pid)?;
    (user_process(pid)?.0 == start).then_some((start, exe))
}

// KERN_PROCARGS2: argc、可执行文件、零填充、argv、环境。绝不能把环境变量当作参数。
pub(crate) fn argv(bytes: &[u8]) -> Option<Vec<&str>> {
    let argc = i32::from_ne_bytes(bytes.get(..4)?.try_into().ok()?);
    if !(1..=4096).contains(&argc) {
        return None;
    }
    let mut fields = bytes[4..].split(|b| *b == 0).skip(1).skip_while(|f| f.is_empty());
    (0..argc).map(|_| std::str::from_utf8(fields.next()?).ok()).collect()
}

fn sensitive(name: &str) -> bool {
    let s = name.to_ascii_lowercase();
    matches!(
        s.as_str(),
        "code"
            | "xcode"
            | "cursor"
            | "windsurf"
            | "zed"
            | "idea"
            | "webstorm"
            | "pycharm"
            | "terminal"
            | "iterm2"
            | "warp"
            | "ghostty"
            | "chatgpt"
            | "mihomo"
            | "sing-box"
            | "surge"
            | "rust-analyzer"
            | "sourcekit-lsp"
            | "gopls"
            | "clangd"
            | "tsserver.js"
            | "pylsp"
            | "opencode"
            | "claude"
            | "codex"
    ) || [
        "clash",
        "starcode",
        "context7",
        "language-server",
        "languageserver",
        "pika clean",
        "pikaclean",
        "visual studio code",
    ]
    .iter()
    .any(|token| s.contains(token))
        || crate::system::KEEP.contains(&name)
}

// 只从启动脚本识别工具，不扫描用户的提示词、项目名或任意后续参数。
fn classify(name: &str, args: &[&str]) -> (&'static str, String) {
    let script = args.get(1).copied().unwrap_or(name);
    let file = script.rsplit('/').next().unwrap_or(script);
    if sensitive(name)
        || sensitive(file)
        || script.contains("/@upstash/context7-mcp/")
        || script.contains("/@anthropic-ai/claude-code/")
        || script.contains("/@openai/codex/")
    {
        return ("protected", name.to_owned());
    }
    if name.starts_with("com.apple.WebKit.") {
        return ("webkit", name.to_owned());
    }
    for (package, label) in [("server-memory", "memory"), ("server-sequential-thinking", "sequential-thinking")] {
        if args.len() == 2
            && (script.ends_with(&format!("/node_modules/.bin/mcp-{package}"))
                || script.ends_with(&format!("/@modelcontextprotocol/{package}/dist/index.js")))
        {
            return ("mcp", label.into());
        }
    }
    if file.starts_with("mcp-") || file.ends_with("-mcp") || script.contains("/@modelcontextprotocol/") {
        return ("mcp", name.into());
    }
    if script.contains("/.claude/") || script.contains("/.codex/") || name.eq_ignore_ascii_case("agent-runtime") {
        return ("ai", name.into());
    }
    if matches!(
        file,
        "vite" | "vite.js" | "webpack-dev-server" | "react-scripts" | "uvicorn" | "next" | "nuxt"
    ) || (script == "-m" && matches!(args.get(2), Some(&"http.server" | &"uvicorn")))
    {
        return ("dev", name.into());
    }
    ("other", name.into())
}

#[derive(Deserialize)]
struct Config {
    mcp_servers: HashMap<String, Server>,
}
#[derive(Deserialize)]
struct Server {
    enabled: Option<bool>,
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
}

fn codex_config() -> Option<Config> {
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".codex")))?;
    let path = home.join("config.toml");
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 1024 * 1024 {
        return None;
    }
    toml::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

// 本机 Codex 配置只是线索，不能证明该进程属于 Codex。同一包有启用项时保留。
fn disabled(config: &Config, label: &str) -> bool {
    if !matches!(label, "memory" | "sequential-thinking") {
        return false;
    }
    let package = format!("@modelcontextprotocol/server-{label}");
    let mut found = false;
    for server in config.mcp_servers.values() {
        if server.args.iter().any(|a| a == &package || a.starts_with(&format!("{package}@"))) {
            if server.enabled != Some(false)
                || server
                    .command
                    .as_deref()
                    .and_then(|c| Path::new(c).file_name())
                    .is_none_or(|n| n != "npx")
                || server.args.iter().any(|a| a != &package && a != "-y" && a != "--yes")
            {
                return false;
            }
            found = true;
        }
    }
    found
}

#[derive(Default)]
struct Tcp {
    connected: bool,
    ports: Vec<u16>,
}

fn tcp_table(output: &str) -> Option<HashMap<u32, Tcp>> {
    let mut table = HashMap::<u32, Tcp>::new();
    let mut pid = None;
    let mut port = None;
    let mut pending = false;
    for line in output.lines() {
        if let Some(id) = line.strip_prefix('p') {
            if pending {
                return None;
            }
            pid = Some(id.parse().ok()?);
        } else if line.starts_with('f') {
            if pending {
                return None;
            }
            port = None;
            pending = true;
        } else if let Some(addr) = line.strip_prefix('n') {
            port = addr.rsplit(':').next()?.parse::<u16>().ok();
        } else if let Some(state) = line.strip_prefix("TST=") {
            let tcp = table.entry(pid?).or_default();
            if state == "LISTEN" {
                let p = port?;
                if !tcp.ports.contains(&p) {
                    tcp.ports.push(p);
                }
            } else {
                // 建连中或断开中的套接字也保留。
                tcp.connected = true;
            }
            pending = false;
        }
    }
    (!pending && !table.is_empty()).then_some(table)
}

fn read_sample(pid: u32) -> Option<Sample> {
    let (start, parent) = user_process(pid)?;
    let exe = metrics::kernel_path(pid)?;
    let name = exe.file_name()?.to_str()?;
    let (mem_bytes, cpu_ns) = metrics::usage(pid)?;
    let runtime = matches!(name, "node" | "bun" | "deno" | "Python") || name.starts_with("python");
    let bytes = if runtime { metrics::process_args(pid) } else { Vec::new() };
    let args = argv(&bytes);
    let (kind, name) = classify(name, args.as_deref().unwrap_or_default());
    let protected = pid == std::process::id() || kind == "protected" || (runtime && args.is_none());
    let responsible = metrics::responsible_pid(pid);
    if user_process(pid)? != (start, parent) {
        return None;
    }
    Some(Sample {
        pid,
        start,
        parent,
        responsible,
        owner: metrics::app_of(&exe),
        name,
        exe,
        mem_bytes,
        cpu_ns,
        kind,
        protected,
        ..Sample::default()
    })
}

fn relate(samples: &mut [Sample], config: Option<&Config>) {
    let index: HashMap<_, _> = samples.iter().enumerate().map(|(i, s)| (s.pid, i)).collect();
    let mut tools = HashMap::new();
    for s in samples
        .iter()
        .filter(|s| s.kind == "mcp" && matches!(s.name.as_str(), "memory" | "sequential-thinking"))
    {
        *tools.entry(s.name.clone()).or_insert(0) += 1;
    }
    for i in 0..samples.len() {
        let s = &samples[i];
        let mut owner = s.owner.clone();
        let mut protected = s.protected;
        let mut ai = false;
        for mut pid in [s.responsible.filter(|p| *p != s.pid).unwrap_or_default(), s.parent] {
            for _ in 0..64 {
                let Some(&j) = index.get(&pid) else { break };
                let p = &samples[j];
                if p.start > s.start || p.pid == s.pid {
                    break;
                }
                if owner.is_none() {
                    owner.clone_from(&p.owner);
                }
                protected |= p.protected || p.owner.as_deref().is_some_and(sensitive);
                ai |= p.name.eq_ignore_ascii_case("codex") || p.name.eq_ignore_ascii_case("claude");
                pid = p.parent;
            }
        }
        let s = &mut samples[i];
        s.owner = owner;
        s.protected = protected || s.owner.as_deref().is_some_and(sensitive);
        if s.kind == "mcp" {
            s.duplicate = tools.get(&s.name).is_some_and(|n| *n > 1);
            s.disabled = config.is_some_and(|cfg| disabled(cfg, &s.name));
        } else if s.kind == "other" && s.name == "node" && ai {
            s.kind = "ai";
        }
    }
}

// 缺少 f0 记录也可能只是权限不足，只有明确指向 /dev/null 才算已脱离标准输入。
fn null_inputs(output: &str) -> HashSet<u32> {
    let mut pid = None;
    let mut stdin = false;
    let mut character = false;
    let mut result = HashSet::new();
    for line in output.lines() {
        if let Some(id) = line.strip_prefix('p') {
            pid = id.parse().ok();
            stdin = false;
        } else if line.starts_with('f') {
            stdin = line == "f0";
            character = false;
        } else if line.starts_with('t') {
            character = line == "tCHR";
        } else if line == "n/dev/null" && stdin && character {
            if let Some(id) = pid {
                result.insert(id);
            }
        }
    }
    result
}

fn lsof(args: &[&str]) -> Option<String> {
    crate::devenv::run(Path::new("/usr/sbin/lsof"), args, Duration::from_secs(3)).ok()
}

pub(crate) fn collect() -> Result<Vec<Sample>, ()> {
    let mut samples: Vec<_> = metrics::all_pids().into_iter().filter_map(read_sample).collect();
    if !samples.iter().any(|s| s.pid == std::process::id()) {
        return Err(());
    }
    relate(&mut samples, codex_config().as_ref());
    let ids = samples
        .iter()
        .filter(|s| s.kind == "mcp" && matches!(s.name.as_str(), "memory" | "sequential-thinking"))
        .map(|s| s.pid.to_string())
        .collect::<Vec<_>>()
        .join(",");
    if !ids.is_empty() {
        if let Some(text) = lsof(&["-nP", "-a", "-p", &ids, "-d", "0", "-Fpftn"]) {
            let detached = null_inputs(&text);
            for s in &mut samples {
                s.detached_stdio = detached.contains(&s.pid);
            }
        }
    }
    let uid = unsafe { libc::getuid() }.to_string();
    if let Some(mut table) = lsof(&["-nP", "-a", "-u", &uid, "-iTCP", "-FpfTn"]).and_then(|text| tcp_table(&text)) {
        for s in &mut samples {
            let tcp = table.remove(&s.pid).unwrap_or_default();
            s.connected = Some(tcp.connected);
            s.ports = tcp.ports;
            s.ports.sort_unstable();
        }
    }
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_stop_before_environment() {
        let bytes = b"\x02\0\0\0/bin/node\0\0node\0demo.js\0TOKEN=secret\0";
        let args = argv(bytes).unwrap();
        assert_eq!(args, ["node", "demo.js"]);
        assert_eq!(
            classify("node", &["node", "demo.js", "/node_modules/.bin/mcp-server-memory"]).0,
            "other"
        );
        assert_eq!(classify("node", &["node", "/tmp/node_modules/.bin/mcp-server-memory"]).1, "memory");
        assert_eq!(
            classify("node", &["node", "/tmp/node_modules/.bin/mcp-server-memory", "--db"]).1,
            "node"
        );
        assert_eq!(classify("node", &["node", "/tmp/.claude/tool.js"]).0, "ai");
        assert_eq!(classify("node", &["node", "/tmp/.bin/vite"]).0, "dev");
        assert_eq!(classify("com.apple.WebKit.WebContent", &[]).0, "webkit");
    }

    #[test]
    fn only_explicit_unambiguous_config_counts() {
        let source = r#"[mcp_servers.a]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-memory"]
enabled = false
"#;
        let cfg = toml::from_str(source).unwrap();
        assert!(disabled(&cfg, "memory"));
        assert!(!disabled(&cfg, "sequential-thinking"));
        let conflict = source.to_owned() + &source.replace(".a]", ".b]").replace("enabled = false", "");
        assert!(!disabled(&toml::from_str(&conflict).unwrap(), "memory"));
    }

    #[test]
    fn responsible_app_is_protected_and_duplicates_are_hints() {
        let mcp = Sample {
            pid: 2,
            start: 2,
            kind: "mcp",
            name: "memory".into(),
            responsible: Some(4),
            ..Default::default()
        };
        let mut samples = [
            mcp.clone(),
            Sample {
                pid: 3,
                responsible: Some(3),
                ..mcp
            },
            Sample {
                pid: 4,
                start: 1,
                owner: Some("Cursor".into()),
                ..Default::default()
            },
        ];
        relate(&mut samples, None);
        assert!(samples[0].duplicate && samples[1].duplicate);
        assert!(samples[0].protected && !samples[1].protected);
        assert_eq!(samples[0].owner.as_deref(), Some("Cursor"));
    }

    #[test]
    fn sockets_and_stdin_require_positive_evidence() {
        assert!(tcp_table("").is_none());
        assert!(tcp_table("p4\nf2\nn*:88\n").is_none());
        let tcp = tcp_table("p4\nf2\nn*:88\nTST=LISTEN\nf3\nn[::1]:88\nTST=LISTEN\np8\nf4\nn127.0.0.1:12->127.0.0.1:13\nTST=ESTABLISHED")
            .unwrap();
        assert_eq!(tcp[&4].ports, [88]);
        assert!(!tcp[&4].connected && tcp[&8].connected);
        let detached = null_inputs("p5\nf0\ntCHR\nn/dev/null\np6\nf1\ntCHR\nn/dev/null\np7\nf0\ntPIPE\nn/dev/null\np8");
        assert_eq!(detached, HashSet::from([5]));
    }

    #[test]
    #[ignore = "只读检查本机 macOS 进程和回环 TCP 监听"]
    fn live_sampling() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let me = std::process::id();
        let rows = collect().unwrap();
        let row = rows.iter().find(|s| s.pid == me).unwrap();
        assert_eq!(identity(me), Some((row.start, row.exe.clone())));
        assert!(row.ports.contains(&port));
        assert!(row.protected);
        assert!(identity(1).is_none());
    }
}
