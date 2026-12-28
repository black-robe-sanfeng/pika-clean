//! 智能清理与按应用合并的排行榜分开。只有本轮可选的条目才进入退出名单。
use crate::memory_sample::{self, Sample};
use crate::model::{SmartMemoryResult, SmartMemoryRow};
use crate::system;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const VALID_FOR: Duration = Duration::from_secs(120);
const MIN_AGE: u64 = 10 * 60;
const OLD_SESSION: u64 = 6 * 3600;
const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(crate) struct Review(Mutex<Snapshot>);

#[derive(Default)]
struct Snapshot {
    generation: u64,
    created: Option<Instant>,
    allowed: HashMap<String, Sample>,
}

fn same_task(a: &Sample, b: &Sample) -> bool {
    a.pid == b.pid
        && a.start != 0
        && a.start == b.start
        && a.exe == b.exe
        && a.parent == b.parent
        && a.responsible == b.responsible
        && a.owner == b.owner
        && a.name == b.name
        && a.kind == b.kind
        && a.members == b.members
        && a.ports == b.ports
        && a.detached_stdio == b.detached_stdio
        && a.disabled == b.disabled
        && a.duplicate == b.duplicate
}

fn category(p: &Sample) -> Option<&'static str> {
    match p.kind {
        "host" | "mcp" | "dev" | "ai" | "webkit" | "protected" => Some(p.kind),
        "other" if p.parent == 1 && matches!(p.name.as_str(), "node" | "python" | "python3" | "bun" | "deno") => {
            Some("orphan")
        }
        _ => None,
    }
}

// 父进程为 launchd 也可能是正常服务。仅凭运行时间、无连接或低 CPU 不能推荐清理。
fn assess(p: &Sample, before: Option<&Sample>, age: u64) -> (&'static str, &'static str) {
    if p.pid <= 1
        || p.pid == std::process::id()
        || p.protected
        || p.kind == "protected"
        || system::KEEP.contains(&p.name.as_str())
        || p.owner.as_deref().is_some_and(|s| system::KEEP.contains(&s))
    {
        return ("keep", "protected");
    }
    let Some(prev) = before.filter(|b| same_task(b, p) && !b.protected) else {
        return ("keep", "unknown");
    };
    if p.connected.is_none()
        || prev.connected.is_none()
        || p.cpu_ns < prev.cpu_ns
        || p.mem_bytes == 0
        || p.parent == 0
        || p.responsible.is_none()
    {
        return ("keep", "unknown");
    }
    if p.connected == Some(true) || prev.connected == Some(true) || p.cpu_ns - prev.cpu_ns >= 10_000_000 {
        return ("keep", "active");
    }
    if p.kind == "host" {
        if age < MIN_AGE {
            return ("keep", "recent");
        }
        if !p.ports.is_empty() {
            return ("keep", "listening");
        }
        return ("confirm", "host");
    }
    if p.owner.is_some() || p.parent != 1 || p.responsible.is_some_and(|id| id > 1 && id != p.pid) {
        return ("keep", "managed");
    }
    if p.kind == "webkit" && !p.name.starts_with("com.apple.WebKit.WebContent") {
        return ("keep", "protected");
    }
    if age < MIN_AGE {
        return ("keep", "recent");
    }
    if !p.ports.is_empty() {
        return ("confirm", "listening");
    }
    if p.kind == "mcp" && p.disabled && p.detached_stdio {
        return ("suggest", "disabled");
    }
    if p.kind == "mcp" && p.duplicate {
        return ("confirm", "duplicate");
    }
    if p.kind == "ai" && age >= OLD_SESSION {
        return ("confirm", "old");
    }
    ("confirm", "orphan")
}

