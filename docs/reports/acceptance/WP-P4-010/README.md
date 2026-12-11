# WP-P4-010 方法身份解析 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §9 `JPA-WP-P4-010`（实现方法、类和包的身份解析）为准。规范来源 `JPA-04-008` §4（身份构成与裁决）、`JPA-02-007` §7.2/§9、`JPA-02-003` §18.1-5。计划 §Stage 4.1 的硬裁定是：**裁决唯一入口 `domain::method::MethodIdentity::is_admissible()`**，不可判定即出显式 `Unresolved` 计数并入质量摘要，**禁止用「类名 + 方法名」降级冒充身份**；ClassLoader / 版本关联用 `CodeArtifact.digest`（内容即身份）。

## 1. 代码版本

Git `f35bc41`（main）+ P4 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/analysis-method/src/identity.rs`（1 086 行，lib 内 `identity::` 13 用例）。输入是 `domain::profile::{Frame, JavaFrameIdentity, NativeFrameIdentity, FrameOrigin, FrameType, SymbolizationStatus}` + 绑定表，输出是 `domain::method::MethodIdentity`（`crates/domain/src/method.rs:118` 的 `is_admissible()`）；失败面是 `UnresolvedReason` + `IdentityLedger`。`crate::discipline::IDENTITY_GATE` 把判据名字做成常量供测试逐字引用，因此判据被换掉时守护会红而不是静默漂移。依赖仅 `jpa-kernel` + `jpa-domain`（`crates/analysis-method/Cargo.toml` 明写「绝不 `use jpa_analysis_cpu::`」，由 `tests::crate_does_not_reach_the_cpu_analysis_layer` 断言）。

## 2. 构建结果

唯一 P4 门禁轮 `docs/reports/evidence/20261202T054051Z/`。本包直接目标：**`jpa_analysis_method` lib 26 passed / 0.00 s**（其中 `identity::` 13、`callgraph::` 6、`diff::` 5、`tests::` 2）、**`crates/analysis-method/tests/identity.rs` 8 passed / 0.00 s**。上游契约同轮绿：`jpa_domain` lib 195 passed、`jpa_domain` `tests/enum_cardinality.rs` 19 passed。全库同轮 1 843 / 95 / 5 ignored / 0 failed。架构守护同轮 PASS：`jpa-analysis-method` 在 `architecture_guard.rs:165` 的 21 成员名单内，且被 `parser_and_analysis_crates_may_not_reach_the_entry_points` 的 `jpa-analysis` 前缀自动纳管。

**门禁轮之后本包的增补**（清单 §1.2 的 P4R1 增量轮登记收口后的四式）：新增第 5 个测试目标 `crates/analysis-method/tests/real_format.rs` **4 passed / 0.00 s**，本包由 **57 用例 / 4 目标** 变为 **61 用例 / 5 目标**；`cargo fmt --check` 与 `cargo clippy --offline -p jpa-analysis-method --all-targets --all-features -- -D warnings` 复跑干净。补这一层的原因必须写出来：首轮写完 §4 后回到文件核实，发现三个既有集成文件**一个夹具都不读**（全部经 `tests/common/mod.rs` 手搭对象），按 §16.3 第 4 条那不够判 ACCEPTED ⇒ 处理是**补真实格式验收**，而不是把结论写软。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 唯一裁决入口 | `a_full_identity_resolves_through_the_single_gate`、`the_admission_gate_is_the_only_way_out`（集成侧）、`record_refuses_to_bank_an_inadmissible_identity`、`gates_point_at_the_domain_single_sources`（lib） | 完整身份（类 + 方法 + 描述符 + 类定义版本 + ClassLoader）才过门。「没有第二条判据」这件事**不是靠反射式穷举证明的**（没做那种检查），而是靠三条各自独立的机制：① 判据名字被钉成常量 `IDENTITY_GATE` 并由 `gates_point_at_the_domain_single_sources` 逐字断言，换成别的判据守护就红；② `IdentityVerdict::Resolved` 变体是**公开可构**的，所以约束做在**出口**上——`admissible()` 与 `IdentityLedger::record()` 各再调一次门，`record_refuses_to_bank_an_inadmissible_identity` 专门手搭一个假 `Resolved` 来证绕过构造也拿不到身份；③ 字段齐备但符号化失败的帧仍被拦（`the_admission_gate_is_the_only_way_out`，并断言原因落到 `SymbolizationUnresolved`） |
| 冒充禁令 | `class_name_plus_method_name_is_refused_not_downgraded`、`admissible_identity_rejects_a_name_only_method_row`、`the_ledger_separates_impersonation_from_plain_field_loss` | 「类名 + 方法名」被**拒绝**而不是降级为粗身份（§7.2 原文禁令）；同一条禁令在 `is_admissible()` 与账本两处各有一次拦截；账本把「冒充企图」与「字段确实缺失」分成两个计数器——后者是数据问题，前者是纪律问题，混计就看不出自欺 |
| ClassLoader 与版本 | `different_loaders_are_not_merged_into_one_definition`、`a_hot_swapped_class_definition_produces_a_distinct_identity`（集成侧）、`content_digest_is_the_stronger_binding_evidence`、`an_unloader_identity_text_cannot_borrow_the_only_binding` | 同名类在两个 ClassLoader 下是两个身份（§4.2）；热替换后的类定义版本产生新身份而非覆盖旧身份（§4.4「不同版本不得无证据合并」）；绑定证据分两档且 `CodeArtifact.digest`（内容寻址）强于文本声明，弱档必须在报告里标明「不是内容寻址」；无绑定表时不许借用唯一一条绑定 |
| 不可判定即显式 | `a_missing_class_binding_yields_no_identity`、`an_unbound_class_never_gets_a_guessed_identity`（集成侧）、`internal_name_normalization_does_not_guess`、`every_unresolved_reason_reaches_the_quality_summary` | 缺 `ClassBinding` 出 `Unresolved` 而**不填 `None` 蒙过去**；内部名规范化只做声明过的机械变换，不猜重载签名；每条不可判定原因都进 `QualityIssue` / `ProfileQualityDimension`，即「身份缺口」在质量摘要里可见而不是只存在于返回值 |
| 非 Java 帧 | `native_and_unrecognized_frames_stay_visible_without_impersonating_a_method`（lib + 集成两侧同名） | native / kernel / JVM 内部帧走 `Anonymous`：**保留在图里但不冒充方法身份**（§4.2 用在身份维度——不用零或占位名代替未知） |
| 帧形态标注 | `frame_type_tags_match_the_s7_3_six_labels`、`reason_partition_is_frozen_for_the_report` | 帧形态标签与 `JPA-04-008` §7.3 的六类逐一对应（数量与名字都被断言，新增类别即红）；`UnresolvedReason` 的分区在报告口径上被冻结，避免同一缺口今天报 A 明天报 B |
| **真实格式**（本轮新增，`tests/real_format.rs`） | `real_exported_frame_text_never_yields_an_admissible_identity`、`the_same_real_frames_resolve_once_evidence_is_declared_and_bound`、`real_chains_build_a_tree_whose_weight_matches_the_independent_jfr_total`、`a_real_chain_difference_reports_a_removal_without_inventing_numbers` | 吃§4 第 ② 层的真实 GD-S02 栈链：真实导出物上裁决必须 **0 放行**且逐帧计入冒充计数器（而非字段缺失）；证据补齐后只到 `declared_only`、`content_addressed` 恒 0；树根 Total 之和等于第三方工具报出的 10371；`Self` / `invocations` 保持未知；差分在真实数据上只出有证据的数字 |

## 4. 测试数据版本

本包的输入分两层，分工写死在文件里、不混用：

**① 规则层（不读任何夹具文件）**：`tests/identity.rs` 8 例、`tests/callgraph.rs` 13 例、`tests/diff.rs` 10 例全部经 `tests/common/mod.rs` 手搭 `Frame` / `SymbolContext` / `ProfileBaseline`。它们存在的理由是：双 ClassLoader、热替换、缺绑定、非 Java 帧这些证据组合在真实样本里**不存在**（`tests/fixtures/` 无同一类的两个 ClassLoader 实例），用真实数据只能证明「单绑定能过门」。因此这些用例断言的是**规则**（哪种证据组合出哪种 verdict），期望值写在用例里且不来自被测函数返回值。

**② 真实格式层（本轮新增，`tests/real_format.rs` 4 例）**：输入是真实 JDK 21 JFR `jdk.ExecutionSample` 的栈链——`poc/reports/data/POC-05-real-chains.txt`（`distinct=3` / `total=10371`，源头是 `tests/fixtures/jfr/GD-S02-jdk21-darwin-arm64-cpu/raw/recording.jfr`，Chunks 1 / Duration 30 s）。期望值由 **JDK 官方 `jfr` 工具**独立给出并已复核：`jfr summary` 报 10371 条 `jdk.ExecutionSample`，`jfr print` 聚合出 10369 / 1 / 1，与取证文件逐数吻合（两条命令与输出在本目录 **`evidence/jfr-tool-crosscheck.txt`**，Temurin `jfr` 21.0.13.1）。依计划 §Stage 0 纪律「PoC 与产品代码共享数据、不共享代码」，本文件只读 PoC 的数据文件，**不 path 依赖 `poc-05-profile`**。一处口径要交代：链方向取自 POC-05 归一化后的**根帧在前**，而 `jfr print` 原样是叶子在前——本文件不复算方向，只吃已归档的取证件。

真实层跑出的四条结论本身就是验收点：真实导出物只有 `类.方法` 文本（无 JVM 描述符、无 ClassLoader 标识、无类定义版本），因此身份裁决必须**一帧都不放行**，且逐帧记为「冒充企图」`ClassNamePlusMethodNameOnly` 而非「字段缺失」（两个计数器混计就看不出自欺）、质量摘要恰 1 行且 `observed ==` 帧数；补齐声明证据后同一批帧全部可采信，但档位只计 `declared_only`、`content_addressed` 恒 0（本轮无 `CodeArtifact` 摘要证据，不得记为内容寻址）；建树后树根 `total_weight` 之和**恰等于 `jfr` 工具独立报出的 10371**（既不造权重也不丢权重），从不作为叶子的方法 `Self` 为 `None` 而非 `0.0`，`invocations` 全为 `None`（§18.3-4 不得由样本数换算调用次数），同输入两遍建树键序逐元素相同；丢掉一条真实链做差分时，消失侧的 `candidate` 是 `None` 而不是 0、Δ 恰为取负的真实样本数、变小的行数恰等于被丢链上的不同身份数，而 `InvocationCount` 口径下**一行都不产出**。

**差分侧的一条实现级发现**（写进数据节，因为它改变用例构造）：差分两侧若各建一份 `SymbolContext`，同一个类会因 `SymbolContext::new(jvm())` 里的 **`JvmInstanceId::new()` 是 UUIDv7**（时间 + 随机）而被归到不同的 JVM 实例下，叠上类定义版本按下标分配 ⇒ 身份键完全不相交，差分报出「6 个身份全部消失」这种假结论（首轮实测就是这样红的）。`ClassIdentity` 的四分量（`crates/domain/src/class.rs:160-169`：`jvm_instance_id` / `class_loader_id` / `internal_name` / `definition_version`）全部参与合并，所以两侧必须共用同一份绑定（`shared_context()`）——`tests/common/mod.rs` 的 `context_for` 注释早就写了这条约束，本用例是把它从「注释」变成「跑得住的断言」。修完后才真正在测「样本差」而不是「证据差」。这条同时是 §4.4「不同版本不得无证据合并」的反面教材：合并键不稳时，差分自己会先骗人。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-analysis-method --all-features`。**规则层用例**是纯函数（无 IO / 无时钟 / 无随机、HashMap 遍历不参与输出），故跨轮可复现；`is_admissible()` 的语义变更会被 `jpa-domain` 的 `enum_cardinality` + `serde_contract` 与本包的 `IDENTITY_GATE` 常量引用同时捕获。

