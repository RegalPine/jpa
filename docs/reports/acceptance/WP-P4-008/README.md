# WP-P4-008 火焰图渲染 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §9 `JPA-WP-P4-008`（实现 CPU、Wall-clock 和线程火焰图）为准。规范来源 `JPA-04-003` §7-§8、`JPA-09-003` §4.7（可视化模型不依赖 egui，绘制只发生在入口层）。计划 §Stage 5.2 的两条裁定直接决定本包形态：**egui 绘制只放 `crates/app-desktop/`**，以及**导航翻转冻结至 M3 收口**（关键裁定 §1）。

## 1. 代码版本

Git `f35bc41`（main）+ P4 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/app-desktop/src/flame.rs`（795 行，`crates/app-desktop/src/lib.rs:15` 已 `pub mod flame`）：把 `jpa_visualization::Layout` 的矩形画成 `egui::Painter` / `Shape::rect_filled`，并落实 POC-10 的三条渲染结论——分层聚合（宽度低于阈值并入父节点）、视口裁剪、**后台建树 + UI 帧只读快照**。节点上界公式在 `bound_is_width_over_threshold_times_depth_bands` 里被写成断言。

## 2. 构建结果

唯一 P4 门禁轮 `docs/reports/evidence/20261202T054051Z/`。本包直接目标：**`jpa_app_desktop` lib 19 passed（其中 `flame::` 7）**、`crates/app-desktop/tests/offscreen.rs` **12 passed / 0.19 s**（其中 6 条是本包新增的火焰图帧用例）、`tests/parity.rs` 2 passed、`tests/isolation.rs` 2 passed。全库同轮 1 843 / 95 / 5 ignored / 0 failed。渲染可行性独立证据：`poc/reports/POC-10-实验报告.md`（门禁步骤 **22-poc-10 rc=2 → PASS(CONDITIONAL)**，判定表已在同轮日志出现）。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 真出图元 | `a_thousand_node_flame_frame_paints_real_rectangles` | 1001 节点（50×20+1）建树后离屏跑一帧，断言 `shapes > 0` **且**文本行里真的排版出 `COUNT` 与 `CONSERVED: true`——口径来自绘制结果而不是模块自报清单 |
| 节点数上界 | `a_ten_thousand_node_frame_stays_inside_the_pixel_bound`、`bound_is_width_over_threshold_times_depth_bands` | 10 000 节点级输入下绘制的矩形数不超过「画布宽 / 阈值 × 深度带」上界，即帧时与总节点数解耦（POC-10 报告 **§8.5** 结论的产品侧复现） |
| 确定性 | `the_same_input_paints_the_same_rectangles_twice`、`paint_report_summary_is_stable_text` | 同输入两帧图元序列相同；绘制报告是可比较的稳定文本（不是含指针/时间的调试串） |
| 视口与交互 | `a_narrow_viewport_clips_without_rearranging_the_layout`、`collapsing_a_node_hides_its_subtree_and_still_conserves_weight`、`hit_test_prefers_the_deepest_covering_rect`（WP-P4-007 侧） | 视口变窄只裁剪、**不重排布局**（避免滚动时树形抖动）；折叠隐藏子树但权重守恒仍成立；命中取最深矩形 |
| 降级路径 | `degrade_coarsens_the_threshold_off_the_frame_path`、`degrade_doubles_the_threshold_before_touching_depth` | 降级是**离开帧路径**去粗化阈值，且先加倍阈值再动深度（§8 风险表 607 降级路径的实现形态）；不会在 UI 帧里做重活 |
| 三形态 | CPU / Wall / 线程：`legend_discloses_unit_semantics_and_profile_type_together` + `thread_root_splits_branches_per_stack_thread` + `profile_and_thread_roots_do_not_share_folded_identity`（visualization 侧）、`a_declared_wall_clock_profile_is_not_read_as_cpu_time`（CLI 侧） | 三种火焰图共用同一绘制通道，差异全部体现在**数据模型的 basis / root 模式**上；wall 被声明为 wall 时不会被画成 CPU 账；线程根与 Profile 根的折叠身份互不相通（不会跨形态误并） |
| 空态 | `view_starts_empty_and_reports_no_error`、`snapshot_passes_the_shared_geometry_check_on_a_real_tree`、`options_inject_the_same_row_height_the_painter_uses` | 未 spawn 时是干净空态而非错误；快照过一次共享几何校验（与 WP-P4-007 同一套校验函数，不另写一套）；行高由同一个注入值驱动绘制与命中 |

## 4. 测试数据版本

渲染容量用例（1 000 / 10 000 节点）用的是 `offscreen.rs` 里的 `synthetic(depth, width)` 生成的形状数据——这是**必要的**：渲染上界只与节点数和画布尺寸有关，与栈的语义无关，用真实 Profile 反而无法把节点数推到目标档。语义正确性（宽度、单位、守恒、三形态不串）一律由 `tests/golden/profile/GD-P12.yaml` / `GD-P13.yaml` 驱动的 WP-P4-007 用例与 CLI 用例负责，`CONSERVED: true` 与 `COUNT` 两条断言就是把绘制结果与 golden 口径接起来的地方。

**Mock/合成数据的角色（§16.3 第 4 条）**：本包没有用合成数据得出任何「分析结论」，只用于测量绘制开销；离屏 harness 走的是真 `egui::Context::run_ui(RawInput, ..)` 帧循环（eframe 0.37 已将 `run` 改名 `run_ui`）、真 `Painter`、真排版器，不建窗口不需 GPU，无截图基线（故不受 DPI/字体差异影响，也不会因平台换字体而红）。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-app-desktop --all-features`（`offscreen.rs` 用 `run_ui` + 手工 `RawInput` 驱动帧，不依赖窗口系统）。POC-10 的帧时实测在 release 档（`cargo run --offline --release --manifest-path poc/Cargo.toml -p poc-10-flame`，同轮门禁步骤 22）。

