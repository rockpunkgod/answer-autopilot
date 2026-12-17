mod bench;
mod common;
mod impact;
mod metrics;
mod ops;
mod verify;
mod watch;

use anyhow::{Result, bail};
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

/// The checkout this binary was built from, when it differs from the one being maintained.
/// Checkouts that share a cargo target directory can leave another checkout's build in
/// place, and cargo then runs that stale tool against these sources.
fn built_elsewhere(root: &Path) -> Option<PathBuf> {
    let built = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2)?;
    different_checkout(built, root)
}

fn different_checkout(built: &Path, root: &Path) -> Option<PathBuf> {
    match (built.canonicalize(), root.canonicalize()) {
        (Ok(a), Ok(b)) if a == b => None,
        // A deleted or moved worktree is not evidence of a match.
        _ => Some(built.to_owned()),
    }
}

fn dispatch() -> Result<i32> {
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "--help".into());
    let args: Vec<_> = args.collect();
    if !matches!(command.as_str(), "--help" | "-h" | "help") {
        let root = common::root();
        if let Some(built) = built_elsewhere(&root) {
            bail!(
                "This aa-maintain was built from {} but is running in {}; cargo reused another checkout's build. Run `cargo aa` from {} so it builds its own tool.",
                built.display(),
                root.display(),
                root.display()
            );
        }
    }
    match command.as_str() {
        "bench" => bench::run(&args),
        "impact" => impact::run(&args),
        "metrics" => metrics::run(&args),
        "ops" => ops::run(&args),
        "verify" => verify::run(&args),
        "watch" => watch::run(&args),
        "--help" | "-h" | "help" => {
            println!(
                "Answer Autopilot maintenance\n\nUsage: cargo aa <command> [options]\n\n  verify   Run a verification tier and write its reports\n  ops      Package, check, update or roll back an installation\n  bench    Measure and compare offline performance\n  metrics  Report business metrics from a read-only snapshot\n  impact   Analyze changed Rust modules\n  watch    Compare pending fixes with production records\n\nUse <command> --help for details."
            );
            Ok(0)
        }
        _ => bail!("Unknown command {command:?}. Run cargo aa --help."),
    }
}

fn main() -> ExitCode {
    match dispatch() {
        Ok(code) => ExitCode::from(code as u8),
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{built_elsewhere, different_checkout};

    #[test]
    fn a_tool_built_from_another_checkout_refuses_to_run() {
        assert_eq!(built_elsewhere(&super::common::root()), None);
        assert!(built_elsewhere(&std::env::temp_dir()).is_some());
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("deleted-worktree");
        assert_eq!(different_checkout(&missing, root.path()), Some(missing));
    }
}
