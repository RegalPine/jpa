# WP-P1-010 Desktop 入口 —— 验收证据

依据 `JPA-09-002` §16.2；范围 `JPA-09-005` §4.2 WP-P1-010（eframe 骨架 + 一级导航 + 任务面板 + 双入口 parity）。

## 1. 代码版本

Git `37b6c80` + 未提交工作区改动。实现位于 `crates/app-desktop/src/`（package `jpa-app-desktop`，binary `jpa-desktop`），依赖 `eframe 0.37`（`default-features=false` + `glow` + `default_fonts`，避开 wgpu 重依赖）。

## 2. 构建结果

`check / clippy -D warnings / build --release` PASS（`docs/reports/evidence/20261128T233344Z/0{2,3,5}-*.log`）。计划 §11 预留的降级方案（eframe 编译受阻则改 feature 门控）**未启用**——本机原生编译通过，无需降级。

## 3. 测试报告

| 目标 | 结果 | 覆盖点 |
|---|---|---|
| `jpa-app-desktop` 单元测试 | **12 passed** | 12 项一级导航按规范顺序、仅 3 项实装、预留项携带显式未实现说明、事件队列有序且只消费一次、溢出丢最旧并计数、脱敏值屏蔽路径 |
| `tests/offscreen.rs` | **6 passed** | `a_frame_renders_headlessly_with_all_twelve_nav_entries`、`clicking_a_live_nav_item_switches_the_view`、`reserved_nav_items_are_not_clickable`、`tasks_view_renders_empty_state_and_then_a_real_row`、`progress_events_from_the_worker_thread_reach_the_ui_on_the_next_frame`、`overview_refresh_populates_doctor_snapshot_and_counters` |
| `tests/isolation.rs` | **2 passed** | `ui_frames_stay_responsive_while_the_cpu_pool_is_saturated`、`event_driven_refresh_does_not_poll_the_service_from_the_render_path` |
| `tests/parity.rs` | **2 passed** | `desktop_scenario_matches_the_shared_baseline`、`desktop_counters_cover_the_eleven_parity_fields`（DoD1） |

全部 UI 断言通过 `egui::Context::run(RawInput)` 离屏执行，**不自动弹出真实窗口**；`shapes > 0` 断言保证每帧确实产出绘制图元而非空跑。

## 4. 测试数据版本

- 一级导航取 `JPA-06-001` §6.1 的 12 项，实装 `Overview / Tasks / Settings`（`nav.rs:59 IMPLEMENTED`），其余 9 项显式标注「未实现（P1 仅实装 …）」，不伪装能力
- 双入口 parity 基线取 POC-01 §5.7 的 **11 项计数法**（`ParityCounters`，由 `application/tests` 的 `parity_counters_have_eleven_fields` 锁定字段数）

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-app-desktop --all-features`；无窗口服务器/无 GPU 上下文参与（glow 后端仅在 release 构建链接，测试走离屏 `Context`）。

## 6. 性能数据

CPU 池满载期间的帧间隔断言（`isolation.rs`，判定即用例内 assert，非人工读数）：

- 帧间隔 **p99 < 100 ms**（`FRAME_P99_LIMIT_MS`）
- 最差帧 **< 250 ms**（`FRAME_MAX_LIMIT_MS`）
- 末帧绘制图元数 `shapes > 0`

实测数值由用例以「DoD3 帧间隔（ms）：帧数 …，p50 …，p99 …，max …」形式打印；本轮 11 步门禁 PASS，说明断言成立。口径说明：骨架阶段无真实渲染后端，该耗时是布局 + 绘制指令生成，不代表 GPU 呈现延迟——登记为已知限制。

## 7. 已知限制

1. 未弹真实窗口，因此窗口生命周期、DPI 缩放、系统字体回退、托盘/菜单等未验证。
2. 帧间隔指标只覆盖 UI 线程的指令生成，不含合成与呈现。
3. 9 项一级导航为占位，无对应视图；`Analysis / Findings / Datasources` 等随 P2/P3 补齐。
4. `eframe` 属新增重依赖，风险已登记（风险登记表新增条目）。

## 8. 验收结论

**ACCEPTED**。验收标准「桌面端可视化入口可运行」由 22 个 UI 相关断言（12 单测 + 6 离屏 + 2 隔离 + 2 parity）实证，且满足 DoD1（与 CLI 对同一用例断言完全一致的 11 项计数与 DTO 摘要）与 DoD3（满载期间 UI 不卡死）。不属于 §16.3「仅通过单元测试」——离屏渲染真实产出绘制图元并驱动事件通道。
