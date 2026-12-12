# Answer Autopilot 自动化验证报告（L3）

> 由 `aa-maintain verify --write-report` 自动生成。

## 运行元数据

- **结论**  **隔离自动化门禁通过，实机与付费模型验收待授权（ISOLATED_PASS_PENDING_LIVE_ACCEPTANCE）**
- **验收状态**  `automated_passed=true` | `full_release_accepted=false` | `live_production_verified=false`
- **验证等级与特性**  `L3`，`native_ocr=true`
- **版本与提交**  `1.1.37+58a8762b4ec3`（branch `codex/aa-104-delivery-recovery`，dirty `false`）
- **运行时间**  `2026-12-12T04:06:16+00:00`（总耗时 `251.205 s`，样本与用例 `1074`）
- **运行环境**  `Microsoft Windows [Version 10.0.26300.10251] (x86_64)` | `rustc 1.100.1 (20ddd0171 2026-11-25)` | `clippy 0.1.100 (20ddd01716 2026-11-25)` | Node `v24.19.0` | 维护工具 `0.1.0`
- **统计汇总**  通过 `14` | 失败 `0` | 跳过 `0` | 未执行 `2` | 环境受限 `0`

## 分项验证结果

| 检查项 | 状态 | 样本/用例数 | 耗时 (s) | 说明 / 失败原因 |
| --- | --- | ---: | ---: | --- |
| `rustfmt_managed_files` | `passed` | 8 | 0.134 | checked 8 managed Rust files |
| `rust_cargo_check` | `passed` | 0 | 3.727 | features=native-ocr |
| `rust_clippy_static_analysis` | `passed` | 0 | 4.417 | compile_ok=true, existing_warnings=108 |
| `rust_unit_tests` | `passed` | 101 | 33.172 | 100/101 unit tests passed, 1 ignored |
| `rust_vision_unit_tests` | `passed` | 51 | 22.774 | 51/51 vision unit tests passed, 0 ignored |
| `frontend_js_syntax` | `passed` | 1 | 0.042 | helpdesk/autopilot/ui/app.js syntax |
| `js_balance_worker_tests` | `passed` | 2 | 0.109 | 2 tests passed (TAP) |
| `rust_engineering_tests` | `passed` | 21 | 1.270 | 21/21 maintenance CLI tests passed, 0 ignored |
| `privacy_and_secret_gate` | `passed` | 465 | 0.210 | scanned=465, findings=0, external=builtin |
| `rust_fault_regression_suites` | `passed` | 170 | 45.931 | 170/170 integration and domain regression tests passed, 0 ignored |
| `fault_sample_catalog_coverage` | `passed` | 236 | 0.002 | verified=236, feature_skipped=0, documented_evidence_gaps=7 |
| `release_build_and_version_identity` | `passed` | 1 | 83.636 | display_version="1.1.37+58a8762b4ec3", dirty=false |
| `performance_benchmark_gate` | `passed` | 8 | 55.097 | 8 benchmarks vs baseline (PASS) |
| `isolated_update_and_rollback_rehearsal` | `passed` | 10 | 0.643 | preflight_blocks_in_flight_ticket, preflight_passes_when_idle, dirty_tree_refused_for_formal_package, dev_package_marks_dirty_in_build_txt, package_manifest_and_quality_gate, tampered_package_rejected, online_sqlite_backup_and_layout_resolution, failed_update_quarantined_and_v1_restored_keeping_live_db, irreversible_schema_rollback_guard_enforced, deep_state_diff_blocks_same_id_or_ledger_mutation_until_disaster_auth |
| `live_wecom_test_group_verification` | `not_executed` | 0 | 0.000 | 实机企业微信「测试」群收发验证需在测试群按授权单独执行。 |
| `live_paid_model_evaluation` | `not_executed` | 0 | 0.000 | 真实付费模型的质量与延迟验证需单独授权。 |

## 证据边界

- 自动化回归、性能基准与更新演练在隔离环境运行，付费模型调用数为 0，正式答疑群消息发送数为 0。
- 完整发布验收需要另行完成授权的测试群实机收发和受控模型抽检。
- 本地结果记录本次运行。远程 GitHub Actions CI 使用独立运行记录。
- 故障样本目录内标为 `reproducible_offline: false` 的项目需按 `docs/smoke-test-wechat.md` 完成受控验收。
- `aa-maintain metrics` 读取生产数据、账单与独立人工抽检。当前生产 L4 验收还要求只读探针确认该服务在线。
