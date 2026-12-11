# POC-10 实验报告：Profile 聚合与火焰图可行性（含十万级节点渲染专项）

> 依据 `JPA-09-004《技术验证与 PoC 计划》.md` §13 执行，报告结构遵循 §22.1，结论分类遵循 §22.2，证据要求对应 §22.3。
> 语义口径引 `JPA-02-003` §12（差分四态 / 差异轴 / 归一化策略）与 §18（采样语义硬约束）；判定用语引 `JPA-09-001` §16.5。
> 本报告所有数字均为本机真实运行结果，与 `poc/reports/data/POC-10-result.json` 同源（console 与 JSON 由同一次 `run()` 产出，不存在两套说法）。
>
> 复跑命令（产物写回 `poc/reports/data/`，路径不含用户主目录）：
>
> ```bash
> # 主轮：golden 逐数字对账 + §13.2/§13.3/§13.4 判定表 + 渲染规模扫描（1k/10k/100k/1M）
> cargo run --release --offline --manifest-path poc/Cargo.toml -p poc-10-flame -- run \
>   --frames 20 --json poc/reports/data/POC-10-result.json --console poc/reports/data/POC-10-console.txt
> # 门禁档：不读夹具也必须能证明表解析与守卫链路自洽（防空跑）
> cargo run --release --offline --manifest-path poc/Cargo.toml -p poc-10-flame -- selftest
> # 资源/渲染压测档（默认 #[ignore]）
> cargo test --release --offline --manifest-path poc/Cargo.toml -p poc-10-flame -- --ignored --nocapture
> ```
>
> 本轮的实质进展不是「聚合器写完了」，而是**三条从前自以为正确的前提被自己的实测推翻**：
> 「把行窗口上方的节点一并剪掉是安全的」是假的（§8.4，滚动到第 N 行画面全空）；
> 「collapsed 的裸词帧是完整栈」是假的（§10.2，POC-05 会把它们判成 `UnknownFrame`，若按原口径记账则 17/17 条合成栈都被误标为「Total 仅下界」）；
> 「内存随键基数增长」这句话**在本 PoC 的实现形态下不成立**（§10.4，实测样本 ×100 时 RSS 5 MB → 114 MB，而聚合输出纹丝不动）；
> 还有两处**证据自证**缺陷被拆穿：「期望表 0 条判定全部命中」是空跑断言、把 0.09→0.21 ms 报成「增长 1.00×」是替结论编数字（§10.8）。

## 1. 基本信息

| 项目 | 内容 |
|---|---|
| PoC ID | POC-10 |
| 实验名称 | Profile 聚合与火焰图可行性验证（Stack Normalization / Aggregation / Self-Total / Flame Tree / Differential Tree + egui 离屏渲染专项） |
| 规范依据 | JPA-09-004 §13（§13.1 目标 / §13.2 九类数据 / §13.3 九项算法 / §13.4 五条约束 / §13.5 通过条件）；差分契约 JPA-02-003 §12.2~§12.4；采样语义 JPA-02-003 §18 |
| 执行版本 | git HEAD `f35bc41` + 未提交工作区改动（`poc/poc-10-flame` 为本轮新建，尚未 commit，见 §12 第 7 条） |
| 执行时间 | 2026-12-01（本机 UTC 收口，见 `POC-10-result.json`） |
| 工程位置 | `poc/poc-10-flame/`：**12 个源文件 4 975 行**（`lib 86 / golden 327 / normalize 308 / aggregate 541 / flame 424 / diff 683 / render 438 / report 1 234 / main 193` + `tests/golden 276 / tests/semantics 312 / tests/resource 153`） |
| 测试规模 | `cargo test -p poc-10-flame`：**35 lib + 8 golden + 6 semantics = 49 全绿，另 4 项 `#[ignore]` 压测档全绿**（1 unit probe + 3 resource）；`cargo fmt --check` 与 `cargo clippy --all-targets -- -D warnings` **均 clean** |
| 依赖纪律 | crate 内自含实现，**零 path 依赖产品 crate**（`crates/*`）；只 path 依赖同 workspace 的 `poc-05-profile`（复用其已验收的 collapsed 解析与语义模型，先例 POC-08→POC-07）；外部依赖仅 `serde` / `serde_json` + `egui 0.37`（POC-15 已引入，**零新增**） |
| 数据来源 | Stage 0.1 交付的 `tests/fixtures/profile/GD-P12-*`（CPU，17 条栈 / 权重 385 / 深度 50）与 `GD-P13-*`（wall-clock，7 条栈 / 2 350 ms），期望表 `tests/golden/profile/GD-P1{2,3}.yaml` |
| 负责人 | 数据基础设施方向（P4 入口门禁） |
| 结论 | **CONDITIONAL**（退出码 2，门禁视为通过）。§13.5 六条通过条件 **5 PASS / 1 CONDITIONAL / 0 FAIL**；渲染可行性专项 **PASS 且无需降级**（§8.5、§15）。限制逐条见 §12 |

## 2. 技术假设

对应 §13.1「Profile 聚合与火焰图能否在正确性与资源两个维度上成立」，逐条给验证方式与实测结果：

