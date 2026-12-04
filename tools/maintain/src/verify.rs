use crate::common;
use anyhow::{Context, Result};
use clap::{Parser, ValueEnum};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::Instant;
use std::{env, fs, io};

mod checks;
mod observe;
mod release;
mod report;

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
enum Tier {
    #[value(name = "L1")]
    L1,
    #[value(name = "L2")]
    L2,
    #[value(name = "L3")]
    L3,
    #[value(name = "L4")]
    L4,
}

impl Tier {
    fn label(self) -> &'static str {
        match self {
            Self::L1 => "L1",
            Self::L2 => "L2",
            Self::L3 => "L3",
            Self::L4 => "L4",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
enum Features {
    Default,
    NativeOcr,
}

impl Features {
    fn label(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::NativeOcr => "native-ocr",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
enum Source {
    #[value(name = "historical_snapshot")]
    HistoricalSnapshot,
    #[value(name = "live_production")]
    LiveProduction,
}

impl Source {
    fn label(self) -> &'static str {
        match self {
            Self::HistoricalSnapshot => "historical_snapshot",
            Self::LiveProduction => "live_production",
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "aa-maintain verify",
    about = "Run tiered verification and write a structured report"
)]
struct Options {
    #[arg(long, value_enum, default_value = "L1")]
    tier: Tier,
    #[arg(long, value_enum, default_value = "default")]
    features: Features,
    #[arg(
        long,
        help = "Performance baseline (default: benchmarks/baseline.json)"
    )]
    baseline: Option<PathBuf>,
    #[arg(long, default_value_t = 15)]
    bench_iterations: usize,
    #[arg(long, help = "Read-only SQLite database for L4")]
    db: Option<PathBuf>,
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    reviews: Option<PathBuf>,
    #[arg(long, value_enum, default_value = "historical_snapshot")]
    source_kind: Source,
    #[arg(long, default_value_t = 8770)]
    port: u16,
    #[arg(long)]
    out_json: Option<PathBuf>,
    #[arg(long, help = "Write TEST_REPORT.md at the repository root")]
    write_report: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Passed,
    Failed,
    NotExecuted,
    EnvLimited,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::NotExecuted => "not_executed",
            Self::EnvLimited => "env_limited",
        }
    }
}

#[derive(Debug, Serialize)]
struct Step {
    name: String,
    status: Status,
    duration_seconds: f64,
    sample_count: u64,
    details: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure_reason: Option<String>,
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

impl Step {
    fn new(
        name: impl Into<String>,
        status: Status,
        duration: f64,
        samples: u64,
        details: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            status,
            duration_seconds: duration,
            sample_count: samples,
            details: details.into(),
            failure_reason: None,
            extra: Default::default(),
        }
    }

    fn failure(mut self, reason: impl Into<String>) -> Self {
        self.failure_reason = Some(reason.into());
        self
    }

    fn extra(mut self, key: &str, value: Value) -> Self {
        self.extra.insert(key.to_owned(), value);
        self
    }

    fn note(&self) -> &str {
        self.failure_reason
            .as_deref()
            .or_else(|| (!self.details.is_empty()).then_some(self.details.as_str()))
            .unwrap_or("-")
    }
}

fn elapsed(start: Instant) -> f64 {
    (start.elapsed().as_secs_f64() * 1000.0).round() / 1000.0
}

struct Capture {
    code: ExitStatus,
    stdout: String,
    stderr: String,
}

