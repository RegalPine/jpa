//! §13.3 Stack Normalization：把 `model::Sample` 的栈折成「可聚合的键序列」。
//!
//! 这一步最容易偷工：把归一化写成 `frames.iter().map(|f| f.symbol)` 就完事，
//! 于是无符号帧被静默丢掉（权重凭空消失）、递归被展开成两倍宽度、截断栈被当成
//! 完整栈参与求和。本模块的三条纪律：
//!
//! 1. **不丢权重**：无符号/空名帧并入占位键 `<unresolved>` 而不是删掉——删一个帧
//!    就等于删它的权重，`Σ Self == total_weight` 会当场破。
//! 2. **每个动作都留计数**：折叠了几层、几个帧没名字、几条栈被截断，全部进
//!    [`NormStats`] 并由报告打印，聚合结果可被人复核。
//! 3. **折叠只吃相邻重复**：`a;b;a` 是数据环路不是递归，必须留在树上（Stage 4 的
//!    「递归 vs 环路可区分」在聚合侧的落点）。

use poc_05_profile::model::{
    Frame, ProfileType, Sample, SampleWeight, StackOrigin, StackStatus, SymbolizationStatus,
};
use serde::Serialize;

/// 无符号帧的占位键：它**参与**聚合，因此权重永远有归属。
pub const UNRESOLVED_KEY: &str = "<unresolved>";

/// 归一化开关。默认值就是 POC-10 主轮的口径，其余组合用于负例。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct NormOptions {
    /// 折叠**相邻**重复帧（递归）。`false` 时递归臂按深度铺开。
    pub fold_recursion: bool,
    /// 线程名并入栈键（`true` ⇒ 每线程一棵子树；`false` ⇒ 跨线程按名合并）。
    pub thread_scoped: bool,
}

impl Default for NormOptions {
    fn default() -> Self {
        Self {
            fold_recursion: true,
            thread_scoped: false,
        }
    }
}

/// 一条归一化后的栈。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NormStack {
    pub stack_id: String,
    pub recording_id: String,
    pub thread: Option<String>,
    /// 归一化后的帧键序列，**root → leaf**（POC-05 §8.3-8 已把 JFR 的 leaf→root 翻好）。
    pub frames: Vec<String>,
    /// 整条 `SampleWeight` 一起带走：聚合层的可加性守卫（`summable_with` / `is_valid` /
    /// `is_consistent_with`）需要单位、语义、来源、原文四个维度，只留 `f64` 就全丢了。
    pub weight: SampleWeight,
    /// 声明的 Profile 类型（文本格式表达不了，必须由来源臂声明，POC-05 §8.4）。
    pub profile_type: ProfileType,
    /// 原栈帧数（归一化前），用于证「折叠没丢权重」。
    pub frames_before: usize,
    pub unresolved_frames: usize,
    pub folded: usize,
    /// 栈被采集器截断 ⇒ 它的 Total 只是下界，不得当完整调用链证据。
    pub truncated: bool,
    /// 栈内含不可走帧（`[unknown]` / 符号化失败）⇒ 路径不完整。
    pub has_unwalkable: bool,
    /// 叶子帧身份是否可采纳（§18.1-5）：不可采纳 ⇒ Self 落在未知帧上而非方法上。
    pub leaf_admissible: bool,
    pub origin: StackOrigin,
}

/// 一个来源的归一化统计（报告用，也是「不吞数据」的证据）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct NormStats {
    pub stacks_in: usize,
    pub stacks_out: usize,
    pub frames_in: usize,
    pub frames_out: usize,
    pub unresolved_frames: usize,
    pub consecutive_folded: usize,
    pub truncated_stacks: usize,
    pub stacks_with_unwalkable: usize,
    pub depth_max_before: usize,
    pub depth_max_after: usize,
    /// 归一化后一个帧都不剩的栈（真实存在：整条栈全空且被折叠吃掉）。
    pub empty_stacks: usize,
}