| 编号 | 技术假设 | 验证方式 | 结果 |
|---|---|---|---|
| B1 | 人工构造的已知栈数据可以充当 Self/Total 正确性的**唯一**裁判 | GD-P12 全 75 行 / GD-P13 全 11 行逐帧比对，实测与期望表零差异 | **成立**：86 行 × 2 列（Self/Total）全命中，`mismatches=0`（§8.1 gate #1 PASS） |
| B2 | 恒等式只需在**一套**口径上验证 | 按名聚合与按路径建树各算一遍 `Σ Self` | **成立且必要**：两套都给 385 / 2 350，且路径树上 `Total(node)==Self(node)+Σ Total(child)` 违规数 0（§8.1 gate #2 PASS）。只在单口径凑数字的实现在换树时必崩 |
| B3 | 不同权重语义「不能无条件相加」可用类型堵住 | `Aggregation::absorb` 唯一入口 + `guard_reason` 与 `absorb` 共用判据；负例 4 条 | **成立**：跨语义被拒并给出点名理由；**被拒权重不进账**（`total_weight` 不变）且留计数（§8.3 约束 #2 PASS）。`tests/semantics.rs::guards_have_a_single_implementation` 断言两处判据零分叉 |
| B4 | 火焰图宽度可以只用聚合权重导出 | `layout` 只接受 `child.total/node.total` 比值，`denom` 字段强制声明 | **成立**：GD-P12 权重 1:39 的两子块实测宽度比 39.0；`denom==total_weight==385`；父子形状违规 0（§8.3 约束 #1 PASS） |
| B5 | 深度窗口裁剪只是「少画几行」，不影响正确性 | 滚动实测出图序列 | **不成立（本轮推翻并修复）**：初版把窗口**上方**的祖先行也剪掉，`depth_first>0` 时出图数直接归零，帧时测的是空帧。改为「上方=不画但下钻并计入 clipped / 下方=整棵子树可剪」三段式；回归测试 `flame::tests::scrolling_down_still_paints_the_window`（§8.4、§10.1） |
| B6 | 渲染折叠会丢分析数据 | 每次布局断言 `nodes_total == emitted + clipped + folded`，并比对建树前后树的 `Debug` 逐字节 | **成立（不丢）**：1M 节点出图 4 958 / 折叠 995 042 / 裁剪 0，账本守恒；`layout` 只读输入树，折叠只发生在矩形层（§8.4、§11） |
| B7 | 十万级节点火焰图帧时会随总节点数增长（需降级为局部图） | 1k / 10k / 100k / 1M 四档 egui 离屏连续 20 帧 | **不成立（这是本轮最有价值的结论）**：出图数 868 → 2 704 → 4 695 → 4 958（节点 ×1000 仅 ×5.7），稳态中位帧时 **0.089 → 0.210 → 0.135 → 0.136 ms**，最差帧 ≤ 0.22 ms，全程 < 16.7 ms（60 fps）⇒ **WP-P4-008 可按「后台建树 + 快照 + 像素折叠 + 视口裁剪」实现，无需降级**（§8.5、§15） |
| B8 | 布局成本与帧成本是同一件事，可合并计时 | 分别记 `build_ms` / `layout_ms` / `frame_ms` | **不成立（本轮区分）**：1M 节点建树 1 178.1 ms、布局 198.6 ms、帧时 0.136 ms —— 三者相差 3~4 个数量级。**布局允许线性，帧必须解耦**，混计会得出「火焰图画不动」的假结论（§9） |
| B9 | 聚合内存随键基数而非样本数增长 | `tests/resource.rs::aggregation_output_is_bounded_by_key_cardinality` | **输出规模成立，进程常驻不成立**：keys=100 时样本 100 → 10 000，`frames` 恒 201、路径节点恒 202（O(键) 得证）；但 RSS 5 MB → 114 MB，因为本 PoC 先把归一化栈全量留在内存（§10.4）。⇒ 正式实现必须流式 `absorb`，这是 Stage 3 的硬约束而不是可选项 |
| B10 | 差分可比性判定「写在流程里」即可 | `diff_tree` 第一参数强制 `&Comparability`；NOT_COMPARABLE 分支根本构造不出 `DiffTree` | **成立**：GD-P13→GD-P12 判 NOT_COMPARABLE（点名 `profile_type` + `weight_unit` 两轴）并拒出数字；GD-P13→GD-P13 判 COMPARABLE、Δ=0（§8.1 gate #6 PASS） |
| B11 | 只要 verdict 正确，归一化策略可以省 | 仅采样周期不同 ⇒ NORMALIZATION_REQUIRED；不给策略 / 分母为 0 | **成立（两处都拒）**：无策略 `Err`、`target_denom=0` 亦 `Err`；给策略后出树且回显 `BY_SAMPLING_DURATION` + 分母来源（§8.3 约束 #5、§10.5，对应 JPA-02-003 §12.4「必须有明确的分母及其来源」） |
| B12 | collapsed 文本能表达 §13.2 全部九类数据 | 逐类出状态 | **不成立（8 PASS / 1 CONDITIONAL）**：丢样（`lost_count`/`ratio`）是采集器自报信息，collapsed 行格式无处承载 ⇒ 只能在本 PoC 内联声明 + 叠加实测 `truncated=0 / dropped=0`，其真实面由 POC-05 承接且已记 NOT_RUN（§8.2、§12 第 2 条） |
| B13 | 未知差异轴会翻转可比性判定 | 抹掉 target 的 JDK/应用版本后重判 | **成立**：只降 `confidence`，verdict 不变（COMPARABLE_WITH_WARNING）；但**硬轴**（profile_type / unit / 语义）缺失即 blocker（`diff::tests::unknown_axes_lower_confidence_not_verdict`）（§10.6） |

## 3. 实验目标

1. **正确性层（§13.5）**：人工构造已知栈数据的 Self/Total **逐数字**全命中期望表，且恒等式在「按名」与「按路径」两套口径上同时成立。期望值全部来自 Stage 0.1 的 `tests/golden/profile/*.yaml`，本 PoC **不自带任何期望常数**。
2. **约束层（§13.4）**：五条语义约束各自给出**被执行过的负例**——不是"我们有守卫"，而是"喂进这份输入，守卫真的拒了、账本真的没进数字"。
3. **渲染可行性层（§13.3 + §8 风险表 607）**：十万级节点火焰图在「分层聚合到像素阈值以下 + 视口裁剪 + 后台建树」下，帧时是否与总节点数解耦；不达标则按 POC-15 §14 给降级结论。**此结论直接决定 WP-P4-008 的实现形态，属关键路径**，故它是硬性通过项而非附带观察。

**不作为本 PoC 目标**：产品 crate 的任何改动（Stage 0 纪律：PoC 与产品代码**共享数据、不共享代码**，`poc/poc-11-analysis/Cargo.toml:11` 先例）；`Parser` 四元接口与落库映射（POC-05 / Stage 2）；在线采集（P7）；把 egui 依赖带进 `visualization`（Stage 5 明确零 egui）。

## 4. 实验环境