**真实格式用例不在此列**，差异必须逐条说清：① 它有一次文件读（`poc/reports/data/POC-05-real-chains.txt`，git 已跟踪且头部写明生成命令与 `git f35bc41`）；② 它构造 `SymbolContext` 时会碰 `JvmInstanceId::new()`（UUIDv7，含时间与随机）——因此**可复现的是输出键的标签序列，不是 UUID 本身**（用例断言的 `key.label()` 由类名 + 描述符拼成，不含 UUID；真实的两遍建树比较就是这么做的）；③ 它依赖本机 Temurin 21 生成的夹具 `GD-S02`，该文件的 sha256 与场景登记在 `tests/fixtures/INDEX.csv`（WP-P4-001/002 已引）。本包未断言「不同进程跑出相同 UUID」——那是错的期望。

## 6. 性能数据

同轮日志：`jpa_analysis_method` lib 26 用例 **0.00 s**、`tests/identity.rs` 8 用例 **0.00 s**、增补的 `tests/real_format.rs` 4 用例 **0.00 s**（读一份 5 行取证文本 + 建 3 条链的图，成本可忽略）。绑定表是 `(ClassLoader 文本, 内部名)` 哈希键，裁决复杂度随**唯一身份数**而非帧出现次数增长；未做全帧去重预排序（排序在 WP-P4-011 的节点键上做）。本包未设绝对时延门槛（属计划 §6.4 之外，登记为限制）。

