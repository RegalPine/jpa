//! 帧形态证据（JPA-07-004 §8.3 第 9~12 项、JPA-02-003 §18.4 第 6 条）。
//!
//! 这一层只做一件事：把 collapsed 里的**一个文本片段**标成
//! Java / Native / Inline / Kernel / 未知，并**写清判定依据**。
//! 两条纪律直接决定本文件的写法：
//!
//! 1. **只标证据，不猜语义**（§8.4）。帧文本不能告诉我们这次采样是 CPU 还是
//!    wall-clock，因此这里绝不出现任何 profile-type 判定。
//! 2. **推断帧不得伪装成直接采集**（§18.4 第 6 条）。凡是靠命名约定得出的
//!    形态，[`FrameEvidence::basis()`] 一律返回 [`FrameBasis::NamingConvention`]
//!    而不是 `Observed`；下游据此把可信度压到 `Inferred`，无法把「看起来像
//!    native」读成「采集器证明它是 native」。
//!
//! 判定表是 POC-05 实跑校准出来的（`poc/reports/POC-05-实验报告.md` §8.3）：
//! async-profiler 的 collapsed 里 native 帧带 `native.` / `kernel.` 前缀或
//! `Java_` JNI 符号名，inline 帧带 `inline.` 前缀，`[ ]` 包裹是 perf/vtrace 风格；
//! **剩下没有点号也没有斜杠的裸词**（如本仓库 GD-P12 里的 `hotpath`）既不能
//! 判 Java 也不能判 native，只能落 `Unknown`。把它判成 Java 会让 WP-P4-010 的
//! 方法身份凭空多出可_admissible_ 候选，属于造数。

/// 帧形态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FrameKind {
    /// Java 帧：含 `.`（`java.util.HashMap.get`）或 `/`（`java/lang/Thread.run`）
    Java,
    /// 明确标了 `inline.` 前缀的 Java inline 帧
    Inline,
    /// JNI / C 符号（`Java_...`）或 `native.` 前缀
    Native,
    /// 内核帧（`kernel.` 前缀或 `[kernel]` 包裹）
    Kernel,
    /// 裸词等无法判定的形态
    Unknown,
}

impl FrameKind {
    /// 全部取值（供枚举基数守护与测试遍历）。
    pub const ALL: [FrameKind; 5] = [
        FrameKind::Java,
        FrameKind::Inline,
        FrameKind::Native,
        FrameKind::Kernel,
        FrameKind::Unknown,
    ];

    /// 规范标签（进 IR 字段，全仓库唯一口径）。
    pub const fn label(self) -> &'static str {
        match self {
            FrameKind::Java => "JAVA",
            FrameKind::Inline => "INLINE",
            FrameKind::Native => "NATIVE",
            FrameKind::Kernel => "KERNEL",
            FrameKind::Unknown => "UNKNOWN",
        }
    }

    /// 是否属于「非 Java 帧」。
    ///
    /// 注意 `Unknown` **不算**非 Java：形态未知不等于不是 Java，把它算进来会让
    /// 下游的「native 占比」凭空变大。
    pub const fn is_non_java(self) -> bool {
        matches!(
            self,
            FrameKind::Inline | FrameKind::Native | FrameKind::Kernel
        )
    }

    /// 形态证据是否足以作为方法身份候选（JPA-02-003 §18.4 的口径）。
    ///
    /// `Inline` 单列是因为 async-profiler 的 inline 帧是**推断出的**内联关系：
    /// 它有合法的全限定方法名，可以作为身份候选，但必须带 `basis` 一起传递。
    pub const fn identity_candidate(self) -> bool {
        matches!(self, FrameKind::Java | FrameKind::Inline)
    }
}

/// 判定依据（§18.4 第 6 条的载体）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameBasis {
    /// 采集器显式标注（`inline.` / `native.` / `kernel.` / `[..]`）
    CollectorMarker,
    /// 命名约定推断（`Java_` 前缀、含 `.`/`/`）
    NamingConvention,
    /// 无证据
    None,
}

/// 一帧的形态证据。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameEvidence {
    /// 形态
    pub kind: FrameKind,
    /// 判定依据
    pub basis: FrameBasis,
}

impl FrameEvidence {
    /// 依据标签（与 `domain::profile` 的可信度口径对齐，但本层不依赖 domain）。
    pub const fn basis(self) -> FrameBasis {
        self.basis
    }

    /// 是否为直接观测到的形态（`CollectorMarker` 才算）。
    ///
    /// `Java_…` 走 `NamingConvention`：我们只知道它长得像 JNI 符号，不知道采集器
    /// 是否真把它当 native 帧处理。
    pub fn is_direct_observation(self) -> bool {
        self.basis == FrameBasis::CollectorMarker
    }
}

