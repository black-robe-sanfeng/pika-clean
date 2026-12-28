//! 仅按内核给出的可执行文件名和结构化参数分类。返回值均为常量，不能带出命令行或项目路径。
use std::path::Path;

fn name(path: &Path) -> &str {
    path.file_name().and_then(|s| s.to_str()).unwrap_or_default()
}

pub(crate) fn needs_args(exe: &Path) -> bool {
    matches!(
        name(exe),
        "rustc"
            | "clang"
            | "clang++"
            | "swiftc"
            | "swift-frontend"
            | "cargo"
            | "xcodebuild"
            | "make"
            | "gmake"
            | "node"
            | "npm"
            | "pnpm"
            | "yarn"
            | "docker"
            | "docker-buildx"
            | "docker-compose"
    )
}

// 只读标记后的值，同时支持 --target=t 和 --target t。
fn values<'a>(args: &'a [&str], flag: &'a str) -> impl Iterator<Item = &'a str> {
    args.iter().enumerate().filter_map(move |(i, &arg)| {
        if arg == flag {
            args.get(i + 1).copied()
        } else {
            arg.strip_prefix(flag)?.strip_prefix('=')
        }
    })
}

fn target(args: &[&str], docker: bool) -> Option<&'static str> {
    let (mut arm, mut intel) = (false, false);
    if docker {
        for value in values(args, "--platform").flat_map(|v| v.split(',')) {
            match value {
                "linux/arm64" | "linux/arm64/v8" => arm = true,
                "linux/amd64" => intel = true,
                _ => return None,
            }
        }
        return match (arm, intel) {
            (true, true) => Some("linux/amd64 + linux/arm64"),
            (true, false) => Some("linux/arm64"),
            (false, true) => Some("linux/amd64"),
            _ => None,
        };
    }
    for value in values(args, "--target")
        .chain(values(args, "-target"))
        .chain(values(args, "-arch"))
    {
        match value {
            "aarch64-apple-darwin" | "arm64" => arm = true,
            "x86_64-apple-darwin" | "x86_64" => intel = true,
            _ if value.starts_with("arm64-apple-macos") => arm = true,
            _ if value.starts_with("x86_64-apple-macos") => intel = true,
            _ => return None,
        }
    }
    match (arm, intel) {
        (true, true) => Some("arm64 + x86_64"),
        (true, false) => Some("aarch64-apple-darwin"),
        (false, true) => Some("x86_64-apple-darwin"),
        _ => None,
    }
}

fn compiling(tool: &str, args: &[&str]) -> bool {
    // Cargo 会用 rustc --print 探测目标；clang 也有只检查语法、打印执行计划的模式。
    if args.iter().any(|a| {
        matches!(
            *a,
            "--print" | "--help" | "--version" | "-V" | "-vV" | "-###" | "-fsyntax-only" | "-E"
        ) || a.starts_with("--print=")
    }) {
        return false;
    }
    match tool {
        "rustc" => {
            args.iter().any(|a| a.ends_with(".rs"))
                && (values(args, "--crate-name").any(|v| !v.is_empty()) || args.contains(&"-o"))
        }
        "clang" | "clang++" => {
            args.iter().any(|a| matches!(*a, "-c" | "-emit-obj"))
                && args.iter().any(|a| {
                    matches!(
                        Path::new(a).extension().and_then(|s| s.to_str()),
                        Some("c" | "cc" | "cpp" | "cxx" | "m" | "mm" | "C")
                    )
                })
        }
        "swiftc" | "swift-frontend" => {
            args.iter().any(|a| matches!(*a, "-c" | "-emit-object")) && args.iter().any(|a| a.ends_with(".swift"))
        }
        _ => false,
    }
}

fn package_script(args: &[&str]) -> bool {
    let script = match args {
        ["run" | "run-script", script, ..] | [script, ..] => *script,
        [] => return false,
    };
    matches!(script, "build" | "package" | "release" | "dist" | "pack" | "bundle") || script.starts_with("build:")
}