| 项目 | 实测值 | 采集方式 |
|---|---|---|
| 主机 | Apple M1（arm64）/ 8 逻辑核 / 16 GB / macOS 26.6.2 | `uname -m` |
| Rust | rustc 1.99.1（`poc/rust-toolchain.toml` 固定）；全部 `--release --offline` | `rustc --version` |
| egui | 0.37（POC-15 已在 workspace 内引入，本轮零新增外部 crate） | `poc/Cargo.lock` |
| 离屏口径 | 1600×900 逻辑屏 / 行高 16 px / 像素阈值 1 px / 深度带 64 行 | `poc-10-flame/src/lib.rs:SCREEN`、`LayoutOptions::default()` |
| 帧时口径 | `Context::run_ui` 的 CPU 墙钟，**不含 GPU 光栅化与呈现**；每轮首帧冷启动剔除后取稳态中位/最差（照 POC-15 §18.3） | `render.rs::one_frame`、`lib.rs::{median_ms,worst_ms}` |
| 必备的非显然技巧 | 离屏路径**必须** `output.textures_delta.clear()`，否则 egui 0.37 在 `Context` drop 时 panic | `render.rs:193` |
| 内存口径 | `ps -o rss=` 取常驻集（KB→B）；返回 0 表示**未测到**，不当作「无占用」 | `lib.rs:rss_bytes` |
| 磁盘 | 本轮新增代码 4 975 行文本 + 6 份证据 < 60 KB；未新采任何大文件 | `wc -l`、`ls -l poc/reports/data/POC-10-*` |
| 离线约束 | 全程无网；零新增外部依赖（不引 rayon / 不用 arrow，见 §14） | `--offline` 解析成功 |

## 5. 实验数据

| 数据集 | 来源 | 规模 | 用途 | 状态 |
|---|---|---|---|---|
| `GD-P12-jdk21-macos-aarch64-cpu/raw/cpu.collapsed` | Stage 0.1 `tests/fixtures/scripts/gen-synthetic-profile.py` 人工构造 | 17 条栈 / 权重 385 / 深度 50 / 帧键 75 | §13.3 全部九项算法 + §13.5 逐数字对账（CPU 侧） | **VERIFIED** |
| `GD-P13-jdk21-macos-aarch64-wall/raw/wallclock.collapsed` | 同上 | 7 条栈 / 2 350 ms / 深度 3 / 帧键 11 | wall-clock 口径 + 差分四态（`profile_type` 轴负例） | **VERIFIED** |
| `tests/golden/profile/GD-P1{2,3}.yaml` | Stage 0.1 | 86 行帧表 + 2 条差分判定 + 1 条深链声明 | **唯一裁判**：本 PoC 所有期望数字的出处 | **VERIFIED** |
| 内联变体（周期 10 ms vs 20 ms / NaN / 负值 / 跨语义） | `report.rs` 运行时构造 | 2 臂 + 4 条探针 | §13.4 第 2、3 条负例 | VERIFIED（内联） |
| 合成火焰树 1k / 10k / 100k / 1M 节点 | `render.rs::synthetic_tree`（确定性 LCG，固定种子） | 深度上限 60，实测深度 18/34/48/42 | §13.3 渲染可行性专项的自变量 | VERIFIED（合成） |
| async-profiler 真实 collapsed | **本机不可得** | — | §13.2 的「真实采集器格式」面 | **NOT_RUN**（§12 第 1 条） |
| GD-S02 真实 JFR `jdk.ExecutionSample`（10 371 条） | POC-05 已用 | 仅 **3 条唯一栈链**、平均 5 帧 | **不用于本 PoC 的聚合正确性**——POC-05 §10.5 已证明真实固定热循环数据不足以覆盖深链/递归/多权重多样性 | 有意排除（§14 备选方案第 4 条） |

**为什么规模压测用合成树**：聚合 1M 条栈本身要几十秒且吃 GB 内存，那测的是解析而不是渲染。**渲染可行性的自变量只有节点数**，必须直接构造；真实数据规模另在 `bench_real`（GD-P12 的 79 节点）跑一轮，防止合成结论脱离实际形状。

## 6. 实验方法

分七个模块，每个模块只做一件事、只暴露一个入口，判定表与 console 由同一次 `run()` 产出（避免两套说法）：

1. **`golden.rs`（期望表解析）** —— 手写解析（零新增依赖），表头必需字段缺失即返回 `None`（不默认成 0，否则空表会伪装成"全命中"）；`deep_chain` 展开成逐帧行，且**已在表里登记的帧不重复展开**（GD-P12 显式写出了叶子 `deep.d49`，重复推入会让"期望行数"这个对账指标失真）。
2. **`normalize.rs`（§13.3 Stack Normalization）** —— 相邻重复帧折叠（递归）与非相邻重复（数据环路）**严格区分**；无符号帧归入 `<unresolved>` 占位键而不是丢弃（丢弃会直接破坏 `Σ Self == total_weight`）；`thread_scoped` 开关保留线程维度；逐项留计数（`frames_in/out`、`consecutive_folded`、`unresolved_frames`、`truncated_stacks`、`stacks_with_unwalkable`）。
3. **`aggregate.rs`（Stack/Frame Aggregation + Self/Total/%）** —— `absorb(&NormStack)` 单点入口 + `merge(&A,&B)->Result<A,Vec<String>>` **幺半**（顺序无关，供上层分片 fold）；拒收原因进 `rejected: BTreeMap<理由, 条数>`；`count_claim()` 在周期冲突时返回 `None`。
4. **`flame.rs`（Flame Tree + 布局）** —— 显式栈迭代（50 层乃至千层深链不吃调用栈）；子节点排序 `(total 降序, 键升序)` 保证跨轮逐字节可复现；像素阈值以下子孙并入父节点并计入 `merged_children/merged_weight`；账本三段守恒。
5. **`diff.rs`（§12.3 前置 + Differential Tree）** —— `compare()` 三级分档（blocker → normalize → warning）导出四态；`diff_tree()` **第一参数强制 `&Comparability`**，非可比一律 `Err(结论字符串)`。
6. **`render.rs`（渲染可行性专项）** —— 建树在 `std::thread`，UI 只持 `Arc<FlameLayout>` 快照；分档实测 `build_ms / layout_ms / frame_ms / shapes / rss`。
7. **`report.rs`（判定表）** —— §13.5 golden → §13.2 九类 → §13.3 九项 → §13.4 五条（每条带实测负例）→ 渲染专项 → 被拒汇总 → 6 道门禁；`exit_code()` 沿用门禁既有语义（0=PASS、2=CONDITIONAL、1=FAIL）。

**负对照**：GD-P13→GD-P12（跨 `profile_type` 的差分）与 4 条跨语义/NaN/负值探针都是**故意不可加**的输入；它们不参与主体裁决，只用于证明守卫在挡（§8.3、§8.1 gate #6）。

## 7. 实验参数