/// 帧键：**保留** marker 前缀（`native.` / `inline.` / `kernel.` / `[unknown]`），
/// 它们是语义不是噪声；只有真的没有符号文本时才落到占位键。
fn frame_key(f: &Frame) -> String {
    match f.symbol_name.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => UNRESOLVED_KEY.to_string(),
    }
}

fn is_unwalkable(f: &Frame) -> bool {
    matches!(f.symbolization_status, SymbolizationStatus::Failed)
        || matches!(f.frame_type, poc_05_profile::model::FrameType::UnknownFrame)
}

/// 归一化一个来源的全部样本。`declared` 是该来源的 Profile 类型声明。
pub fn normalize(
    samples: &[Sample],
    declared: ProfileType,
    o: &NormOptions,
) -> (Vec<NormStack>, NormStats) {
    let mut st = NormStats {
        stacks_in: samples.len(),
        ..Default::default()
    };
    let mut out = Vec::with_capacity(samples.len());
    for s in samples {
        st.frames_in += s.stack.frames.len();
        let mut frames: Vec<String> = Vec::with_capacity(s.stack.frames.len());
        let mut unresolved = 0usize;
        let mut folded_here = 0usize;
        for f in &s.stack.frames {
            let k = frame_key(f);
            if k == UNRESOLVED_KEY {
                unresolved += 1;
            }
            // 连续重复只保留一个：递归臂的宽度不该按重复次数放大
            if o.fold_recursion && frames.last().is_some_and(|last| *last == k) {
                folded_here += 1;
                continue;
            }
            frames.push(k);
        }
        st.unresolved_frames += unresolved;
        st.consecutive_folded += folded_here;
        st.frames_out += frames.len();

        let has_unwalkable = s.stack.frames.iter().any(is_unwalkable);
        if has_unwalkable {
            st.stacks_with_unwalkable += 1;
        }
        // 截断 = 栈链本身被采集器削短。`UnwindFailed` / marker 导致的
        // `truncation_reason`（野文本里裸词均判 UnknownFrame）归 `has_unwalkable`，
        // 不能混成「截断」——否则每条合成栈都被误标成 Total 仅下界。
        let truncated = matches!(
            s.stack.stack_status,
            StackStatus::Truncated | StackStatus::Partial
        ) || s
            .stack
            .truncation_reason
            .as_deref()
            .is_some_and(|r| r.contains("截断") || r.contains("深度上限"));
        if truncated {
            st.truncated_stacks += 1;
        }
        if frames.is_empty() {
            st.empty_stacks += 1;
        }
        st.depth_max_before = st.depth_max_before.max(s.stack.frames.len());
        st.depth_max_after = st.depth_max_after.max(frames.len());

        let thread = if o.thread_scoped {
            s.thread
                .java_name
                .clone()
                .or_else(|| s.thread.os_name.clone())
                .or_else(|| s.thread.id.map(|i| format!("tid-{i}")))
        } else {
            None
        };

        out.push(NormStack {
            stack_id: s.stack.stack_id.clone(),
            recording_id: s.recording_id.clone(),
            thread,
            frames,
            weight: s.weight.clone(),
            profile_type: declared,
            frames_before: s.stack.frames.len(),
            unresolved_frames: unresolved,
            folded: folded_here,
            truncated,
            has_unwalkable,
            leaf_admissible: s
                .stack
                .frames
                .last()
                .map(Frame::identity_is_admissible)
                .unwrap_or(false),
            origin: s.stack.origin,
        });
    }
    st.stacks_out = out.len();
    (out, st)
}

impl NormStack {
    /// 叶子键（`None` = 空栈，权重计入残差而不是任何帧）。
    pub fn leaf(&self) -> Option<&str> {
        self.frames.last().map(String::as_str)
    }

