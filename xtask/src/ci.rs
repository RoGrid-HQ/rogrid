use std::io::ErrorKind;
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
    optional: bool,
) -> Result<()> {
    println!("\n[ci {index}/{total}] {label}");
    let status = match Command::new(program)
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .status()
    {
        Ok(s) => s,
        Err(err) if optional && err.kind() == ErrorKind::NotFound => {
            println!("[ci {index}/{total}] skipped (`{program}` not found on PATH)");
            return Ok(());
        }
        Err(err) => return Err(err).with_context(|| format!("failed to spawn `{program}`")),
    };

    if !status.success() {
        bail!("[ci {index}/{total}] `{label}` failed with exit status {status}");
    }
    Ok(())
}

pub fn run_ci(root: &Path) -> Result<()> {
    let steps: &[(&str, &str, &[&str], bool)] = &[
        (
            "Format check (cargo fmt)",
            "cargo",
            &["fmt", "--all", "--", "--check"],
            false,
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
            false,
        ),
        (
            "Rust workspace tests (including Luau syntax check)",
            "cargo",
            &["test", "--workspace", "--locked"],
            false,
        ),
        (
            "Luau runtime tests (Lune)",
            "lune",
            &["run", "tests/luau/runtime.spec.luau"],
            false,
        ),
        (
            "Luau buffer wire codec tests (Lune)",
            "lune",
            &["run", "tests/luau/codec.spec.luau"],
            false,
        ),
        (
            "Luau submodules & non-yielding client state tests (Lune)",
            "lune",
            &["run", "tests/luau/submodules.spec.luau"],
            false,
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
            false,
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
            false,
        ),
        (
            "E2E verification of examples/basic (Lune)",
            "lune",
            &["run", "tests/luau/e2e_example.spec.luau"],
            false,
        ),
        (
            "Inspector UI JS tests (Node)",
            "node",
            &["--test", "tests/web/inspector.spec.mjs"],
            true,
        ),
    ];

    let total = steps.len();
    for (i, (label, program, args, optional)) in steps.iter().enumerate() {
        run_step(root, i + 1, total, label, program, args, *optional)?;
    }

    println!("\n[ci] All {total} checks passed.");
    Ok(())
}