/// 给一帧文本定形态。
///
/// 入参是 [`crate::grammar::collapse_line`] 切出来的原始片段（未 trim 也兼容）。
pub fn classify_frame(text: &str) -> FrameEvidence {
    let token = text.trim();
    if token.is_empty() {
        return FrameEvidence {
            kind: FrameKind::Unknown,
            basis: FrameBasis::None,
        };
    }
    // 采集器显式前缀优先于任何形状推断
    if let Some(rest) = token.strip_prefix("inline.") {
        let _ = rest;
        return FrameEvidence {
            kind: FrameKind::Inline,
            basis: FrameBasis::CollectorMarker,
        };
    }
    if let Some(rest) = token.strip_prefix("kernel.") {
        let _ = rest;
        return FrameEvidence {
            kind: FrameKind::Kernel,
            basis: FrameBasis::CollectorMarker,
        };
    }
    if let Some(rest) = token.strip_prefix("native.") {
        let _ = rest;
        return FrameEvidence {
            kind: FrameKind::Native,
            basis: FrameBasis::CollectorMarker,
        };
    }
    // perf / vtrace 风格的 `[kernel]`、`[unknown]`
    if token.starts_with('[') && token.ends_with(']') {
        let inner = &token[1..token.len() - 1];
        return FrameEvidence {
            kind: if inner == "kernel" {
                FrameKind::Kernel
            } else {
                FrameKind::Native
            },
            basis: FrameBasis::CollectorMarker,
        };
    }
    // JNI 导出符号：命名约定，不是采集器标注
    if token.starts_with("Java_") {
        return FrameEvidence {
            kind: FrameKind::Native,
            basis: FrameBasis::NamingConvention,
        };
    }
    // HotSpot 内部符号 `_ZN...`（mangled C++）同样是命名约定
    if token.starts_with("_Z") {
        return FrameEvidence {
            kind: FrameKind::Native,
            basis: FrameBasis::NamingConvention,
        };
    }
    if token.contains('.') || token.contains('/') {
        return FrameEvidence {
            kind: FrameKind::Java,
            basis: FrameBasis::NamingConvention,
        };
    }
    FrameEvidence {
        kind: FrameKind::Unknown,
        basis: FrameBasis::None,
    }
}

/// 一条栈链的形态汇总（进 `PROFILE_STACK_TRACE` 记录，供质量检测与展示）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChainProfile {
    /// Java 帧数
    pub java: u32,
    /// inline 帧数
    pub inline: u32,
    /// native 帧数
    pub native: u32,
    /// kernel 帧数
    pub kernel: u32,
    /// 形态未知帧数
    pub unknown: u32,
    /// 是否有采集器直接标注的帧
    pub has_direct: bool,
}

impl ChainProfile {
    /// 汇总一条链。
    pub fn of<'a>(chain: impl Iterator<Item = &'a str>) -> Self {
        let mut out = Self::default();
        for frame in chain {
            let evidence = classify_frame(frame);
            match evidence.kind {
                FrameKind::Java => out.java += 1,
                FrameKind::Inline => out.inline += 1,
                FrameKind::Native => out.native += 1,
                FrameKind::Kernel => out.kernel += 1,
                FrameKind::Unknown => out.unknown += 1,
            }
            out.has_direct |= evidence.is_direct_observation();
        }
        out
    }

    /// 链上帧的总数。
    pub const fn total(self) -> u32 {
        self.java + self.inline + self.native + self.kernel + self.unknown
    }

    /// 是否整条链都没有可判定形态（深栈全裸词时会出现，必须可见）。
    pub const fn all_unknown(self) -> bool {
        self.unknown == self.total() && self.total() > 0
    }

    /// 转成 IR 字段对（顺序固定，跨轮可复现）。
    pub fn fields(self) -> Vec<(String, String)> {
        vec![
            ("frame_java".to_string(), self.java.to_string()),
            ("frame_inline".to_string(), self.inline.to_string()),
            ("frame_native".to_string(), self.native.to_string()),
            ("frame_kernel".to_string(), self.kernel.to_string()),
            ("frame_unknown".to_string(), self.unknown.to_string()),
            (
                "frame_direct".to_string(),
                if self.has_direct { "true" } else { "false" }.to_string(),
            ),
        ]
    }
}