pub(crate) fn classify(exe: &Path, args: &[&str]) -> (&'static str, Option<&'static str>) {
    let tool = name(exe);
    let args = args.get(1..).unwrap_or_default();
    let kind = match tool {
        "vmware-vmx" | "com.apple.Virtualization.VirtualMachine" => return ("vm", None),
        "docker" | "docker-buildx" | "docker-compose"
            if matches!(
                args,
                ["build", ..] | ["buildx" | "image" | "compose", "build", ..] | ["buildx", "bake", ..]
            ) =>
        {
            return ("docker_build", target(args, true))
        }
        "cargo" if matches!(args.first(), Some(&"build" | &"b" | &"package" | &"rustc" | &"check")) => "package",
        "xcodebuild" if args.iter().any(|a| matches!(*a, "build" | "archive" | "-exportArchive")) => "package",
        "make" | "gmake"
            if args.iter().any(|a| {
                matches!(*a, "build" | "package" | "release" | "dist" | "bundle")
                    || a.ends_with("-release")
                    || a.ends_with("-image")
            }) =>
        {
            "package"
        }
        "npm" | "pnpm" | "yarn" if package_script(args) => "package",
        "node"
            if matches!(args, [script, rest @ ..]
            if matches!(name(Path::new(script)), "npm-cli.js" | "npm" | "pnpm.cjs" | "pnpm" | "yarn.js" | "yarn")
            && package_script(rest)) =>
        {
            "package"
        }
        _ if compiling(tool, args) => "compiler",
        _ => return ("other", None),
    };
    (kind, target(args, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(args: &[&str]) -> (&'static str, Option<&'static str>) {
        let exe = Path::new(args[0]);
        assert!(needs_args(exe));
        classify(exe, args)
    }

    #[test]
    fn identifies_release_build_and_compiler_targets() {
        assert_eq!(
            task(&[
                "cargo",
                "build",
                "--release",
                "--target",
                "aarch64-apple-darwin",
                "--target=x86_64-apple-darwin"
            ]),
            ("package", Some("arm64 + x86_64"))
        );
        assert_eq!(
            task(&[
                "/tool/bin/rustc",
                "--crate-name",
                "secret",
                "src/lib.rs",
                "--target",
                "x86_64-apple-darwin"
            ]),
            ("compiler", Some("x86_64-apple-darwin"))
        );
        assert_eq!(task(&["clang", "-cc1", "-emit-obj", "obj.c"]).0, "compiler");
        assert_eq!(task(&["swift-frontend", "-c", "a.swift"]).0, "compiler");
        assert_eq!(task(&["node", "/bin/npm-cli.js", "run", "package"]).0, "package");
        assert_eq!(task(&["make", "-C", "clients/desktop", "package"]).0, "package");
    }

    #[test]
    fn probes_and_unrelated_commands_are_not_candidates() {
        for args in [
            &["rustc", "--crate-name", "test", "a.rs", "--print=cfg"][..],
            &["rustc", "--version"],
            &["clang", "-c", "-fsyntax-only", "a.c"],
            &["node", "server.js", "run", "package"],
            &["docker", "buildx", "history", "logs"],
            &["docker", "run", "image", "build"],
        ] {
            assert_eq!(task(args), ("other", None));
        }
        assert_eq!(
            classify(Path::new("/bin/bash"), &["rustc", "--crate-name", "x", "a.rs"]),
            ("other", None)
        );
    }

    #[test]
    fn docker_targets_are_allowlisted_and_vms_do_not_need_arguments() {
        assert_eq!(
            task(&["docker", "build", "--platform", "linux/amd64", "."]),
            ("docker_build", Some("linux/amd64"))
        );
        assert_eq!(
            task(&["docker-buildx", "buildx", "build", "--platform=linux/amd64,linux/arm64", "."]),
            ("docker_build", Some("linux/amd64 + linux/arm64"))
        );
        assert_eq!(task(&["docker", "build", "--platform=private-name"]), ("docker_build", None));
        for vm in ["vmware-vmx", "com.apple.Virtualization.VirtualMachine"] {
            assert!(!needs_args(Path::new(vm)));
            assert_eq!(classify(Path::new(vm), &[]), ("vm", None));
        }
    }
}