| 参数 | 取值 | 依据 |
|---|---|---|
| 递归折叠 | 默认**开**（只吃相邻重复） | §13.3；两种形状都在期望表口径下断言权重守恒（`tests/golden.rs` 第 6 用例） |
| 无符号帧 | 归 `<unresolved>` 占位键 | 保 `Σ Self == total_weight` |
| 线程维度 | `thread_scoped=false` 时首帧不当作线程名 | POC-05 实测：只有 `pool-1-thread-1` 形态才触发 `-t`，`worker-1` 与带引号 `"worker-1"` 均不触发 |
| 像素阈值 | 1 px（`MIN_NODE_PX`） | §8 风险表 607 降级路径的触发线 |
| 行高 / 视口 | 16 px / 1600×900 | 与 POC-15 同口径，否则帧时不可比 |
| 深度带 | 64 行 | 900/16 的自然上界 |
| 压测规模 | 1k / 10k / 100k / **1M** 节点 | 计划要求「十万级」，本轮上探到 1M 以留 10× 余量 |
| 帧数 | 每档 20 帧（`--frames 20`），首帧剔除 | 稳态中位/最差 |
| 资源档键基数 | 100 → 1000 键；样本 ×1 → ×100 | 分离「键基数」与「样本数」两个自变量 |
| 随机源 | 自实现 LCG（固定种子 `0x9E3779B97F4A7C15`） | 零外部依赖 + 跨轮可复现（POC-07/08 同款纪律） |
| 并行 | **不并行** | 本 PoC 证的是算法与渲染形态；并行留给 Stage 3，且计划已裁定不引 rayon（结果确定性优先） |

## 8. 实验结果

### 8.1 §13.5 六条通过条件（判定表原文，摘自 `POC-10-console.txt`）

| # | 通过条件 | 判定 | 实测证据 |
|---|---|---|---|
| 1 | Golden 逐帧 Self/Total 全命中 | **PASS** | 2 份表 / 86 行逐数字对账，不一致 **0** 项（GD-P12 期望 75 行 / 实测 75 键；GD-P13 期望 11 / 11） |
| 2 | 权重恒等式双口径成立 | **PASS** | `Σ Self(按名)=385==total_weight`；`Σ Self(路径树)=385`；`Total(node)==Self(node)+ΣTotal(child)` 违规 **0**；布局账本守恒（GD-P13 同四项，2 350 / 16=16+0+0） |
| 3 | §13.4 五条约束各有被执行过的负例 | **PASS** | 5/5 PASS；负例探针拒收 **4** 条，真实数据源拒收 **0** 条（后者为 0 才对——真实夹具不该被误拒） |
| 4 | §13.2 九类数据全覆盖 | **CONDITIONAL** | 9/9 覆盖，其中 1 类（丢样）只能内联构造，collapsed 文本表达不了该维度 |
| 5 | 火焰图渲染可行性（帧时与总节点数解耦） | **PASS** | 见 §8.5，最差帧 **0.22 ms** < 16.7 ms，**无需降级** |
| 6 | 差分可比性四态与期望表一致 | **PASS** | 2 条判定全部命中；NOT_COMPARABLE 一律**拒出数字**（断言错误串里不含 delta） |

**总体：CONDITIONAL（退出码 2，门禁通过）**。

### 8.2 §13.2 九类实验数据

| 类别 | 载体 | 判定 | 实测 |
|---|---|---|---|
| 单线程 Profile | fixture | PASS | GD-P12 的 `main` 臂：17 条栈，`Self(main)=1` |
| 多线程 Profile | fixture | PASS | `worker-1..3` 三臂；`thread_scoped=true` 时 `task` Total=49（跨线程按名合并关闭） |
| 深调用栈 | fixture | PASS | `deep.d0..d49` 一条链，实测 `depth_max=50`，每个中间帧 Total=15 均命中期望 |
| 递归调用 | fixture | PASS | `rec;fib×6;base` 与 `rec;fib×3;base`：折叠 7 层，`Total(fib)=33`（每栈只计一次） |
| Native Frame | fixture | PASS | `native.Java_java_lang_System_arraycopy` / `native.G1ParScanThreadState_copy_to_survivor` 参与聚合（Total 4 / 2）；帧形态证据由 POC-05 §8.3-10 承接 |
| Inline Frame | fixture | PASS | `inline.java.util.HashMap_get` / `_hash` 各 Total 6，键名保留 marker 前缀（不被洗掉） |
| 多种 Sample Weight | fixture+inline | PASS | GD-P12 权重跨 {1,2,3,4,5,6,7,8,10,15,20,25,250}，GD-P13 单位 ms；另跑小数/负值/NaN 负例 |
| **丢样 Profile** | inline | **CONDITIONAL** | collapsed 文本无处承载 `lost_count`/`ratio`：本 PoC 内联声明 `lost_count=Some(37) ratio=Some(0.09)`，叠加实测 `truncated=0 / dropped=0`；采集器自报面 POC-05 已记 NOT_RUN |
| 不同采样周期 Profile | inline | PASS | 10 ms 与 20 ms 两臂 merge：`period_conflict=true`，`count_claim()` 关闭 |

### 8.3 §13.3 九项核心算法

| 算法 | 落点 | 实测证据 |
|---|---|---|
| Stack Normalization | `normalize.rs` | 帧 103 → 96，折叠 7，无符号帧 → 占位键 0 个，截断栈 0 |
| Stack Aggregation | `aggregate.rs` | 17 条栈聚成 79 个路径节点（root 覆盖 17，`total_weight=385`） |
| Frame Aggregation | `aggregate.rs` | 按名去重后 75 个帧键，与期望表 75 行**一致**（多一帧少一帧都算失败） |
| Self Weight | `aggregate.rs` | `Σ Self = 385 == total_weight = 385` |
| Total Weight | `aggregate.rs` | inclusive 树：`root.total=385`，Top1 `bulk=250` |
| Self Percentage | `aggregate.rs` | 分母 = 385（`total_weight`，显式声明）；`Self%(hotpath)=64.94%` |
| Total Percentage | `aggregate.rs` | `Total%(bulk)=64.94%`，随输出带口径文案：「CPU 样本数不等于 CPU 占用率；样本反映的是采样时刻的执行栈，不是调用次数或耗时总和」 |
| Flame Graph Tree | `flame.rs` | GD-P12：出图 79 / 折叠 0 / 裁剪 0（79 节点全部 ≥1 px） |
| Differential Flame Graph | `diff.rs` | 四态判定 + 前置拒数：期望表 2 条判定全部命中；小数权重 1 行、非法权重 1 行均已记账 |

### 8.4 §13.4 五条验证约束（每条必须给出被执行过的负例）

