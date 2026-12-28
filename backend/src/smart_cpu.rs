//! 只在打开面板或手动刷新时读取任务详情。降低调度优先级不终止、不暂停进程。
use crate::metrics::{self, RawProc};
use crate::model::{CpuAdjustment, CpuGroup, CpuTask};
use crate::{cpu_task, memory_sample};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const NICE: i32 = 10;
const MIN_CPU: f32 = 10.0;
const VALID_FOR: Duration = Duration::from_secs(120);

#[derive(Default)]
pub(crate) struct HighCpu {
    since: Option<u64>,
    last: u64,
    notified: bool,
}

impl HighCpu {
    // 使用已有整机快照。休眠、采样中断或调整系统时间后重新计时。
    pub(crate) fn tick(&mut self, now: u64, pct: f32) -> bool {
        if !pct.is_finite() || pct < 90.0 {
            *self = Self::default();
            return false;
        }
        if now < self.last || now - self.last > 15_000 {
            *self = Self::default();
        }
        self.last = now;
        let since = *self.since.get_or_insert(now);
        if !self.notified && now - since >= 300_000 {
            self.notified = true;
            return true;
        }
        false
    }
}

#[derive(Default)]
pub(crate) struct Review(Mutex<Report>);

#[derive(Default)]
struct Report {
    generation: u64,
    created: Option<Instant>,
    allowed: HashMap<String, Candidate>,
}

#[derive(Clone, Debug, PartialEq)]
struct Candidate {
    pid: u32,
    start: u64,
    parent: u32,
    exe: PathBuf,
    target: Option<&'static str>,
    nice: i32,
}

fn classify(pid: u32, exe: &Path) -> (&'static str, Option<&'static str>) {
    if !cpu_task::needs_args(exe) {
        return cpu_task::classify(exe, &[]);
    }
    let bytes = metrics::process_args(pid);
    cpu_task::classify(exe, &memory_sample::argv(&bytes).unwrap_or_default())
}

struct Point {
    start: u64,
    parent: u32,
    cpu: u64,
    at: Instant,
}

fn point(pid: u32) -> Option<Point> {
    let (start, parent) = memory_sample::user_process(pid)?;
    let (_, cpu) = metrics::usage(pid)?;
    Some(Point {
        start,
        parent,
        cpu,
        at: Instant::now(),
    })
}

fn percent(a: &Point, b: &Point) -> Option<f32> {
    if a.start != b.start || a.parent != b.parent {
        return None;
    }
    let ns = b.at.checked_duration_since(a.at)?.as_nanos();
    if ns == 0 {
        return None;
    }
    Some(b.cpu.checked_sub(a.cpu)? as f32 * 100.0 / ns as f32)
}

fn measure() -> Vec<(RawProc, u64)> {
    let before: Vec<_> = metrics::all_pids()
        .into_iter()
        .filter_map(|pid| Some((pid, point(pid)?)))
        .collect();
    std::thread::sleep(Duration::from_millis(1000));
    before
        .into_iter()
        .filter_map(|(pid, a)| {
            let b = point(pid)?;
            let cpu_pct = percent(&a, &b)?;
            let exe = metrics::kernel_path(pid)?;
            let name = exe.file_name()?.to_str()?.to_owned();
            Some((
                RawProc {
                    pid,
                    parent: Some(b.parent),
                    responsible: metrics::responsible_pid(pid),
                    name,
                    exe: Some(exe),
                    mem_bytes: 0,
                    cpu_pct,
                },
                b.start,
            ))
        })
        .collect()
}

fn candidate(p: &RawProc, start: u64, kind: &str, target: Option<&'static str>, nice: Option<i32>) -> Option<Candidate> {
    let nice = nice?;
    if kind != "compiler"
        || p.pid <= 1
        || p.pid == std::process::id()
        || start == 0
        || !p.cpu_pct.is_finite()
        || p.cpu_pct < MIN_CPU
        || !(0..NICE).contains(&nice)
    {
        return None;
    }
    Some(Candidate {
        pid: p.pid,
        start,
        parent: p.parent?,
        exe: p.exe.clone()?,
        target,
        nice,
    })
}

