use super::{Runner, Source, Status, Step, Tier};
use anyhow::{Context, Result};
use chrono::{SecondsFormat, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use std::{env, fmt::Write as _, fs, io::Write as _, path::Path};

#[derive(Clone, Copy, Debug, Default, Serialize)]
struct Counts {
    passed: u64,
    failed: u64,
    skipped: u64,
    not_executed: u64,
    env_limited: u64,
}

impl Counts {
    fn from_steps(steps: &[Step]) -> Self {
        let mut count = Self::default();
        for step in steps {
            match step.status {
                Status::Passed => count.passed += 1,
                Status::Failed => count.failed += 1,
                Status::NotExecuted => count.not_executed += 1,
                Status::EnvLimited => count.env_limited += 1,
            }
        }
        count
    }
}

struct Verdict {
    label: &'static str,
    text: &'static str,
    automated: bool,
    full_release: bool,
    live: bool,
}

fn verdict(tier: Tier, source: Source, counts: Counts, observed_live: bool) -> Verdict {
    let live_requested = tier == Tier::L4 && source == Source::LiveProduction;
    let automated = counts.failed == 0
        && counts.env_limited == 0
        && counts.skipped == 0
        && counts.passed > 0
        && (!live_requested || observed_live);
    let full_release = tier == Tier::L3 && automated && counts.not_executed == 0;
    let live = automated && live_requested && observed_live;
    let (label, text) = if !automated {
        ("FAIL", "验证失败")
    } else if live {
        ("LIVE_L4_PASS", "生产只读观测通过")
    } else if tier == Tier::L4 {
        ("HISTORICAL_SNAPSHOT_CHECK_ONLY", "历史快照只读检查完成")
    } else if tier == Tier::L3 && !full_release {
        (
            "ISOLATED_PASS_PENDING_LIVE_ACCEPTANCE",
            "隔离自动化门禁通过，实机与付费模型验收待授权",
        )
    } else {
        ("AUTOMATED_PASS", "自动化验证通过")
    };
    Verdict {
        label,
        text,
        automated,
        full_release,
        live,
    }
}

pub(super) fn write(
    runner: &Runner,
    repo: Value,
    seconds: f64,
    observed_live: bool,
) -> Result<i32> {
    let tier = runner.options.tier;
    let tier_name = tier.label();
    let counts = Counts::from_steps(&runner.steps);
    let verdict = verdict(tier, runner.options.source_kind, counts, observed_live);
    let help = json!({
        "os": format!("{} ({})", crate::common::host_os(&runner.env), env::consts::ARCH),
        "rustc": runner.tool_version("rustc", &["--version"]),
        "cargo": runner.tool_version("cargo", &["--version"]),
        "clippy": runner.tool_version("cargo", &["clippy", "--version"]),
        "node": runner.tool_version("node", &["--version"]),
        "offline_registry": runner.offline,
        "maintenance_cli": env!("CARGO_PKG_VERSION"),
    });
    let time = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, false);
    let samples: u64 = runner.steps.iter().map(|step| step.sample_count).sum();
    let document = json!({
        "schema_version": 2,
        "tier": tier_name,
        "verdict": verdict.label,
        "passed": verdict.automated,
        "automated_passed": verdict.automated,
        "full_release_accepted": verdict.full_release,
        "live_production_verified": verdict.live,
        "generated_at": time,
        "duration_seconds": seconds,
        "version": repo["version"],
        "display_version": repo["display_version"],
        "git_sha": repo["git_sha"],
        "git_branch": repo["git_branch"],
        "git_dirty": repo["git_dirty"],
        "native_ocr": runner.options.features == super::Features::NativeOcr,
        "environment": help,
        "summary": counts,
        "total_samples": samples,
        "steps": runner.steps,
    });
    let out_json = runner.options.out_json.clone().unwrap_or_else(|| {
        runner
            .root
            .join("test-results")
            .join(format!("verify-{tier_name}-latest.json"))
    });
    if tier == Tier::L4
        && let Some(input) = &runner.options.db
        && let (Ok(input), Ok(output)) = (input.canonicalize(), out_json.canonicalize())
    {
        anyhow::ensure!(
            input != output,
            "L4 report output cannot replace the input database"
        );
    }
    let mut bytes = serde_json::to_vec_pretty(&document)?;
    bytes.push(b'\n');
    write_file(&out_json, &bytes)?;

    let markdown = render(&document, &verdict, &runner.steps, counts);
    if runner.options.write_report {
        write_file(&runner.root.join("TEST_REPORT.md"), markdown.as_bytes())?;
    }
    print!("{markdown}");
    if env::var_os("GITHUB_ACTIONS").as_deref() == Some("true".as_ref()) {
        for step in &runner.steps {
            if matches!(step.status, Status::Failed | Status::EnvLimited) {
                let message: String = step.note().chars().take(400).collect();
                println!("::error title={}::{}", step.name, github_escape(&message));
            }
        }
    }
    Ok(if verdict.automated { 0 } else { 1 })
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.persist(path)
        .with_context(|| format!("write {}", path.display()))?;
    Ok(())
}