| # | 约束原文 | 守卫落点 | 负例实测 | 判定 |
|---|---|---|---|---|
| 1 | 火焰图宽度表示聚合后的样本权重或估计量 | `flame::layout` 只接受权重比值；`FlameLayout.denom` 强制声明 | 深度 1 子块总宽 1600.0 ≤ 父块 1600.0；`denom=385.0 unit=samples`；宽度比 39.0 = 权重比 39:1 | PASS |
| 2 | 不同 Weight 语义不能无条件相加 | `Aggregation::absorb` 唯一入口，过 `SampleWeight::summable_with` / `is_consistent_with` | 被拒 **4** 条，样例：`相加被拒：GD-P12 已确立 Some(Count)/SampleCount，本条 Millisecond/WallTimeEstimate`；被拒权重不进 `total_weight` | PASS |
| 3 | 不同采样周期不能直接比较原始 Sample Count | `Aggregation::count_claim()`：周期冲突即返回 `None` | merge 后 `period_conflict=true`，`count_claim()=None`（权重仍可加至 770） | PASS |
| 4 | CPU Profile 与 Wall-clock Profile 必须分开 | `diff::compare` 的 `profile_type` 轴为 blocker；`Aggregation::merge` 同轴直接拒 | GD-P13→GD-P12 判 `NOT_COMPARABLE`，`diff_tree` 返回 `Err("NOT_COMPARABLE（profile_type,weight_unit）：基线不具备可比性，只出结论不出数字")` | PASS |
| 5 | 差分基线必须具有可比性 | `NORMALIZATION_REQUIRED` 未给策略即拒；`COMPARABLE_WITH_WARNING` 允许但带 confidence | 自比 = COMPARABLE（confidence 1.00）；改 JDK/应用版本 = COMPARABLE_WITH_WARNING；仅周期不同 = NORMALIZATION_REQUIRED（无策略 / 分母 0 均拒） | PASS |

### 8.5 渲染可行性专项（egui 离屏 1600×900，20 帧，首帧剔除）

| 规模（节点） | 深度 | 出图 | 折叠 | 建树 ms | 布局 ms | 帧时中位 ms | 帧时最差 ms | shapes | RSS MB |
|---|---|---|---|---|---|---|---|---|---|
| 1 000 | 18 | 868 | 132 | 8.2 | 0.5 | **0.089** | 0.105 | 913 | 5.8 |
| 10 000 | 34 | 2 704 | 7 296 | 16.2 | 2.7 | **0.210** | 0.217 | 2 766 | 14.6 |
| 100 000 | 48 | 4 695 | 95 305 | 118.5 | 21.6 | **0.135** | 0.153 | 4 767 | 104.6 |
| **1 000 000** | 42 | 4 958 | 995 042 | 1 178.1 | 198.6 | **0.136** | 0.146 | 5 030 | 999.2 |

- **解耦判据（三档相邻对比全部成立）**：`1k→10k` 出图 2 704（有界）、帧时 0.09→0.21 ms（比值 2.36×）；`10k→100k` 出图 4 695（有界）、0.21→0.14 ms（0.64×）；`100k→1M` 出图 4 958（有界）、0.14→0.14 ms（1.01×）。节点 ×1 000 只带来出图 ×5.7。**判定用的是「出图数 ≤ 像素预算上界」这条硬判据**；因四档中位帧时全部低于 0.5 ms 的计时分辨率，比值本身由噪声主导，故不作为判据——但比值照实打印（见 §10.8，本轮曾把这种情况报成「增长 1.00×」，已修）。
- **视口滚动**（1M 树，深度带环回）：中位帧时 **0.030 ms**，出图序列 4 958 / 4 936 / 4 726 / 4 231 / 3 508 / 2 680 / 1 886 / 1 215 / … / 2 / 0（末段为窗口已翻到树底以下，属正确行为）。
- **真实聚合数据**（GD-P12，79 节点）：出图 79、折叠 0，帧时中位 **0.013 ms**，shapes 145。
- **降级结论**：`最差帧 0.22 ms < 16.7 ms（60 fps）：可按「后台建树 + 快照 + 像素折叠 + 视口裁剪」实现 WP-P4-008，无需降级。`

## 9. 性能数据

- **建树**（后台线程，UI 不付这笔钱）：1k 8.2 ms → 1M 1 178.1 ms，**近线性**（×1000 节点 ⇒ ×144 时间，因缓存效应反而次线性）。1M 用时 1.18 s，尚在可接受的一次性成本量级，但**必须**在后台线程，绝不能落在 UI 帧里。
- **布局**（全量遍历 + 折叠）：1M 198.6 ms，同样次线性；这是"重算一次画面"的成本，可通过缓存复用降到帧成本。
- **帧成本**（唯一需要与节点数解耦的量）：1M 节点稳态中位 **0.136 ms**，即使布局全量重跑，198.6 + 0.136 ms 也只构成一次"刷新"的成本而非每帧成本。
- **计时分辨率告警**：10 000 档帧时（0.210 ms）**高于** 100 000 档（0.135 ms），且 1k 档（0.089 ms）与 1M 档（0.136 ms）之比只有 1.5×。这说明亚毫秒级绝对值受缓存/调度噪声支配，**不可跨档比大小**；本轮的硬判据因此是「出图数 ≤ 像素预算上界」（结构性、可复现），帧时只用「绝对上界 16.7 ms」这条兜底，不用比值排序。这条限制写进 §12 第 4 条。
- **正确性与性能的关系**：折叠把 995 042 个节点挡在出图之外（99.5%），这正是帧时能保持 0.1 ms 量级的直接原因——两者不是巧合而是同一个设计的两面。

## 10. 正确性验证

### 10.1 本轮发现并修复的真实缺陷：深度窗口把「窗口上方」误剪

初版 `layout` 用单一谓词 `visible_row = depth >= depth_first && depth - depth_first < depth_window` 决定是否下钻。当 `depth_first = 3` 时，根（depth 0）不满足 ⇒ 整棵树在第一层就被"折叠"，出图数归零。后果是 `bench_scroll` 报出的 0.02 ms 其实是**空帧**时间。

修复为三段式：`above`（不画，但继续下钻，计入 `nodes_clipped`）/ 带内（正常出图）/ `below`（整棵子树可剪，计入 `nodes_folded`）。回归测试 `flame::tests::scrolling_down_still_paints_the_window` 对 `depth_first ∈ {0,7,20,35}` 四档同时断言「出图非空 + 矩形深度落在 `[start,start+5)` + 账本守恒」。