fn group(report: &mut Report, readings: Vec<(RawProc, u64)>) -> Vec<CpuGroup> {
    let (raw, starts): (Vec<_>, Vec<_>) = readings.into_iter().unzip();
    let mut groups = HashMap::new();
    for ((p, owner), start) in metrics::process_owners(&raw).zip(starts) {
        let Some(exe) = &p.exe else { continue };
        let (kind, target) = classify(p.pid, exe);
        let (key, name, main) = match owner {
            Some((path, root)) => {
                let name = metrics::app_name(&path);
                ((Some(path), 0), name, root == p.pid && kind != "vm")
            }
            None => ((None, p.pid), p.name.clone(), true),
        };
        let g = groups.entry(key).or_insert_with(|| CpuGroup {
            name,
            self_pct: 0.0,
            children_pct: 0.0,
            tasks: Vec::new(),
        });
        if main {
            g.self_pct += p.cpu_pct;
        } else {
            g.children_pct += p.cpu_pct;
        }
        if kind == "other" && p.cpu_pct < 0.1 {
            continue;
        }
        let id = format!("{}-{}", report.generation, p.pid);
        let nice = if kind == "compiler" {
            metrics::process_info(p.pid).map(|info| info.pbi_nice)
        } else {
            None
        };
        let entry = candidate(p, start, kind, target, nice);
        let eligible = entry.is_some();
        if let Some(c) = entry {
            report.allowed.insert(id.clone(), c);
        }
        g.tasks.push(CpuTask {
            id,
            pid: p.pid,
            name: p.name.clone(),
            cpu_pct: p.cpu_pct,
            kind,
            target,
            eligible,
            lowered: nice.is_some_and(|n| n >= NICE),
        });
    }
    let mut out: Vec<_> = groups.into_values().filter(|g| !g.tasks.is_empty()).collect();
    let total = |g: &CpuGroup| g.self_pct + g.children_pct;
    out.sort_by(|a, b| total(b).total_cmp(&total(a)).then(a.name.cmp(&b.name)));
    let mut index = 0;
    out.retain_mut(|g| {
        g.tasks
            .sort_by(|a, b| b.cpu_pct.total_cmp(&a.cpu_pct).then(a.pid.cmp(&b.pid)));
        index += 1;
        index <= 12 || g.tasks.iter().any(|t| t.kind != "other")
    });
    out
}

pub(crate) fn scan(review: &Review) -> Result<Vec<CpuGroup>, String> {
    let mut report = review.0.try_lock().map_err(|_| "busy")?;
    report.generation += 1;
    report.allowed.clear();
    let readings = measure();
    if readings.is_empty() {
        return Err("unavailable".into());
    }
    let out = group(&mut report, readings);
    report.created = Some(Instant::now());
    Ok(out)
}

impl Report {
    fn take(&mut self, ids: &[String]) -> Result<HashMap<String, Candidate>, String> {
        if self.created.is_none_or(|at| at.elapsed() >= VALID_FOR)
            || ids.is_empty()
            || ids.len() > self.allowed.len()
            || ids.iter().collect::<HashSet<_>>().len() != ids.len()
            || !ids.iter().all(|id| self.allowed.contains_key(id))
        {
            return Err("invalid_selection".into());
        }
        Ok(std::mem::take(&mut self.allowed))
    }
}

fn still_busy(c: &Candidate, before: Option<&Point>) -> bool {
    let Some(now) = point(c.pid) else { return false };
    now.start == c.start && now.parent == c.parent && before.and_then(|a| percent(a, &now)).is_some_and(|pct| pct >= MIN_CPU)
}

fn lower_one(c: &Candidate) -> &'static str {
    if classify(c.pid, &c.exe) != ("compiler", c.target)
        || memory_sample::identity(c.pid) != Some((c.start, c.exe.clone()))
        || metrics::process_info(c.pid).is_none_or(|info| {
            info.pbi_nice != c.nice
                || info.pbi_ppid != c.parent
                || info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec != c.start
        })
    {
        return "skipped";
    }
    apply_nice(c.pid, c.start)
}

fn apply_nice(pid: u32, start: u64) -> &'static str {
    // SAFETY: PID 来自本用户的后端快照，经启动时间、路径和任务复核。只调整单个进程，绝不提权。
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, pid, NICE) } != 0 {
        return "failed";
    }
    match metrics::process_info(pid) {
        Some(info) if info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec == start => {
            if info.pbi_nice >= NICE {
                "lowered"
            } else {
                "failed"
            }
        }
        _ => "skipped",
    }
}