// 只合并由同一个主程序直接负责的 WebKit 组。其他工具或活跃连接存在时保留整个组。
fn group_hosts(samples: &mut Vec<Sample>) {
    let hosts: HashSet<_> = samples
        .iter()
        .filter(|p| p.kind == "webkit" && p.name.starts_with("com.apple.WebKit.WebContent"))
        .filter_map(|p| p.responsible)
        .collect();
    let mut folded = HashSet::new();
    for pid in hosts {
        let Some(i) = samples.iter().position(|p| p.pid == pid) else {
            continue;
        };
        let app = &samples[i];
        let Some(owner) = &app.owner else { continue };
        if app.kind != "other"
            || app.protected
            || app.parent != 1
            || app.responsible != Some(pid)
            || !app.exe.parent().is_some_and(|dir| dir.ends_with("Contents/MacOS"))
            || !(app.exe.starts_with("/Applications")
                || app.exe.starts_with("/System/Applications/Books.app")
                || std::env::var_os("HOME")
                    .is_some_and(|home| app.exe.starts_with(std::path::PathBuf::from(home).join("Applications"))))
        {
            continue;
        }
        let group: Vec<_> = samples
            .iter()
            .filter(|s| s.pid != pid && (s.responsible == Some(pid) || s.parent == pid || s.owner.as_ref() == Some(owner)))
            .collect();
        if group.is_empty()
            || group.iter().any(|s| {
                s.kind != "webkit"
                    || s.protected
                    || s.responsible != Some(pid)
                    || s.owner != app.owner
                    || s.connected != Some(false)
                    || !s.ports.is_empty()
                    || s.start < app.start
            })
        {
            continue;
        }
        let mut host = app.clone();
        host.name = owner.clone();
        host.kind = "host";
        for child in group {
            folded.insert(child.pid);
            host.mem_bytes = host.mem_bytes.saturating_add(child.mem_bytes);
            host.cpu_ns = host.cpu_ns.saturating_add(child.cpu_ns);
            host.members.push((child.pid, child.start));
        }
        host.members.sort_unstable();
        samples[i] = host;
    }
    samples.retain(|s| !folded.contains(&s.pid));
}

fn observe() -> Result<Vec<(SmartMemoryRow, Sample)>, String> {
    let collect = || {
        let mut samples = memory_sample::collect().map_err(|_| "sample_failed".to_string())?;
        group_hosts(&mut samples);
        Ok::<_, String>(samples)
    };
    let before: HashMap<_, _> = collect()?.into_iter().map(|p| (p.pid, p)).collect();
    std::thread::sleep(SAMPLE_INTERVAL);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let mut rows = Vec::new();
    for p in collect()? {
        let Some(kind) = category(&p) else { continue };
        let age = now.saturating_sub(p.start / 1_000_000);
        let (risk, reason) = assess(&p, before.get(&p.pid), age);
        rows.push((
            SmartMemoryRow {
                id: String::new(),
                pid: p.pid,
                name: p.name.clone(),
                owner: if kind == "host" { None } else { p.owner.clone() },
                mem_bytes: p.mem_bytes,
                age_seconds: age,
                ports: p.ports.clone(),
                kind,
                risk,
                reason,
                disabled: p.disabled,
                duplicate: p.duplicate,
            },
            p,
        ));
    }
    rows.sort_by_key(|(r, _)| std::cmp::Reverse(r.mem_bytes));
    Ok(rows)
}

pub(crate) fn scan(review: &Review) -> Result<Vec<SmartMemoryRow>, String> {
    let mut state = review.0.try_lock().map_err(|_| "busy")?;
    state.allowed.clear();
    state.generation += 1;
    let mut rows = Vec::new();
    for (mut row, p) in observe()? {
        row.id = format!("{}-{}", state.generation, rows.len());
        if row.risk != "keep" {
            state.allowed.insert(row.id.clone(), p);
        }
        rows.push(row);
    }
    state.created = Some(Instant::now());
    Ok(rows)
}

impl Snapshot {
    fn take(&mut self, ids: &[String]) -> Result<HashMap<String, Sample>, String> {
        if ids.is_empty()
            || ids.len() > self.allowed.len()
            || ids.iter().collect::<HashSet<_>>().len() != ids.len()
            || !ids.iter().all(|id| self.allowed.contains_key(id))
            || self.created.is_none_or(|t| t.elapsed() >= VALID_FOR)
        {
            return Err("invalid_selection".into());
        }
        Ok(std::mem::take(&mut self.allowed))
    }
}