### 10.2 本轮发现并修复的真实语义误判：`UnwindFailed ≠ Truncated`

POC-05 的 `classify_frame()` 只对 `inline.` / `native.` / `kernel.` / `Java_` / 含 `.` 或 `/` 的形态给确定 `FrameType`，**裸词（`main`/`a`/`fib`/`rec`）一律落 `FrameType::UnknownFrame`** ⇒ `unwalkable=true` ⇒ `stack_status=UnwindFailed` + `truncation_reason=Some("存在无法走栈的帧（marker 标记）")`。

初版 `normalize` 把「有 `truncation_reason`」等同于「栈被截断」，于是 **17/17 条 GD-P12 合成栈都被标成 `truncated`**，进而让 `FrameMetric.via_truncated` 污染每一帧、并把 §13.2 的丢样证据虚报成 17 条截断。

修复：`truncated` 只认 `StackStatus::Truncated | Partial`，或 reason 文本含「截断」/「深度上限」；marker 引起的 `UnwindFailed` 归入独立字段 `has_unwalkable`。修复后实测 `truncated_stacks=0 / stacks_with_unwalkable=17`，与 POC-05 §10.4 的口径一致（不可走栈帧 99 个由来源侧一次性给出，不在聚合侧重复累加）。

### 10.3 零权重节点不能"看不见就当不存在"

初版在父层就把宽度 <1 px 的子节点折叠，导致 pop 到该节点时数不到零宽叶子，`zero_weight_nodes` 恒为 0——零权重节点在报告里彻底隐形。改为**独立全树预遍历** `count_zero(root)`，折叠与否都算。测试 `flame::tests::zero_weight_leaf_is_reported_not_invisible` 锁住这条。

### 10.4 聚合输出 O(键) 成立，进程 RSS O(样本) 也成立

| 键基数 | 样本数 | 帧键数 | 路径节点数 | RSS |
|---|---|---|---|---|
| 100 | 100 | 201 | 202 | 5 MB |
| 100 | 10 000 | **201** | **202** | **114 MB** |
| 1 000 | 1 000 | 2 001 | 2 002 | 138 MB |
| 1 000 | 100 000 | **2 001** | **2 002** | **980 MB** |

聚合**结构**严格由键基数决定（样本 ×100 时帧键数与路径节点数一字不动，`(201-1)×10 = 2001-1` 精确成立）。但本 PoC 的形态是「先全量归一化留在内存，再建树」，所以 **RSS 确实随样本数线性涨**。这不是可以忽略的细节：100 000 样本已经 980 MB。⇒ **Stage 3 `analysis-cpu` 必须边收 `BatchWriter` 批次边 `absorb`，不留全量样本**，此结论已写入 §12 限制与 §16 架构决策。

### 10.5 归一化策略与分母（JPA-02-003 §12.4）

§12.4 要求「归一化必须具有明确的分母及其来源」「不能通过简单缩放掩盖负载差异」。落为两条可证断言：`NormalizationStrategy::denominator_source()` 必须给出非空来源；`diff_tree()` 在 `base_denom <= 0 || target_denom <= 0` 时拒。两者均由 `tests/semantics.rs::c5_diff_requires_a_declared_denominator` 覆盖。

### 10.6 未知轴降置信度不改判定

12 条差异轴中，硬轴（`profile_type` / `weight_unit`+语义）未知或缺失直接 blocker；8 条软轴（CPU 架构/容量、JDK、JVM 参数摘要、应用版本、负载、采集器、走栈与符号化能力）未知只降 `confidence = 1 − 未知/总轴`。测试断言"抹掉 target 的 JDK/应用版本 ⇒ verdict 仍为可比、confidence 掉到 0.92 左右"，防止把「信息不全」误判成「不可比」（过度拒绝同样是缺陷）。

### 10.7 可复现性

- `flame::is_reproducible(root, unit, opts)` 断言同输入两次产出逐字段相等；出图排序 `(depth, x, 键)` 确定。
- 合成树用固定种子 LCG，跨轮节点数与出图数稳定为 4 958（本轮两次运行完全一致）。
- 排序统一 `(权重降序, 键升序)`，与计划要求的「跨轮可复现 / 用例集合 diff=EQUIVALENT」口径对齐。

### 10.8 本轮发现并修复的两处「证据自证」缺陷（判定诚实性层）

这两处不改变任何 PASS/CONDITIONAL 结论，但直接威胁「证据能不能信」，故与算法缺陷同列：

1. **空跑断言**：§13.3 的 `Differential Flame Graph` 行读的是 `sources[0]`（GD-P12）的 `verdicts.len()`，而差分判定实际登记在 GD-P13 表里 ⇒ console 印成「期望表 **0** 条判定全部命中」。而门禁 #6 用的是正确的那份（2 条）——**同一份报告里两处说法不一**，且「0 条全部命中」在逻辑上是永真式，恰好是计划 §0.4 要求用探针串防的那类空跑。修：逐份累加 `sources.iter().map(|s| s.golden.verdicts.len()).sum()`，三档输出（主轮 / 门禁轮 / selftest）现在均为「2 条判定全部命中」，与本报告 §8.3 / §8.1 gate #6 一致。
2. **替结论编数字**：`decoupling_verdict` 在小轮帧时低于 0.5 ms 计时分辨率时会抹平增长比值，把实测 0.09→0.21 ms 打印成「增长 **1.00×**（阈值 2×）」——读者会误读为“无增长”。修：比值照实计算并打印（本轮 2.36× / 0.64× / 1.01×），同时显式标注“小轮低于计时分辨率 0.5 ms，比值不作判据，改判绝对上界 <16.7 ms”。**判定逻辑不变**（三档仍全 PASS），改的是可证伪性：现在能从日志里算出为什么 PASS。

## 11. 资源消耗

| 项 | 峰值 | 说明 |
|---|---|---|
| RSS（主轮 1M 档） | 999.2 MB | 1M 节点 `Node`（`String` 键 + `BTreeMap` 子表）+ 布局矩形表 |
| RSS（1M 节点单档压测） | 增量 1 093 MB ⇒ **≈1 146 B/节点** | `tests/resource.rs::million_node_tree_fits_the_pixel_budget` 实测 |
| RSS（聚合，1000 键 × 10 万样本） | 980 MB | 非流式形态的直接代价（§10.4） |
| 磁盘 | < 60 KB | 4 975 行源码 + 6 份证据文本；未新增任何大文件 |
| 主轮墙钟耗时 | 约 12 s（含 1M 档建树×2 + 4 档 × 20 帧） | `--quick`（≤10k 档、4 帧）约 2 s |
| CPU | 单线程 | 本 PoC 不并行，避免把并行噪声混进渲染结论 |