/// 栈链的方向说明（§8.3 第 9 项）。
///
/// async-profiler 的 collapsed 是**根在前**（`main;a;b`），而 JFR 的
/// `jdk.ExecutionSample` 栈是**叶子在前**。两路数据收敛到同一个 `Stack` 时
/// 必须带这个标签，否则聚合会把父子关系整体倒转——这是静默错误，数字照样对。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainOrder {
    /// 根在前（collapsed）
    RootFirst,
    /// 叶子在前（JFR）
    LeafFirst,
}

impl ChainOrder {
    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            ChainOrder::RootFirst => "ROOT_FIRST",
            ChainOrder::LeafFirst => "LEAF_FIRST",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collector_markers_win_over_shape_inference() {
        // `native.java.util.HashMap_get` 同时具备前缀与点号：前缀是采集器标注，必须赢
        let evidence = classify_frame("native.java.util.HashMap_get");
        assert_eq!(evidence.kind, FrameKind::Native);
        assert_eq!(evidence.basis, FrameBasis::CollectorMarker);
        assert!(evidence.is_direct_observation());
    }

    #[test]
    fn java_shapes_are_recognised_but_only_as_convention() {
        for token in ["java.util.HashMap.get", "java/lang/Thread.run"] {
            let evidence = classify_frame(token);
            assert_eq!(evidence.kind, FrameKind::Java, "{token}");
            assert_eq!(evidence.basis, FrameBasis::NamingConvention);
            assert!(!evidence.is_direct_observation());
        }
    }

    #[test]
    fn bare_words_stay_unknown_instead_of_being_called_java() {
        // GD-P12 里的 `hotpath` / `fib` / `main` 全属此类：判 Java 就是造数
        for token in ["main", "hotpath", "fib", "base", "compute"] {
            let evidence = classify_frame(token);
            assert_eq!(evidence.kind, FrameKind::Unknown, "{token}");
            assert_eq!(evidence.basis, FrameBasis::None);
            assert!(!evidence.kind.identity_candidate());
        }
    }

    #[test]
    fn empty_and_bracketed_frames_are_distinguished() {
        assert_eq!(classify_frame("").kind, FrameKind::Unknown);
        assert_eq!(classify_frame("  ").kind, FrameKind::Unknown);
        assert_eq!(classify_frame("[kernel]").kind, FrameKind::Kernel);
        assert_eq!(classify_frame("[unknown]").kind, FrameKind::Native);
        assert_eq!(
            classify_frame("Java_java_lang_System_arraycopy").kind,
            FrameKind::Native
        );
        assert_eq!(
            classify_frame("_ZN7VMThread9thread_loopEv").kind,
            FrameKind::Native
        );
    }

    #[test]
    fn inline_frames_are_identity_candidates_with_a_recorded_basis() {
        let evidence = classify_frame("inline.java.util.HashMap_hash");
        assert_eq!(evidence.kind, FrameKind::Inline);
        assert!(evidence.kind.identity_candidate());
        assert!(evidence.kind.is_non_java());
    }

    #[test]
    fn chain_profile_counts_every_frame_exactly_once() {
        let chain = [
            "main",
            "java/lang/Thread.run",
            "inline.x_y",
            "native.z",
            "[kernel]",
        ];
        let profile = ChainProfile::of(chain.iter().copied());
        assert_eq!(profile.total() as usize, chain.len());
        assert_eq!(
            (profile.java, profile.inline, profile.native, profile.kernel, profile.unknown),
            (1, 1, 1, 1, 1),
            "五帧各归一档：main=unknown、java/lang/Thread.run=java、inline.x_y=inline、native.z=native、[kernel]=kernel"
        );
        assert!(profile.has_direct);
        assert!(!profile.all_unknown());
    }

    #[test]
    fn all_unknown_chain_is_reportable() {
        let profile = ChainProfile::of(["a", "b", "c"].iter().copied());
        assert!(profile.all_unknown());
        assert!(!ChainProfile::default().all_unknown(), "空链不算全未知");
    }

    #[test]
    fn kind_labels_are_stable_and_exhaustive() {
        let labels: Vec<&str> = FrameKind::ALL.iter().map(|kind| kind.label()).collect();
        assert_eq!(
            labels,
            vec!["JAVA", "INLINE", "NATIVE", "KERNEL", "UNKNOWN"]
        );
    }

    #[test]
    fn chain_order_is_explicit_because_collapsed_and_jfr_differ() {
        assert_eq!(ChainOrder::RootFirst.label(), "ROOT_FIRST");
        assert_eq!(ChainOrder::LeafFirst.label(), "LEAF_FIRST");
        assert_ne!(ChainOrder::RootFirst, ChainOrder::LeafFirst);
    }
}
