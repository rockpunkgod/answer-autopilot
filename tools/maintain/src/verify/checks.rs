use super::{Capture, Runner, Status, Step, Tier, command_status, elapsed, load_json};
use anyhow::{Context, Result};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::HashSet, sync::LazyLock, time::Instant};

const MANAGED_RUST_FMT_FILES: &[&str] = &[
    "rust/build.rs",
    "rust/examples/perf_bench.rs",
    "rust/tests/regression_reading.rs",
    "rust/tests/regression_tickets.rs",
    "rust/tests/regression_vision_text.rs",
    "rust/tests/regression_verification.rs",
    "rust/tests/regression_delivery.rs",
    "rust/tests/regression_infra.rs",
];

static RUST_TESTS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^test\s+(.+?)\s+\.\.\.\s+(ok|FAILED|ignored)\b").unwrap());
static TAP_TESTS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\s*ok[ \t]+\d+[ \t]+-[ \t]+([^\r\n]+)").unwrap());
/// These missing-crate diagnostics sometimes occur under heavy parallel linking.
/// Match actual rustc diagnostic lines, not text inside an assertion or source excerpt.
static STARVED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^error(?:\[E0463\]: can't find crate for `|: crate `[^`\r\n]+` required to be available in rlib format)").unwrap()
});
const RETRY_JOBS: u32 = 4;

pub(super) fn starved_link(stderr: &str, stdout: &str) -> bool {
    STARVED.is_match(stderr)
        && !stderr.contains("error: test failed")
        && !RUST_TESTS.is_match(stdout)
}

pub(super) fn retry_jobs(configured: Option<&str>, available: u32) -> Option<u32> {
    let jobs = match configured {
        None => available,
        Some(value) => match value.parse::<i32>().ok()? {
            n if n > 0 => n as u32,
            n if n < 0 => available.saturating_sub(n.unsigned_abs()),
            _ => return None,
        },
    };
    (jobs > 1).then(|| RETRY_JOBS.min(jobs - 1))
}