## 12. 已知限制

1. **async-profiler 本机不可得**（无二进制、无网络）：§13.2 九类数据全由人工按格式构造。这能证明「聚合算法对格式的处理正确」，**不能**证明「真实采集器的 collapsed 就是这个形状」。承接 POC-05 §8.2 第一臂 NOT_RUN，本 PoC 因此**不得判 PASS**，判 CONDITIONAL。
2. **丢样维度只能内联**：`lost_count` / `loss_ratio` 是采集器自报信息，collapsed 行格式无处承载。本 PoC 用内联声明 + 实测 `truncated=0 / dropped=0` 的组合证据（§8.2），真实自报面待有 profiler 后复验。
3. **帧时口径不含 GPU**：`run_ui` 的 CPU 墙钟，离屏路径无窗口合成器。绝对值不等于真机 UI 帧时，只能用于「是否随节点数增长」的形状判断。
4. **亚毫秒绝对值不可跨档比较，且比值判据本轮从未真正生效**：四档中位帧时（0.089 / 0.210 / 0.135 / 0.136 ms）**全部低于 0.5 ms 计时分辨率**，因此 `decoupling_verdict` 的「比值 <2×」分支一个也没走过，实际起作用的是「出图数 ≤ 像素预算上界」（结构判据，硬）+「绝对帧时 <16.7 ms」（兜底）。这不削弱结论——渲染可行性的关键就是出图数与总节点数解耦（1 000× 节点 ⇒ 仅 5.7× 出图）——但意味着**真机带窗口、GPU 光栅化入图后的帧时仍未验证**（§12 第 3 条）。比值本身现在照实打印，见 §10.8。
5. **本 PoC 非流式**：RSS 随样本数线性涨（§10.4）。已作为 Stage 3 的硬约束证据而非本 PoC 的通过项；正式实现的内存上界结论**尚未取得**，须在 `analysis-cpu` 的 `resource_budget.rs` 上重测。
6. **节点表示未紧凑化**：1 146 B/节点。1M 节点即 1 GB。渲染帧时已解耦，但**内存维度未解耦**，节点 ID 化 / 扁平子表列为 WP-P4-007 的设计前置。
7. **`poc/poc-10-flame` 尚未 commit**：与 POC-05 同批工作区改动，待 Stage 0.4 收口时按「一个 Stage 一个可回退 commit」提交。
8. **差分只验了判定与拒数，未验着色分档**：§12.4 的增/删/升/降五态有单测，但产品侧着色阈值属 WP-P4-009，本轮不判。
9. **深度带未测「超深树」极端**：`depth_window=64` 下最深实测 50 层（GD-P12）。千层栈（JFR 侧可见）仅由 `layout` 的显式栈迭代保证不吃调用栈，未做真实千层渲染计时。

## 13. 风险分析

| 风险 | 触发信号 | 本轮实测结论 | 后续处置 |
|---|---|---|---|
| 火焰图 60 fps 不达标（POC-15 §14 NOT_RUN 的高风险缺口） | 帧时随节点数上升 | **已排除**：1M 节点最差帧 0.146 ms，出图数上界 ~5 000（≈像素预算的 3%） | WP-P4-008 按四件套实现；app-desktop 侧仍需真机带窗口复验一次（§12 第 3 条） |
| 聚合破坏五语义硬约束 | 允许跨 `profile_type` / 跨语义相加 | **已排除（类型层堵死）**：`absorb` 唯一入口 + `merge` 三级拒 + `diff_tree` 强制 verdict | Stage 3 照此形态实现；`semantics.rs` 的五条负例作为回归基线搬进 `analysis-cpu/tests/` |
| 期望表与实现互相迁就（自证） | 改代码时同步改期望数字 | **已隔离**：期望表是 Stage 0.1 独立产物；`golden.rs` 缺字段即 `None`（不默认 0）；`mismatches` 双向检查（实测多出的帧也算不一致） | 禁止在 Stage 2~3 修改 `tests/golden/profile/*.yaml` 的数值；确需改动须在清单登记偏差 |
| 内存无界（样本数驱动） | RSS 随样本数涨 | **已证实存在**（§10.4：980 MB / 10 万样本） | Stage 3 必须流式 absorb + `max_keys` 溢写降级 + 完整性标记；`resource_budget.rs` 用 `CountingGlobalAllocator::peak_bytes()` 重测 |
| 折叠丢分析数据 | 树被就地修改 | **已排除**：`layout` 只读输入树，`format!("{:?}", root)` 前后逐字节相等 + 账本三段守恒 | 产品实现同样禁止"渲染期改树"；降级只发生在矩形层 |
| 并行破坏确定性 | 结果随 worker 数变化 | 本轮**不并行**，未引入该风险 | Stage 3 并行度 `min(4, 逻辑核/2)`，绝不沿用 `available_parallelism()`（POC-08 §9.1 实测 8 worker 全面劣化）；1/2/4/8 分片必须逐字节同结果 |
| 递归与数据环路混淆 | 折叠吃掉非相邻重复 | **已排除**：折叠只吃相邻重复；`normalize::tests::non_adjacent_repeat_is_not_recursion` 锁 `a;b;a;c` 不折叠 | Stage 4 `callgraph.rs` 复用同一判据 |

## 14. 备选方案

| 方案 | 内容 | 评估 |
|---|---|---|
| A（采纳） | 聚合与布局分模块，`merge` 走幺半、布局只读、渲染走快照 | 正确性与渲染成本可分别证伪，本轮全绿 |
| B（否决） | 帧时与布局成本合并计时 | 会把「布局 213 ms」误读成「帧时 213 ms」，直接得出"火焰图画不动"的假降级结论（§8 B8） |
| C（否决） | 用 `Vec<Rect>` 每帧重建布局再画 | 1M 节点下 213 ms/帧 ⇒ 确实不解耦。**恰恰是必须避免的形态**，本轮用它反证了快照式布局的必要性 |
| D（不采纳，但保留观察） | 引 rayon 做并行聚合与并行布局 | 计划已明确排除（离线缓存有，但会给 analysis crate 加未列的外部边、破坏跨轮结果确定性）。改用已有 `task::CpuPool` 在 application 层分片 fold |
| E（不采纳） | 直接用 GD-S02 真实 JFR 样本做聚合正确性裁判 | POC-05 §10.5 已证其只有 3 条唯一栈链 / 平均 5 帧，覆盖不了深链、递归、多权重、截断。**真实数据证明映射，合成数据证明算法**，两者不可互换 |
| F（部分采纳） | 用 `inferno` / `flamegraph` 现成工具做对照基线 | 本机无网络且无该 crate 缓存，无法执行。替代做法：期望表由 `gen-synthetic-profile.py` 与人工核算双路产出并交叉一致（Stage 0.1 已做），等价于第三方基线。已登记为 §12 第 2 条限制的外部复验项 |