## 7. 已知限制

1. **本包尚无产品出口**（⇒ 清单偏差 **D-64**）：`jpa-analysis-method` 除 `Cargo.toml:44` 的 workspace 声明与架构守护名单外**没有任何消费者**——`crates/application` 未引用它，`jpa cpu analyze` 输出的是栈/方法热点（analysis-cpu 路径），不含 `MethodIdentity` 维度的身份账本。因此「不可判定身份进质量摘要」目前只在库层可观测，用户在 CLI/桌面上看不到那张账。放开出口需要 application 层的读回路径（`cpu_service.rs` 同族改动），属下一轮。
2. **本轮两条真实来源都无法产出可采信身份**（⇒ 清单偏差 **D-65**，叠在 **D-56** 的身份侧）：这不是推断而是 grep 可查的两处实现事实——① collapsed 路径 `crates/data-access/src/entity_store/profile.rs:465-478` 明写「descriptor / ClassLoader / class version / Code Location 一律不填」，所以 `JavaFrameIdentity::is_name_only()` 为真；② **JFR 路径不建 `JavaFrameIdentity`**（`grep -rn "JavaFrameIdentity" crates/data-access/src/entity_store/jfr.rs` 无命中）。因此 `real_format.rs` 里能出 `Resolved` 的那几个用例，其描述符与绑定是**测试注入的证据**，只能证明「证据齐备时裁决器会放行」，**不得读成「真实数据已能出方法身份」**——本文首轮草稿里那句「能出 `Resolved` 的是 JFR 侧带元数据的帧」是错的，已按上述取证改掉。实际结论是：**方法身份在 P4 首轮对任何真实输入恒不可用**，能兑现的是「拒绝冒充 + 把缺口记进质量摘要」。
3. **包 / 类两级聚合未做**：官方包名是「方法、类和包的身份解析」，本包交付的是**方法身份 + 其所属类定义身份**；`Frame` 上的类名到 `ClassIdentity` 的独立台账、以及包级（package）归并没有单独成表（包的归属可从类名文本推出，但按 §7.2 纪律不能靠文本推定身份，故宁缺不冒充）。
4. 描述符缺失时的重载消歧只到「报 `Unresolved`」这一层，不猜参数匹配（`internal_name_normalization_does_not_guess`）。