pub(crate) fn quit(review: &Review, ids: Vec<String>) -> Result<Vec<SmartMemoryResult>, String> {
    // 在工作线程上串行处理，避免两个窗口同时复查和退出同一批进程。
    let mut state = review.0.try_lock().map_err(|_| "busy")?;
    let allowed = state.take(&ids)?;
    let fresh: HashMap<_, _> = observe()?
        .into_iter()
        .filter(|(r, _)| r.risk != "keep")
        .map(|(_, p)| (p.pid, p))
        .collect();
    let mut results = request_selected(
        ids,
        &allowed,
        &fresh,
        |p| memory_sample::identity(p.pid) == Some((p.start, p.exe.clone())),
        |p| {
            if p.kind == "host" {
                crate::apps::request_quit(p.pid)
                    .then_some(())
                    .ok_or_else(|| "declined".into())
            } else {
                system::quit(p.pid)
            }
        },
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        for r in results.iter_mut().filter(|r| r.status == "running") {
            if !system::alive(allowed[&r.id].pid) {
                r.status = "exited";
            }
        }
        if Instant::now() >= deadline || results.iter().all(|r| r.status != "running") {
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Ok(results)
}

fn request_selected(
    ids: Vec<String>,
    allowed: &HashMap<String, Sample>,
    fresh: &HashMap<u32, Sample>,
    identity_matches: impl Fn(&Sample) -> bool,
    mut request: impl FnMut(&Sample) -> Result<(), String>,
) -> Vec<SmartMemoryResult> {
    let mut results = Vec::new();
    for id in ids {
        let p = &allowed[&id];
        let status = if !fresh.get(&p.pid).is_some_and(|new| same_task(p, new)) || !identity_matches(p) {
            "skipped"
        } else if request(p).is_err() {
            "failed"
        } else {
            "running"
        };
        results.push(SmartMemoryResult { id, status });
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Sample {
        Sample {
            pid: 1_000_000,
            parent: 1,
            start: 123,
            responsible: Some(1_000_000),
            exe: "/opt/bin/node".into(),
            name: "memory".into(),
            mem_bytes: 42,
            kind: "mcp",
            disabled: true,
            detached_stdio: true,
            connected: Some(false),
            ..Sample::default()
        }
    }

    #[test]
    fn recommendation_requires_several_independent_signals() {
        let p = sample();
        let grade = |s: &Sample| assess(s, Some(s), OLD_SESSION);
        assert_eq!(grade(&p), ("suggest", "disabled"));
        assert_eq!(
            grade(&Sample {
                detached_stdio: false,
                ..p.clone()
            })
            .0,
            "confirm"
        );
        assert_eq!(
            grade(&Sample {
                disabled: false,
                duplicate: true,
                ..p.clone()
            }),
            ("confirm", "duplicate")
        );
        assert_eq!(
            grade(&Sample {
                kind: "dev",
                ports: vec![7640],
                ..p.clone()
            }),
            ("confirm", "listening")
        );
        assert_eq!(grade(&Sample { kind: "ai", ..p.clone() }), ("confirm", "old"));
        assert_eq!(assess(&p, Some(&p), 5), ("keep", "recent"));
        assert_eq!(
            category(&Sample {
                kind: "other",
                name: "launchd".into(),
                ..p
            }),
            None
        );
    }

    #[test]
    fn uncertain_or_busy_tasks_are_never_offered() {
        let p = sample();
        for q in [
            Sample {
                protected: true,
                ..p.clone()
            },
            Sample {
                owner: Some("Pika Clean".into()),
                ..p.clone()
            },
            Sample {
                parent: 234,
                ..p.clone()
            },
            Sample {
                responsible: Some(90),
                ..p.clone()
            },
            Sample {
                responsible: None,
                ..p.clone()
            },
            Sample {
                connected: None,
                ..p.clone()
            },
            Sample {
                connected: Some(true),
                ..p.clone()
            },
        ] {
            assert_eq!(assess(&q, Some(&q), OLD_SESSION).0, "keep");
            assert_eq!(assess(&p, Some(&q), OLD_SESSION).0, "keep");
        }
        assert_eq!(assess(&p, None, OLD_SESSION).0, "keep");
        let busy = Sample {
            cpu_ns: 30_000_000,
            ..p.clone()
        };
        assert_eq!(assess(&busy, Some(&p), OLD_SESSION), ("keep", "active"));
    }

    #[test]
    fn stale_tokens_and_changed_targets_are_rejected() {
        let p = sample();
        for other in [
            Sample { start: 124, ..p.clone() },
            Sample { pid: 99, ..p.clone() },
            Sample {
                exe: "/bin/other".into(),
                ..p.clone()
            },
            Sample {
                ports: vec![1234],
                ..p.clone()
            },
            Sample {
                detached_stdio: false,
                ..p.clone()
            },
        ] {
            assert!(!same_task(&p, &other));
        }
        let mut state = Snapshot::default();
        state.allowed.insert("a".into(), p);
        state.created = Some(Instant::now() - VALID_FOR);
        assert!(state.take(&["a".into()]).is_err());
        state.created = Some(Instant::now());
        assert!(state.take(&["b".into()]).is_err());
        assert!(state.take(&["a".into(), "a".into()]).is_err());
        assert!(state.take(&["a".into()]).is_ok());
        assert!(state.take(&["a".into()]).is_err());
    }

    #[test]
    fn only_the_selected_unchanged_instance_receives_a_request() {
        let allowed: HashMap<_, _> = (10..15).map(|pid| (pid.to_string(), Sample { pid, ..sample() })).collect();
        let fresh = allowed
            .values()
            .filter(|p| p.pid != 11)
            .cloned()
            .map(|p| (p.pid, p))
            .collect();
        let mut calls = Vec::new();
        let result = request_selected(
            (10..14).map(|id| id.to_string()).collect(),
            &allowed,
            &fresh,
            |p| p.pid != 12,
            |p| {
                let pid = p.pid;
                calls.push(pid);
                if pid == 13 {
                    Err("denied".into())
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(calls, [10, 13]);
        assert_eq!(
            result.iter().map(|r| r.status).collect::<Vec<_>>(),
            ["running", "skipped", "skipped", "failed"]
        );
    }

    #[test]
    fn webkit_host_is_a_single_explicit_app_quit_only_when_idle() {
        let app = Sample {
            pid: 44,
            start: 1,
            parent: 1,
            responsible: Some(44),
            kind: "other",
            owner: Some("Reader".into()),
            exe: "/Applications/Reader.app/Contents/MacOS/reader".into(),
            connected: Some(false),
            mem_bytes: 100,
            ..Default::default()
        };
        let web = Sample {
            pid: 45,
            start: 2,
            name: "com.apple.WebKit.WebContent".into(),
            kind: "webkit",
            ..app.clone()
        };
        let mut rows = vec![app.clone(), web.clone()];
        group_hosts(&mut rows);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].mem_bytes, 200);
        assert_eq!(assess(&rows[0], Some(&rows[0]), OLD_SESSION), ("confirm", "host"));
        let mut busy = vec![
            app,
            Sample {
                connected: Some(true),
                ..web
            },
        ];
        group_hosts(&mut busy);
        assert_eq!(busy.len(), 2);
        assert!(!busy.iter().any(|s| s.kind == "host"));
    }

    #[test]
    #[ignore = "requires macOS access to live process metadata; read only"]
    fn live_scan() {
        let review = Review::default();
        let rows = scan(&review).unwrap();
        let allowed = &review.0.lock().unwrap().allowed;
        assert!(rows.iter().all(|r| allowed.contains_key(&r.id) == (r.risk != "keep")));
        assert!(rows.iter().any(|r| r.pid == std::process::id() && r.risk == "keep"));
        let mut counts = std::collections::BTreeMap::new();
        for row in &rows {
            *counts.entry((row.kind, row.reason)).or_insert(0) += 1;
        }
        eprintln!("{} rows, {} selectable, {counts:?}", rows.len(), allowed.len());
    }
}