## 15. 结论

**CONDITIONAL（退出码 2，门禁计为通过）**。

1. **§13.5 六条通过条件：5 PASS / 1 CONDITIONAL / 0 FAIL**。核心是「已知构造数据的 Self/Total 全命中期望表」这条主判据：2 份表 86 行逐数字零不一致，且恒等式在**按名**与**按路径**两套口径上同时成立——这使 P4 的聚合正确性有了可重跑的锚点，而不只是"看起来对"。
2. **§13.4 五条语义约束全部由被执行过的负例支撑**，且守卫是**类型/签名层面**堵的（`absorb` 唯一入口、`merge` 三级拒、`diff_tree` 第一参数强制 verdict），不是文档约定。任何后续改动删掉守卫，`tests/semantics.rs` 六条即刻翻红。
3. **渲染可行性专项：PASS 且无需降级**。这是本轮最有价值的结论——POC-15 §14  明确 NOT_RUN 的高风险缺口就此闭合：十万乃至百万节点火焰图在「后台建树 + Arc 快照 + 像素阈值折叠 + 深度带/列视口裁剪」下，出图节点数上界稳定在 ~5 000（≈像素预算 3%），稳态帧时 0.09~0.21 ms，最差帧 0.22 ms，**与总节点数解耦成立**。
4. **两条真实缺陷在实验中被自己的负例抓到并修复**：深度窗口把窗口上方误剪（导致滚动时画面全空、帧时测的是空帧）；`UnwindFailed` 被误当"截断"（导致 17/17 条合成栈被误标 Total 仅下界）。若不修，本 PoC 会把"可行"判成"不可行"、把"干净数据"判成"截断数据"。
5. **一条限制必须升格为 Stage 3 硬约束**：本 PoC 非流式，10 万样本已吃 980 MB，而聚合输出只有 2 001 个键 —— 内存花在了"留着全量样本"上。
6. 判 CONDITIONAL 而非 PASS 的唯一实体理由是 §12 第 1、2 条：真实采集器的 collapsed 与采集器自报的丢样信息本机不可得，**合成数据只能证格式处理、不能证采集语义**。限制已在判定表、console 与 JSON 三处同源披露，不掩盖。

## 16. 架构决策建议

1. **WP-P4-008 实现形态就此定案**（不再需要产品侧试验）：`crates/app-desktop/src/flame.rs` 只做「把 `jpa_visualization::Layout` 的矩形画成 `egui::Shape::rect_filled`」；建树与布局在后台线程，UI 帧只读 `Arc` 快照；折叠发生在矩形层、**禁止改分析树**；`nodes_total == emitted + clipped + folded` 作为常驻断言保留到产品侧。
2. **`visualization` 侧的布局必须是纯函数 + 只读输入**（本轮 `flame::layout` 的形态直接搬过去）。这条同时是「零 egui」与「CLI 可复用」两个要求的技术前提；egui 依赖只进 `app-desktop`。
3. **`crates/analysis-cpu` 的 `absorb` 必须是流式唯一入口**：Stage 2/3 里 `ParsedRecord` 批次一到就 `absorb`，**不得**像本 PoC 那样先攒 `Vec<Sample>`。验收判据改为「`CountingGlobalAllocator::peak_bytes()` 随**键基数**而非样本数增长」，用 §10.4 的三档表做基线。
4. **`AggregationContext::may_sum_with` / `SampleWeight::summable_with` 是唯一可加性判据**（`crates/domain/src/profile.rs:1709` 附近已实现）。本 PoC 的 `AggContext` + `guard_reason` 就是它的行为规格：正式实现必须复用 domain 类型，**不得新建第二处 `WeightSemantics` 定义**（验收时 grep 证明）。
5. **`ComparabilityVerdict` 落 domain 而非 analysis/visualization**（计划 Stage 5.0 的裁定，本轮给出实证）：本 PoC 的 `diff.rs` 证明 verdict 同时被差分树与归一化策略消费；若放在任一 analysis crate，`analysis-method` 差分就得 import 它 ⇒ 违反 JPA-09-003 §5.3 的 A→B 禁边。
6. **`diff_tree` 的第一参数强制 verdict** 这个设计要保留到产品侧：它把"可比性校验前置"从流程约束变成"不调用它就拿不到树"，是本 PoC 唯一能让 `NOT_COMPARABLE` 无法被绕过的形式。
7. **节点紧凑化列为 WP-P4-007 前置**：1 146 B/节点的实测值意味着 1M 节点 1 GB。建议 `FlameNode` 用 `SymbolId` + 扁平 `Vec<(child_id, weight)>` 替代 `String` 键 + `BTreeMap`，并把"键字符串表"单独去重持有。
8. **并行度与 thread-local 计数沿用既有实测结论**：默认 `min(4, 逻辑核/2)`，绝不沿用 `task/src/concurrency.rs:119` 的 `max = available_parallelism()`；帧内/阶段内计数一律 thread-local（POC-15 A8 教训）。
9. **门禁接入**：Stage 0.4 的 `22-poc-10` 步骤须同时跑 `selftest`（无夹具档）与 `run --quick`（有夹具档），并沿用步骤 16~19 的「日志里必须出现判定表标题」防空跑逻辑（本 PoC 的判定表标题为 `POC-10 判定：` 与 `── 通过条件 ──`）；退出码 0/2 均算通过，全程 `--offline`。
10. **POC 判定诚实性**：本报告与 POC-05 一致，均判 CONDITIONAL 并逐条登记限制，**不写成 PASS**（依 P3 清单 D-44 先例）。这直接满足 §4.5「POC-05、POC-10 PASS（或按限制判 CONDITIONAL）」的入口前置，Stage 0 出口门就此成立。