## 8. 验收结论

**ACCEPTED（带 §7 限制，范围按 §本文开头的项目内裁定）**。判定关键在 §16.3 第 4/5/7/8 条：第 4 条由 §4 第 ② 层直接满足——真实 GD-S02 栈链上跑出的四条结论（§3 末行）其期望值由 JDK 官方 `jfr` 工具独立给出（转写件 `evidence/jfr-tool-crosscheck.txt`），Mock/手搭部分只用来证规则而不是证结果；第 5/6 条由缺绑定、缺描述符、无 ClassLoader 归属、非 Java 帧、被借用的唯一绑定、真实链消失六类异常路径各有独立用例保证，且都被规定为「显式 Unresolved + 进质量摘要」而不是降级；原始可追溯性由 `FrameOrigin` / `SymbolizationStatus` 随身份一起携带保证；关键语义与 `JPA-04-008` §4、`JPA-02-007` §7.2 逐条对齐——最硬的一条是 §3 第 1 行的「**身份只能从 `is_admissible()` 这道门出来**」被写成两条独立用例：常量断言钉名字、假 `Resolved` 证出口拦得住，所以将来加捷径会让本包直接红。**§7 第 1 条（无产品出口）与第 2 条（真实输入恒不可采信）是本包不进产品可见面的两个独立原因**，均写成偏差而非沉默；本包的 ACCEPTED 只覆盖「身份裁决器与账本的库能力」，不覆盖「用户能拿到方法身份」。