fn github_escape(value: &str) -> String {
    value
        .replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

fn md_cell(text: &str) -> String {
    text.replace(['\r', '\n'], " ").replace('|', "\\|")
}

fn render(report: &Value, verdict: &Verdict, steps: &[Step], counts: Counts) -> String {
    let mut out = String::new();
    let text = |name: &str| report[name].as_str().unwrap_or("unknown");
    let tools = |name: &str| {
        report["environment"][name]
            .as_str()
            .unwrap_or("unavailable")
    };
    writeln!(out, "# Answer Autopilot 自动化验证报告（{}）", text("tier")).unwrap();
    out.push_str("\n> 由 `aa-maintain verify --write-report` 自动生成。\n\n## 运行元数据\n\n");
    writeln!(out, "- **结论**  **{}（{}）**", verdict.text, verdict.label).unwrap();
    writeln!(out, "- **验收状态**  `automated_passed={}` | `full_release_accepted={}` | `live_production_verified={}`",
             verdict.automated, verdict.full_release, verdict.live).unwrap();
    writeln!(
        out,
        "- **验证等级与特性**  `{}`，`native_ocr={}`",
        text("tier"),
        report["native_ocr"]
    )
    .unwrap();
    writeln!(
        out,
        "- **版本与提交**  `{}`（branch `{}`，dirty `{}`）",
        text("display_version"),
        text("git_branch"),
        report["git_dirty"]
    )
    .unwrap();
    writeln!(
        out,
        "- **运行时间**  `{}`（总耗时 `{} s`，样本与用例 `{}`）",
        text("generated_at"),
        report["duration_seconds"],
        report["total_samples"]
    )
    .unwrap();
    writeln!(
        out,
        "- **运行环境**  `{}` | `{}` | `{}` | Node `{}` | 维护工具 `{}`",
        tools("os"),
        tools("rustc"),
        tools("clippy"),
        tools("node"),
        tools("maintenance_cli")
    )
    .unwrap();
    writeln!(
        out,
        "- **统计汇总**  通过 `{}` | 失败 `{}` | 跳过 `{}` | 未执行 `{}` | 环境受限 `{}`",
        counts.passed, counts.failed, counts.skipped, counts.not_executed, counts.env_limited
    )
    .unwrap();
    out.push_str("\n## 分项验证结果\n\n| 检查项 | 状态 | 样本/用例数 | 耗时 (s) | 说明 / 失败原因 |\n| --- | --- | ---: | ---: | --- |\n");
    for step in steps {
        writeln!(
            out,
            "| `{}` | `{}` | {} | {:.3} | {} |",
            step.name,
            step.status.label(),
            step.sample_count,
            step.duration_seconds,
            md_cell(step.note())
        )
        .unwrap();
    }
    out.push_str(concat!(
        "\n## 证据边界\n\n",
        "- 自动化回归、性能基准与更新演练在隔离环境运行，付费模型调用数为 0，正式答疑群消息发送数为 0。\n",
        "- 完整发布验收需要另行完成授权的测试群实机收发和受控模型抽检。\n",
        "- 本地结果记录本次运行。远程 GitHub Actions CI 使用独立运行记录。\n",
        "- 故障样本目录内标为 `reproducible_offline: false` 的项目需按 `docs/smoke-test-wechat.md` 完成受控验收。\n",
        "- `aa-maintain metrics` 读取生产数据、账单与独立人工抽检。生产 L4 还检查工作进程和各启用群在本次服务启动后的最近读取结果。成功读群不代表已有真实来单或已确认答案正确。\n",
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_distinguishes_historical_isolated_and_unavailable_live_evidence() {
        let prior = Counts {
            passed: 2,
            not_executed: 1,
            ..Counts::default()
        };
        assert_eq!(
            verdict(Tier::L4, Source::HistoricalSnapshot, prior, false).label,
            "HISTORICAL_SNAPSHOT_CHECK_ONLY"
        );
        assert_eq!(
            verdict(Tier::L3, Source::HistoricalSnapshot, prior, false).label,
            "ISOLATED_PASS_PENDING_LIVE_ACCEPTANCE"
        );
        let unavailable = Counts {
            passed: 2,
            env_limited: 1,
            ..Counts::default()
        };
        let result = verdict(Tier::L4, Source::LiveProduction, unavailable, false);
        assert_eq!(result.label, "FAIL");
        assert!(!result.automated);
        assert!(!result.live);
        let observed = Counts {
            passed: 3,
            ..Counts::default()
        };
        assert_eq!(
            verdict(Tier::L4, Source::LiveProduction, observed, true).label,
            "LIVE_L4_PASS"
        );
    }

    #[test]
    fn skipped_or_unavailable_required_steps_cannot_pass() {
        for counts in [
            Counts {
                passed: 1,
                skipped: 1,
                ..Counts::default()
            },
            Counts {
                passed: 1,
                env_limited: 1,
                ..Counts::default()
            },
        ] {
            assert!(!verdict(Tier::L1, Source::HistoricalSnapshot, counts, false).automated);
        }
    }
}