pub(super) fn run(runner: &mut Runner) {
    let files: Vec<_> = MANAGED_RUST_FMT_FILES
        .iter()
        .map(|path| runner.root.join(path))
        .filter(|path| path.is_file())
        .collect();
    let mut format = runner.command("rustfmt");
    format
        .args([
            "--edition",
            "2024",
            "--config",
            "newline_style=Unix",
            "--check",
        ])
        .args(&files);
    runner.run_check("rustfmt_managed_files", format, |_, output, duration| {
        let count = files.len();
        result(
            "rustfmt_managed_files",
            output,
            duration,
            count as u64,
            format!("checked {count} managed Rust files"),
            count > 0,
            "no managed Rust files",
        )
    });

    let mut check = runner.cargo("check", false);
    check.args(["--lib", "--bins", "--tests"]);
    runner.run_check("rust_cargo_check", check, |runner, output, duration| {
        result(
            "rust_cargo_check",
            output,
            duration,
            0,
            format!("features={}", runner.options.features.label()),
            true,
            "",
        )
    });

    let mut clippy = runner.cargo("clippy", false);
    clippy.args(["--lib", "--bins", "--tests", "--quiet"]);
    runner.run_check(
        "rust_clippy_static_analysis",
        clippy,
        |_, output, duration| {
            let warnings = output
                .stderr
                .lines()
                .filter(|line| line.starts_with("warning:"))
                .count();
            let details = format!(
                "compile_ok={}, existing_warnings={warnings}",
                output.code.success()
            );
            result(
                "rust_clippy_static_analysis",
                output,
                duration,
                0,
                details,
                true,
                "",
            )
            .extra("warning_count", json!(warnings))
        },
    );

    runner.run_cargo_check(
        "rust_unit_tests",
        |runner| {
            let mut units = runner.cargo("test", false);
            units.args(["--lib", "--bins"]);
            units
        },
        |runner, output, duration| {
            test_result(runner, "rust_unit_tests", output, duration, "unit tests")
        },
    );

    // The native vision crate is a separate package, so its own unit tests need their own run.
    if runner.options.features == super::Features::NativeOcr {
        runner.run_cargo_check(
            "rust_vision_unit_tests",
            |runner| {
                let mut vision = runner.vision_cargo("test");
                vision.arg("--lib");
                vision
            },
            |runner, output, duration| {
                test_result(
                    runner,
                    "rust_vision_unit_tests",
                    output,
                    duration,
                    "vision unit tests",
                )
            },
        );
    }

    let mut js = runner.command("node");
    js.args(["--check", "helpdesk/autopilot/ui/app.js"]);
    runner.run_check("frontend_js_syntax", js, |_, output, duration| {
        result(
            "frontend_js_syntax",
            output,
            duration,
            1,
            "helpdesk/autopilot/ui/app.js syntax".into(),
            true,
            "",
        )
    });

    let mut tap = runner.command("node");
    tap.args([
        "--experimental-vm-modules",
        "--test",
        "--test-reporter=tap",
        "tests/balance_worker.test.cjs",
        "tests/workbench_status.test.cjs",
    ]);
    runner.run_check(
        "js_balance_worker_tests",
        tap,
        |runner, output, duration| {
            let passes = tap_passes(&output.stdout);
            runner
                .executed
                .extend(passes.iter().map(|name| (*name).to_owned()));
            let count = passes.len();
            result(
                "js_balance_worker_tests",
                output,
                duration,
                count as u64,
                format!("{count} tests passed (TAP)"),
                count > 0,
                "no passing TAP tests",
            )
        },
    );

    let mut engineering = runner.cargo("test", true);
    engineering.arg("--all-targets");
    runner.run_check(
        "rust_engineering_tests",
        engineering,
        |runner, output, duration| {
            test_result(
                runner,
                "rust_engineering_tests",
                output,
                duration,
                "maintenance CLI tests",
            )
        },
    );

    let t = Instant::now();
    let privacy = match crate::common::privacy_scan(&runner.root, true) {
        Ok(found) => {
            let passed = found.get("passed").and_then(Value::as_bool) == Some(true);
            let scanner = found["external_scanner"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("builtin");
            let step = Step::new(
                "privacy_and_secret_gate",
                command_status(passed),
                elapsed(t),
                found["scanned_files"].as_u64().unwrap_or_default(),
                format!(
                    "scanned={}, findings={}, external={scanner}",
                    found["scanned_files"], found["finding_count"]
                ),
            );
            if passed {
                step
            } else {
                let items = found["findings"]
                    .as_array()
                    .map(|items| &items[..items.len().min(10)]);
                step.failure(items.map_or_else(
                    || "privacy scan reported failure".to_owned(),
                    |items| json!(items).to_string(),
                ))
            }
        }
        Err(err) => Step::new("privacy_and_secret_gate", Status::Failed, elapsed(t), 0, "")
            .failure(err.to_string()),
    };
    runner.push(privacy);

    if matches!(runner.options.tier, Tier::L2 | Tier::L3) {
        runner.run_cargo_check(
            "rust_fault_regression_suites",
            |runner| {
                let mut regression = runner.cargo("test", false);
                regression.args(["--test", "*"]);
                regression
            },
            |runner, output, duration| {
                test_result(
                    runner,
                    "rust_fault_regression_suites",
                    output,
                    duration,
                    "integration and domain regression tests",
                )
            },
        );
        let t = Instant::now();
        let report =
            load_json(&runner.root.join("tests/fault_samples/catalog.json")).and_then(|catalog| {
                catalog_coverage(
                    &catalog,
                    &runner.executed,
                    runner.options.features == super::Features::NativeOcr,
                    elapsed(t),
                )
            });
        runner.push(report.unwrap_or_else(|err| {
            Step::new(
                "fault_sample_catalog_coverage",
                Status::Failed,
                elapsed(t),
                0,
                "",
            )
            .failure(err.to_string())
        }));
    }
}

fn result(
    name: &str,
    output: Capture,
    duration: f64,
    count: u64,
    details: String,
    condition_met: bool,
    unmet: &str,
) -> Step {
    let step = Step::new(
        name,
        command_status(output.code.success() && condition_met),
        duration,
        count,
        details,
    );
    if !output.code.success() {
        step.failure(output.summary(800))
    } else if !condition_met {
        step.failure(unmet)
    } else {
        step
    }
}

fn test_result(
    runner: &mut Runner,
    name: &str,
    output: Capture,
    duration: f64,
    suite: &str,
) -> Step {
    let (passed, total, ignored) = count_tests(&output.stdout, &mut runner.executed);
    result(
        name,
        output,
        duration,
        total,
        format!("{passed}/{total} {suite} passed, {ignored} ignored"),
        passed > 0,
        "no passing tests were observed",
    )
    .extra("ignored_count", json!(ignored))
}

fn count_tests(output: &str, executed: &mut HashSet<String>) -> (u64, u64, u64) {
    let (mut passed, mut total, mut ignored) = (0, 0, 0);
    for line in RUST_TESTS.captures_iter(output) {
        total += 1;
        match &line[2] {
            "ok" => {
                passed += 1;
                executed.insert(line[1].to_owned());
            }
            "ignored" => ignored += 1,
            _ => (),
        }
    }
    (passed, total, ignored)
}

fn tap_passes(output: &str) -> Vec<&str> {
    TAP_TESTS
        .captures_iter(output)
        .filter_map(|line| {
            let name = line.get(1)?.as_str().trim();
            let directive = name
                .split_once(" # ")
                .map(|(_, suffix)| suffix.to_ascii_uppercase());
            (!directive
                .is_some_and(|suffix| suffix.starts_with("SKIP") || suffix.starts_with("TODO"))
                && !name.is_empty())
            .then_some(name)
        })
        .collect()
}

fn catalog_coverage(
    catalog: &Value,
    executed: &HashSet<String>,
    native_ocr: bool,
    duration: f64,
) -> Result<Step> {
    let cases = catalog["cases"]
        .as_array()
        .context("fault catalog cases must be an array")?;
    anyhow::ensure!(!cases.is_empty(), "fault catalog contains no cases");
    let mut missing = Vec::new();
    let mut feature_skipped = Vec::new();
    let mut gaps = Vec::new();
    let mut covered = 0;
    let mut seen = HashSet::new();
    for case in cases {
        let id = case["case_id"]
            .as_str()
            .context("fault catalog case is missing case_id")?;
        anyhow::ensure!(seen.insert(id), "duplicate fault catalog case {id}");
        let reproducible = case["reproducible_offline"]
            .as_bool()
            .with_context(|| format!("fault case {id} is missing reproducible_offline"))?;
        if !reproducible {
            gaps.push(id);
        } else if case["requires_feature"] == "native-ocr" && !native_ocr {
            feature_skipped.push(id);
        } else if case["test_name"]
            .as_str()
            .is_some_and(|name| executed.contains(name))
        {
            covered += 1;
        } else {
            missing.push(format!(
                "{id} ({})",
                case["test_name"].as_str().unwrap_or("missing test name")
            ));
        }
    }
    let step = Step::new(
        "fault_sample_catalog_coverage",
        command_status(missing.is_empty()),
        duration,
        covered,
        format!(
            "verified={covered}, feature_skipped={}, documented_evidence_gaps={}",
            feature_skipped.len(),
            gaps.len()
        ),
    )
    .extra("feature_skipped_cases", json!(feature_skipped))
    .extra("documented_evidence_gaps", json!(gaps));
    Ok(if missing.is_empty() {
        step
    } else {
        step.failure(format!("missing executed tests: {}", missing.join(", ")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_lost_crates_from_parallel_links_trigger_a_rebuild() {
        assert!(starved_link(
            "error[E0463]: can't find crate for `answer_autopilot`\n",
            ""
        ));
        assert!(starved_link(
            "error: crate `tokio` required to be available in rlib format, but was not found in this form\n",
            ""
        ));
        assert!(!starved_link(
            "error[E0425]: cannot find value `x` in this scope\n",
            ""
        ));
        assert!(!starved_link(
            "thread panicked: can't find crate for `answer_autopilot`\nerror: test failed, to rerun pass `--lib`\n",
            "test fs_read_001 ... FAILED\n"
        ));
        assert!(!starved_link(
            "error[E0463]: can't find crate for `answer_autopilot`\n",
            "test fs_read_001 ... FAILED\n"
        ));
        assert_eq!(retry_jobs(None, 32), Some(4));
        assert_eq!(retry_jobs(None, 2), Some(1));
        assert_eq!(retry_jobs(Some("4"), 32), Some(3));
        assert_eq!(retry_jobs(Some("2"), 32), Some(1));
        assert_eq!(retry_jobs(Some("1"), 32), None);
        assert_eq!(retry_jobs(Some("-2"), 4), Some(1));
    }

    #[test]
    fn rust_runs_do_not_count_ignored_cases_as_catalog_coverage() {
        let mut executed = HashSet::new();
        assert_eq!(
            count_tests(
                "test stable ... ok\ntest unavailable ... ignored\ntest broken ... FAILED\n",
                &mut executed
            ),
            (1, 3, 1)
        );
        let catalog = json!({"cases": [
            {"case_id":"one","reproducible_offline":true,"test_name":"stable"},
            {"case_id":"two","reproducible_offline":true,"test_name":"unavailable"},
            {"case_id":"three","reproducible_offline":true,"test_name":"native","requires_feature":"native-ocr"},
            {"case_id":"four","reproducible_offline":false}
        ]});
        let gate = catalog_coverage(&catalog, &executed, false, 0.0).unwrap();
        assert_eq!(gate.sample_count, 1);
        assert_eq!(gate.status, Status::Failed);
        assert!(gate.note().contains("two (unavailable)"));
        assert_eq!(gate.extra["feature_skipped_cases"], json!(["three"]));
        assert_eq!(gate.extra["documented_evidence_gaps"], json!(["four"]));
    }

    #[test]
    fn node_tap_ignores_skipped_and_todo_tests() {
        let output = "TAP version 13\nok 1 - passed\nok 2 - skipped # SKIP unavailable\nok 3 - planned # TODO fix\nnot ok 4 - failed\n";
        assert_eq!(tap_passes(output), ["passed"]);
    }
}
