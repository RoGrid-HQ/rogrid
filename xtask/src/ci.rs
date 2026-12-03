use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

fn run_step(
    root: &Path,
    index: usize,
    total: usize,
    label: &str,
    program: &str,
    args: &[&str],
) -> Result<()> {
    println!("\n[ci {index}/{total}] {label}");
    let status = Command::new(program)
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .status()
        .with_context(|| format!("failed to spawn `{program}`"))?;

    if !status.success() {
        bail!("[ci {index}/{total}] `{label}` failed with exit status {status}");
    }
    Ok(())
}

pub fn run_ci(root: &Path) -> Result<()> {
    let steps: &[(&str, &str, &[&str])] = &[
        (
            "Format check (cargo fmt)",
            "cargo",
            &["fmt", "--all", "--", "--check"],
        ),
        (
            "Clippy lints",
            "cargo",
            &[
                "clippy",
                "--workspace",
                "--all-targets",
                "--locked",
                "--",
                "-D",
                "warnings",
            ],
        ),
        (
            "Rust workspace tests (including Luau syntax check)",
            "cargo",
            &["test", "--workspace", "--locked"],
        ),
        (
            "Luau runtime tests (Lune)",
            "lune",
            &["run", "tests/luau/runtime.spec.luau"],
        ),
        (
            "Check examples/basic with local binary",
            "cargo",
            &[
                "run",
                "--locked",
                "-p",
                "rogrid",
                "--",
                "check",
                "examples/basic",
            ],
        ),
        (
            "Build examples/basic with local binary",
            "cargo",
            &[
                "run",
                "--locked",
                "-p",
                "rogrid",
                "--",
                "build",
                "examples/basic",
            ],
        ),
        (
            "E2E verification of examples/basic (Lune)",
            "lune",
            &["run", "tests/luau/e2e_example.spec.luau"],
        ),
    ];

    let total = steps.len();
    for (i, (label, program, args)) in steps.iter().enumerate() {
        run_step(root, i + 1, total, label, program, args)?;
    }

    println!("\n[ci] All {total} checks passed.");
    Ok(())
}