impl Capture {
    fn read(command: &mut Command) -> io::Result<Self> {
        let output = command.stdin(Stdio::null()).output()?;
        Ok(Self {
            code: output.status,
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn summary(&self, limit: usize) -> String {
        let raw = format!("{}\n{}", self.stdout.trim(), self.stderr.trim());
        if raw.trim().is_empty() {
            return format!("process exited with {}", self.code);
        }
        let text = raw.trim();
        let skip = text.chars().count().saturating_sub(limit);
        text.chars().skip(skip).collect()
    }

    fn verify_success(&self, name: &str) -> Result<()> {
        anyhow::ensure!(self.code.success(), "{name}: {}", self.summary(800));
        Ok(())
    }
}

struct Runner {
    root: PathBuf,
    env: BTreeMap<String, String>,
    offline: bool,
    options: Options,
    steps: Vec<Step>,
    executed: HashSet<String>,
}

impl Runner {
    fn push(&mut self, step: Step) {
        self.steps.push(step);
    }

    fn command(&self, name: impl AsRef<OsStr>) -> Command {
        let name = name.as_ref();
        let binary = name
            .to_str()
            .filter(|name| Path::new(name).components().count() == 1)
            .map_or_else(
                || PathBuf::from(name),
                |name| common::executable(name, &self.env),
            );
        let mut command = Command::new(binary);
        command
            .current_dir(&self.root)
            .envs(&self.env)
            .env("CARGO_TERM_COLOR", "never");
        command
    }

    fn cargo(&self, task: &str, maintenance: bool) -> Command {
        let manifest = if maintenance {
            "tools/maintain/Cargo.toml"
        } else {
            "rust/Cargo.toml"
        };
        let mut command = self.command("cargo");
        command
            .arg(task)
            .arg("--manifest-path")
            .arg(self.root.join(manifest))
            .arg("--locked");
        if self.offline {
            command.arg("--offline");
        }
        if maintenance {
            // Apply the same checkout-local target directory as the `cargo aa` alias.
            command
                .arg("--target-dir")
                .arg(self.root.join("target/aa-maintain"));
        } else if self.options.features == Features::NativeOcr {
            command.args(["--features", "native-ocr"]);
        }
        command
    }

    /// The native vision crate is a separate package; its unit tests need the OCR feature.
    fn vision_cargo(&self, task: &str) -> Command {
        let mut command = self.command("cargo");
        command
            .arg(task)
            .arg("--manifest-path")
            .arg(self.root.join("rust/vision/Cargo.toml"))
            .arg("--locked");
        if self.offline {
            command.arg("--offline");
        }
        command.args(["--features", "ocr"]);
        command
    }

    /// Like `run_check`, but a build with missing-crate diagnostics before tests start
    /// can be retried once with fewer jobs. Retain the first failure for diagnosis.
    fn run_cargo_check(
        &mut self,
        name: &str,
        make: impl Fn(&Self) -> Command,
        accept: impl FnOnce(&mut Self, Capture, f64) -> Step,
    ) {
        let start = Instant::now();
        let mut retry = None;
        let captured = Capture::read(&mut make(self)).and_then(|first| {
            if first.code.success() || !checks::starved_link(&first.stderr, &first.stdout) {
                return Ok(first);
            }
            let Some(jobs) = checks::retry_jobs(
                self.env.get("CARGO_BUILD_JOBS").map(String::as_str),
                std::thread::available_parallelism().map_or(1, |n| n.get() as u32),
            ) else {
                return Ok(first);
            };
            retry = Some((jobs, first.summary(800)));
            let mut again = make(self);
            again.env("CARGO_BUILD_JOBS", jobs.to_string());
            Capture::read(&mut again)
        });
        let step = match captured {
            Ok(capture) => accept(self, capture, elapsed(start)),
            Err(err) => Step::new(name, Status::EnvLimited, elapsed(start), 0, "")
                .failure(format!("cannot start cargo: {err}")),
        };
        self.push(if let Some((jobs, first_failure)) = retry {
            let details = format!(
                "{}; rebuilt with {jobs} jobs after missing-crate diagnostics",
                step.details
            );
            Step { details, ..step }
                .extra("build_retry_jobs", jobs.into())
                .extra("build_first_failure", first_failure.into())
        } else {
            step
        });
    }

    fn own_command(&self, subcommand: &str) -> Result<Command> {
        let mut command =
            self.command(env::current_exe().context("locate maintenance executable")?);
        command.arg(subcommand);
        Ok(command)
    }

    fn run_check(
        &mut self,
        name: &str,
        mut command: Command,
        accept: impl FnOnce(&mut Self, Capture, f64) -> Step,
    ) {
        let start = Instant::now();
        let step = match Capture::read(&mut command) {
            Ok(capture) => accept(self, capture, elapsed(start)),
            Err(err) => Step::new(name, Status::EnvLimited, elapsed(start), 0, "")
                .failure(format!("cannot start {:?}: {err}", command.get_program())),
        };
        self.push(step);
    }

    fn tool_version(&self, program: &str, args: &[&str]) -> String {
        common::tool_version(program, args, &self.env)
    }
}

fn load_json(path: &Path) -> Result<Value> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
}

pub fn run(args: &[String]) -> Result<i32> {
    let options = match Options::try_parse_from(
        std::iter::once("verify").chain(args.iter().map(String::as_str)),
    ) {
        Ok(options) => options,
        Err(err) => {
            let code = err.exit_code();
            err.print()?;
            return Ok(code);
        }
    };
    let root = common::root();
    let repo = common::git_info()?;
    let (env, offline, setup_error) = if options.tier == Tier::L4 {
        (BTreeMap::new(), false, None)
    } else {
        match common::build_rust_env(options.features == Features::NativeOcr) {
            Ok((env, offline)) => (env, offline, None),
            Err(error) => (BTreeMap::new(), false, Some(error)),
        }
    };
    let mut runner = Runner {
        root,
        env,
        offline,
        options,
        steps: Vec::new(),
        executed: HashSet::new(),
    };
    let start = Instant::now();
    let verified_live = if let Some(error) = setup_error {
        runner.push(
            Step::new("rust_toolchain_environment", Status::EnvLimited, 0.0, 0, "")
                .failure(format!("{error:#}")),
        );
        false
    } else if runner.options.tier == Tier::L4 {
        observe::run(&mut runner)
    } else {
        checks::run(&mut runner);
        if runner.options.tier == Tier::L3 {
            release::run(&mut runner, &repo);
        }
        false
    };
    report::write(&runner, repo, elapsed(start), verified_live)
}

fn command_status(ok: bool) -> Status {
    if ok { Status::Passed } else { Status::Failed }
}

fn path_or_cwd(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).with_context(|| format!("resolve {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maintenance_tests_build_in_the_current_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let runner = Runner {
            root: dir.path().join("current"),
            env: BTreeMap::from([(
                "CARGO_TARGET_DIR".into(),
                dir.path().join("shared").to_string_lossy().into_owned(),
            )]),
            offline: true,
            options: Options::try_parse_from(["verify", "--features", "native-ocr"]).unwrap(),
            steps: vec![],
            executed: HashSet::new(),
        };
        let command = runner.cargo("test", true);
        let args: Vec<_> = command.get_args().collect();
        let position = args.iter().position(|arg| *arg == "--target-dir").unwrap();
        assert_eq!(
            args[position + 1],
            runner.root.join("target/aa-maintain").as_os_str()
        );
        let vision = runner.vision_cargo("test");
        let args: Vec<_> = vision.get_args().collect();
        assert!(args.windows(2).any(|args| args == ["--features", "ocr"]));
        assert!(args.contains(&OsStr::new("--offline")));
    }
}