pub(crate) fn lower(review: &Review, ids: Vec<String>) -> Result<Vec<CpuAdjustment>, String> {
    let mut report = review.0.try_lock().map_err(|_| "busy")?;
    let allowed = report.take(&ids)?;
    let before: Vec<_> = ids.iter().map(|id| point(allowed[id].pid)).collect();
    std::thread::sleep(Duration::from_millis(400));
    Ok(ids
        .into_iter()
        .zip(before)
        .map(|(id, old)| {
            let c = &allowed[&id];
            let status = if still_busy(c, old.as_ref()) {
                lower_one(c)
            } else {
                "skipped"
            };
            CpuAdjustment { id, status }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(pid: u32, parent: u32, path: &str, cpu_pct: f32) -> RawProc {
        let exe = PathBuf::from(path);
        RawProc {
            pid,
            parent: Some(parent),
            responsible: None,
            name: exe.file_name().unwrap().to_str().unwrap().into(),
            exe: Some(exe),
            cpu_pct,
            mem_bytes: 0,
        }
    }

    #[test]
    fn same_name_compilers_and_responsible_vm_are_attributed_once() {
        let mut report = Report::default();
        let mut vm = proc(90005, 1, "/system/com.apple.Virtualization.VirtualMachine", 451.0);
        vm.responsible = Some(90004);
        let data = vec![
            proc(90000, 1, "/Applications/starCode.app/Contents/MacOS/starCode", 1.0),
            proc(90001, 90000, "/bin/zsh", 0.0),
            proc(90002, 90001, "/bin/compiler", 91.0),
            proc(90003, 90001, "/bin/compiler", 92.0),
            proc(90004, 1, "/Applications/Docker.app/Contents/MacOS/Docker", 2.0),
            vm,
        ];
        let groups = group(&mut report, data.into_iter().map(|p| (p, 123)).collect());
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].name, "Docker");
        assert_eq!((groups[0].self_pct, groups[0].children_pct), (2.0, 451.0));
        assert_eq!(groups[0].tasks[0].kind, "vm");
        assert_eq!(groups[1].name, "starCode");
        assert_eq!((groups[1].self_pct, groups[1].children_pct), (1.0, 183.0));
        assert_ne!(groups[1].tasks[0].id, groups[1].tasks[1].id);
        assert!(report.allowed.is_empty());
    }

    #[test]
    fn multicore_time_and_reused_pid() {
        let a = Point {
            start: 10,
            parent: 2,
            cpu: 15,
            at: Instant::now(),
        };
        let mut b = Point {
            at: a.at + Duration::from_millis(500),
            cpu: 1_000_000_015,
            ..a
        };
        assert_eq!(percent(&a, &b), Some(200.0));
        b.start += 1;
        assert_eq!(percent(&a, &b), None);
    }

    #[test]
    fn allowlist_is_single_use_and_rejects_mixed_or_stale_selections() {
        let mut p = proc(1_000_000, 2, "/bin/rustc", 50.0);
        for kind in ["package", "docker_build", "vm", "other"] {
            assert!(candidate(&p, 5, kind, None, Some(0)).is_none());
        }
        for nice in [None, Some(-1), Some(NICE), Some(19)] {
            assert!(candidate(&p, 5, "compiler", None, nice).is_none());
        }
        let c = candidate(&p, 5, "compiler", None, Some(0)).unwrap();
        p.cpu_pct = 9.99;
        assert!(candidate(&p, 5, "compiler", None, Some(0)).is_none());
        let mut r = Report::default();
        r.allowed.insert("ok".into(), c);
        r.created = Some(Instant::now() - VALID_FOR);
        assert!(r.take(&["ok".into()]).is_err());
        r.created = Some(Instant::now());
        assert!(r.take(&[]).is_err());
        assert!(r.take(&["ok".into(), "forged".into()]).is_err());
        assert!(r.take(&["ok".into(), "ok".into()]).is_err());
        assert!(r.take(&["ok".into()]).is_ok());
        assert!(r.take(&["ok".into()]).is_err());
    }

    #[test]
    fn sustained_load_notifies_once_and_gaps_reset() {
        let mut watch = HighCpu::default();
        for i in 0..60 {
            assert!(!watch.tick(i * 5000, 90.0));
        }
        assert!(watch.tick(300_000, 90.0));
        assert!(!watch.tick(305_000, 98.0));
        assert!(!watch.tick(310_000, 89.9));
        assert!(!watch.tick(315_000, 100.0));
        assert!(!watch.tick(700_000, 100.0));
        assert!(!watch.tick(10, 99.0));
        assert!(!watch.tick(1000, f32::NAN));
    }

    #[test]
    #[ignore = "macOS live scan; no changes to existing processes"]
    fn live_report() {
        let review = Review::default();
        let groups = scan(&review).unwrap();
        assert!(!groups.is_empty());
        let mut counts = std::collections::BTreeMap::new();
        for task in groups.iter().flat_map(|g| &g.tasks) {
            *counts.entry(task.kind).or_insert(0) += 1;
            assert_eq!(task.eligible, review.0.lock().unwrap().allowed.contains_key(&task.id));
            if task.eligible {
                assert_eq!(task.kind, "compiler");
            }
        }
        eprintln!("{} groups, {counts:?}", groups.len());
    }

    #[test]
    #[ignore = "only adjusts a short-lived test child on macOS"]
    fn live_priority() {
        let mut child = std::process::Command::new("/bin/sleep").arg("2").spawn().unwrap();
        let pid = child.id();
        let start = memory_sample::user_process(pid).unwrap().0;
        let result = apply_nice(pid, start);
        assert!(child.wait().unwrap().success());
        assert_eq!(result, "lowered");
    }
}