    /// 栈来源的机器可读名（报告披露「重建」与「直接采集」的差别）。
    pub fn origin_label(origin: StackOrigin) -> &'static str {
        match origin {
            StackOrigin::DirectCapture => "DirectCapture",
            StackOrigin::ReconstructedFromText => "ReconstructedFromText",
            StackOrigin::Unknown => "Unknown",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use poc_05_profile::collapsed::{parse, CollapsedOptions};

    fn stacks(text: &str) -> Vec<Sample> {
        parse(text, "t", &CollapsedOptions::default()).samples
    }

    fn norm(samples: &[Sample], o: NormOptions) -> (Vec<NormStack>, NormStats) {
        normalize(samples, ProfileType::CpuSampling, &o)
    }

    #[test]
    fn recursion_folds_without_losing_weight() {
        let s = stacks("rec;fib;fib;fib;base 25\n");
        let (out, st) = norm(&s, NormOptions::default());
        assert_eq!(out[0].frames, vec!["rec", "fib", "base"]);
        assert_eq!(st.consecutive_folded, 2);
        assert_eq!(out[0].weight.value, 25.0, "折叠只改形状，不改权重");
        assert_eq!((st.frames_in, st.frames_out), (5, 3));
    }

    #[test]
    fn unfold_keeps_every_depth() {
        let s = stacks("rec;fib;fib;base 25\n");
        let (out, st) = norm(
            &s,
            NormOptions {
                fold_recursion: false,
                ..Default::default()
            },
        );
        assert_eq!(out[0].frames.len(), 4);
        assert_eq!(st.consecutive_folded, 0);
    }

    #[test]
    fn non_adjacent_repeat_is_not_recursion() {
        // 数据环路（a;b;a）与递归（a;a;a）必须可区分：折叠只吃相邻重复。
        let s = stacks("a;b;a;c 4\n");
        let (out, st) = norm(&s, NormOptions::default());
        assert_eq!(out[0].frames, vec!["a", "b", "a", "c"]);
        assert_eq!(st.consecutive_folded, 0);
    }

    #[test]
    fn thread_scoped_keeps_thread_dimension() {
        let plain = stacks("worker-1;task;compute 20\n");
        let (out, _) = norm(
            &plain,
            NormOptions {
                thread_scoped: true,
                ..Default::default()
            },
        );
        // 未开 `-t` 的 collapsed 里首帧是方法名，不该被当成线程名
        assert_eq!(out[0].thread, None);

        let t = parse(
            "pool-1-thread-1;a;b 3\npool-2-thread-1;a;c 4\n",
            "t",
            &CollapsedOptions::default(),
        );
        assert!(t.thread_per_line, "线程名形态必须被识别成 -t");
        let (out2, _) = norm(
            &t.samples,
            NormOptions {
                thread_scoped: true,
                ..Default::default()
            },
        );
        assert_eq!(out2[0].thread.as_deref(), Some("pool-1-thread-1"));
    }

    #[test]
    fn unknown_frame_is_kept_and_counted() {
        let s = stacks("main;[unknown];leaf 2\n");
        let (out, st) = norm(&s, NormOptions::default());
        assert!(out[0].has_unwalkable);
        assert_eq!(st.stacks_with_unwalkable, 1);
        assert_eq!(out[0].frames.len(), 3, "不可走帧仍是栈的一部分");
    }

    #[test]
    fn missing_symbol_goes_to_placeholder_not_the_bin() {
        // 删掉一个无符号帧 = 删掉它的权重。占位键保证 `Σ Self == total_weight` 不破。
        let mut s = stacks("main;x;y 7\n");
        s[0].stack.frames[1].symbol_name = None;
        let (out, st) = norm(&s, NormOptions::default());
        assert_eq!(out[0].frames, vec!["main", UNRESOLVED_KEY, "y"]);
        assert_eq!(st.unresolved_frames, 1);
        assert_eq!(out.iter().map(|n| n.weight.value).sum::<f64>(), 7.0);
    }

    #[test]
    fn truncated_stack_is_flagged_as_such() {
        let mut s = stacks("main;a;b 3\n");
        s[0].stack.stack_status = StackStatus::Truncated;
        s[0].stack.truncation_reason = Some("超过采集深度上限".into());
        let (out, st) = norm(&s, NormOptions::default());
        assert!(out[0].truncated);
        assert_eq!(st.truncated_stacks, 1);
    }
}