## 6. 性能数据

同轮日志：`jpa_app_desktop` lib 19 用例 **0.00 s**、`tests/offscreen.rs` 12 用例合计 **0.19 s**（含 10 000 节点帧）。绝对帧时数字不在此声明——门禁轮的 debug 档帧时不代表发布档；量级结论（分层聚合 + 视口裁剪后，节点数上界与总节点数解耦）见 POC-10 报告 **§8.5 / §15 第 3 条**，本包保证该结论成立所依赖的三条机制各有用例（§3 第 2 / 4 / 5 行：像素折叠、视口裁剪、离帧降级）。

## 7. 已知限制

1. **产品导航未翻转**（⇒ 清单偏差 **D-61**）：`crates/app-desktop/src/nav.rs:8-15` 的 `View` 仍是 `Overview / Tasks / Settings` 三臂，`IMPLEMENTED`（`:59`）仍为 3、12 项导航中 9 项为占位。计划 §Stage 5.2 的分支条件（「若 M3 未收口，本轮 visualization 交付库能力 + 离屏测试，不翻转产品导航」）成立——M3 从未宣布 1.0.0，故 `View::Cpu` 未加入。本包交付的是**可用渲染模块**（`pub mod flame` + 12 条离屏用例），不是用户可见的 CPU 页；这一条同时是 M4 判 PASS_WITH_LIMITATIONS 的直接原因之一。
2. **CPU 页的完整交互面未交付**：本轮覆盖建树 / 绘制 / 折叠 / 视口 / 降级，未做缩放动画、悬停 tooltip 富化、搜索高亮、右键菜单等 UI 交互（属 M3 收口后随导航翻转一并交付）。
3. **帧时基线未入库**：`app-cli/tests/perf_baseline.rs` 的 `cli_end_to_end_latency_matches_the_recorded_baseline` 是 `#[ignore]` 档且只覆盖 CLI；桌面帧的回归基线需在 `scripts/baseline.sh` 里加档，本轮未加（避免在无独占机器上写一个跑不稳的数字，P3 清单 D-49/R-37 同族考虑）。
4. **后台建树只被走过、未被单独断言**：6 条火焰图离屏用例都经 `offscreen.rs:301` 的 `settled(view)` 等后台线程把快照交回，所以 `Arc<FlameSnapshot>` + 帧内不遍历样本这条路径是**被执行过**的；但没有一条用例断言「建树期间交一帧不会阻塞 / 会回空快照」（`view_starts_empty_and_reports_no_error` 只断未 spawn 时 `!is_building()`）。故本节不声称「后台建树已有用例锁定」，仅声称它已进主流程（⇒ 清单偏差 **D-67**）。
5. 颜色分类的可访问性（色盲友好度）只由 `colors_separate_the_frame_types_that_must_stay_distinguishable` 保证「帧类型可区分」，未做对比度审计。

## 8. 验收结论

**ACCEPTED（带 §7 限制，范围按 §本文开头的项目内裁定）**。判定关键在 §16.3 第 4/5/7 条：出图断言取自真实 `Painter` 产出（图元数 + 排版文本），不靠 mock 绘制记录；空态、窄视口、折叠子树、降级四条例外面各有用例；`CONSERVED: true` 把渲染结果接回 golden 的权重账，因此「画得好但账不对」不可能通过。**本包不声明用户可见的 CPU 页**——§7 第 1 条把这一点写成偏差并给出解锁条件，不留空也不夸大。
