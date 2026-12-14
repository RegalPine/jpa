//! 跨 dump 横向对比的线程侧（**M3**，JPA-01-006 §10 与 JPA-04-007 §9.4）。
//!
//! ## 为什么线程侧也要一份
//!
//! 现场那 4 份 thread dump 的「exec 线程从 175 涨到 240」「同一条线程一直停在
//! `socketRead0`」是手工比出来的。`thread analyze --second-file` 已经给了**状态迁移**
//! （M/L 两侧的 lifecycle 差分），但它按线程名配对、且只吃两份；本节按
//! `(线程名, 栈顶帧)` 配对，能回答「这批同名线程是不是都还在同一个地方」。
//!
//! ## 三条纪律
//!
//! | 纪律 | 落点 |
//! |---|---|
//! | 输入是**折出来的事实**而不是解析层类型 | 本 crate 不得依赖 `parser-*`（架构守护规则 5），故 [`ThreadDump`] 由 `jpa-application` 组装 |
//! | 字段名带方向 | [`ThreadDelta`] 全是 `baseline_* / current_* / *_delta_signed` |
//! | 只报读数差不报原因 | [`ThreadDelta::verdict`] 只有「同键同形态 / 同键换形态 / 只在一侧」四档，没有评价 |
//!
//! ## 同名线程按「出现次数」聚合
//!
//! 一份 dump 里 `http-nio2-...-exec-12` 这类名字可能重复（不同快照、不同 JVM 段），
//! 而 `(名字, 栈顶帧)` 相同的线程本来就该是一组：所以 join 键相同的行**计条数**而不是
//! 覆盖，[`ThreadDelta::baseline_occurrences`] 就是那一组的规模。

//! ## 为什么本模块在 `ThreadDiff` 上不带 M1 的栈观测
//!
//! [`ThreadSample::wait_bucket`] 已经把 M1 的分桶结果作为**输入**带进来了（由
//! `jpa-application` 调 `stack_signature::classify_stack_top` 后填入）。本层只算两次
//! 快照的桶差，不再扫一遍帧：一次读取多处复用是 M1 定的口径。

use std::collections::HashMap;

use jpa_domain::profile::ComparabilityVerdict;

use crate::stack_signature::WaitBucket;

/// 一份线程快照的线程侧事实（由调用方从解析结果折出来）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadDump {
    /// 快照标签（通常是文件名）
    pub label: String,
    /// 采集时刻（epoch 毫秒）；缺省 = 该份没给
    pub captured_at_ms: Option<u64>,
    /// 线程样本
    pub threads: Vec<ThreadSample>,
    /// 可比性档（身份要素由调用方判定，本层不新建 verdict）
    pub comparability: ComparabilityVerdict,
}

/// 一条线程的可对比读数。
///
/// 只放**本层会读的四项**：栈顶形态、等待桶、头行 cpu。线程状态与存活时长
/// 在生命周期段与计时表里已有自己的位置，搬到这里变成没人读的八股字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadSample {
    /// 线程名
    pub name: String,
    /// 栈顶帧方法全名；无栈时 `None`（**不等于**「没在等」）
    pub stack_top_frame: Option<String>,
    /// 栈顶等待桶
    pub wait_bucket: WaitBucket,
    /// 头行累计 cpu（毫秒）；JVM 未给时 `None`
    pub cpu_time_ms: Option<u64>,
}

/// 两次快照里同一 `(名字, 栈顶帧)` 一组的对比行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadDelta {
    /// 线程名
    pub name: String,
    /// 栈顶帧（join 键的一部分，所以同一行两侧必然相同；无栈为 `None`）
    pub stack_top_frame: Option<String>,
    /// 基线侧出现条数；不在基线侧为 `None`
    pub baseline_occurrences: Option<u64>,
    /// 对比侧出现条数
    pub current_occurrences: Option<u64>,
    /// `current - baseline`（缺侧按 0 参与减法）
    pub occurrences_delta_signed: i64,
    /// 基线侧这一组观测到的等待桶集合（去重升序）。
    ///
    /// 长度 > 1 不是 bug：join 键只锁到**栈顶帧**，而同名同栈顶的一批线程，
    /// 往下找到的原因帧可以不同（三个都停在 `Unsafe.park`，两个在 `take`、
    /// 一个在 `poll`）。这里保留集合而不是取首条，是为了让「组内本来就不齐」
    /// 这件事读得出来——取首条会让基线侧的四种形态看起来只有一种。
    pub baseline_wait_buckets: Vec<WaitBucket>,
    /// 对比侧的等待桶集合
    pub current_wait_buckets: Vec<WaitBucket>,
    /// 基线侧累计 cpu（毫秒）
    pub baseline_cpu_time_ms: Option<u64>,
    /// 对比侧累计 cpu（毫秒）
    pub current_cpu_time_ms: Option<u64>,
    /// `current - baseline`（毫秒）；任一侧缺失则 `None`，**不当 0 算**
    pub cpu_time_delta_signed: Option<i64>,
    /// 这一行的三档形态
    pub verdict: ThreadDeltaVerdict,
}

/// 一行的形态档位（只有位置事实，没有评价）。
///
/// 前两个档位看起来重复，其实不是：join 键含栈顶帧，所以同一行两侧的
/// **栈顶帧**必然相同；能不同的只有 `classify_stack_top` 的结果——栈顶帧一样、
/// 向下找到的原因帧集合不同（例如同为 `Unsafe.park` 但一个是 `take` 一个是 `poll`）。
/// 这种情况在旧版结构里会被静默读成「完全没变」。
///
/// 集合相同才叫 [`ThreadDeltaVerdict::SamePosition`]，因此「基线侧齐、对比侧散」
/// 也会落到 [`ThreadDeltaVerdict::Moved`]：它说的是**这一组的形态构成变了**，
/// 不是「这条线程动了」——同键组本来就没有线程同一性可言。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ThreadDeltaVerdict {
    /// 两侧都有同键行，且栈顶等待形态没换档
    SamePosition,
    /// 两侧都有同键行，但栈顶等待形态换了档
    Moved,
    /// 只在基线侧
    BaselineOnly,
    /// 只在对比侧
    CurrentOnly,
}

impl ThreadDeltaVerdict {
    /// 全部取值（用例遍历用）。
    pub const ALL: [ThreadDeltaVerdict; 4] = [
        ThreadDeltaVerdict::SamePosition,
        ThreadDeltaVerdict::Moved,
        ThreadDeltaVerdict::BaselineOnly,
        ThreadDeltaVerdict::CurrentOnly,
    ];

    /// 机器可读标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            ThreadDeltaVerdict::SamePosition => "SAME_POSITION",
            ThreadDeltaVerdict::Moved => "MOVED",
            ThreadDeltaVerdict::BaselineOnly => "BASELINE_ONLY",
            ThreadDeltaVerdict::CurrentOnly => "CURRENT_ONLY",
        }
    }

    /// 人读措辞。
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            ThreadDeltaVerdict::SamePosition => "同一栈顶形态",
            ThreadDeltaVerdict::Moved => "同栈顶但等待形态集合不同",
            ThreadDeltaVerdict::BaselineOnly => "只在基线侧",
            ThreadDeltaVerdict::CurrentOnly => "只在对比侧",
        }
    }

    /// 行序优先级（数字小的排前）。
    ///
    /// 为什么不用枚举声明序：一份现场 dump 里 `SamePosition` 往往是多数（百级），
    /// 而上层报告要对差分行做 Top-N 截断——把「什么都没变」排前面，截断后
    /// 留下的全是不变的那批，真正换档的行反而被削掉。
    #[must_use]
    pub const fn change_rank(self) -> u8 {
        match self {
            ThreadDeltaVerdict::Moved => 0,
            ThreadDeltaVerdict::BaselineOnly => 1,
            ThreadDeltaVerdict::CurrentOnly => 2,
            ThreadDeltaVerdict::SamePosition => 3,
        }
    }
}

/// 两次快照的线程侧差分。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadDiff {
    /// 基线侧标签
    pub baseline_label: String,
    /// 对比侧标签
    pub current_label: String,
    /// 差分行，按「变化优先度」排序（见 [`ThreadDeltaVerdict::change_rank`]）：
    /// 同优先级内 `|occurrences_delta|` desc → 线程名 → 栈顶帧
    pub rows: Vec<ThreadDelta>,
    /// 各档行数
    pub verdict_counts: Vec<(ThreadDeltaVerdict, usize)>,
    /// 基线侧线程条数
    pub baseline_thread_count: usize,
    /// 对比侧线程条数
    pub current_thread_count: usize,
    /// 线程总数差（`current - baseline`）
    pub thread_count_delta_signed: i64,
    /// 栈顶等待桶在两次的读数差（M1 那张表的横向版）
    pub wait_bucket_deltas: Vec<WaitBucketDelta>,
    /// 两侧可比性档（取更严的一档）
    pub comparability: ComparabilityVerdict,
    /// 基线侧时刻反而更晚（调用方传参顺序与时间相反），只披露不换序
    pub swapped: bool,
    /// 口径说明
    pub note: String,
}

/// 一个等待桶在两次的读数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitBucketDelta {
    /// 桶标签
    pub bucket: WaitBucket,
    /// 基线侧条数
    pub baseline_threads: usize,
    /// 对比侧条数
    pub current_threads: usize,
    /// `current - baseline`
    pub threads_delta_signed: i64,
}

/// 按 `(线程名, 栈顶帧)` hash join 两次快照，O(T1 + T2)。
///
/// 本层**不纠正参数顺序**：谁在前就叫 `baseline_*`。两份都带时刻且发现基线侧更晚时，
/// 把 [`ThreadDiff::swapped`] 置真——现场那次是手工乱序传进来的，披露比悄悄换序
/// 更容易被发现（与内存侧的 `timeline::diff_snapshots` 同纪律，但本 crate 不得
/// 依赖兄弟 analysis，故只写约定不引类型）。
#[must_use]
pub fn diff_dumps(baseline: &ThreadDump, current: &ThreadDump) -> ThreadDiff {
    let mut left: HashMap<(&str, Option<&str>), LeftGroup> = HashMap::new();
    for sample in &baseline.threads {
        let entry = left
            .entry((sample.name.as_str(), sample.stack_top_frame.as_deref()))
            .or_insert(LeftGroup {
                occurrences: 0,
                buckets: Vec::new(),
                cpu_time_ms: None,
            });
        entry.occurrences += 1;
        push_bucket(&mut entry.buckets, sample.wait_bucket);
        // cpu 取该组最大值而不是首条：同名一组里首条可能恰好没头行计数
        if let Some(value) = sample.cpu_time_ms {
            entry.cpu_time_ms = Some(entry.cpu_time_ms.map_or(value, |max: u64| max.max(value)));
        }
    }
    let mut right: HashMap<(&str, Option<&str>), RightGroup> = HashMap::new();
    for sample in &current.threads {
        let entry = right
            .entry((sample.name.as_str(), sample.stack_top_frame.as_deref()))
            .or_insert(RightGroup {
                occurrences: 0,
                buckets: Vec::new(),
                cpu_time_ms: None,
            });
        entry.occurrences += 1;
        push_bucket(&mut entry.buckets, sample.wait_bucket);
        if let Some(value) = sample.cpu_time_ms {
            entry.cpu_time_ms = Some(entry.cpu_time_ms.map_or(value, |max: u64| max.max(value)));
        }
    }
    let mut rows: Vec<ThreadDelta> = Vec::new();
    for ((name, frame), l) in &left {
        let key = (*name, *frame);
        let r = right.get(&key);
        let (verdict, current_buckets) = match r {
            Some(group) => (
                if group.buckets == l.buckets {
                    ThreadDeltaVerdict::SamePosition
                } else {
                    ThreadDeltaVerdict::Moved
                },
                group.buckets.clone(),
            ),
            None => (ThreadDeltaVerdict::BaselineOnly, Vec::new()),
        };
        let current_occurrences = r.map(|group| group.occurrences);
        let current_cpu = r.and_then(|group| group.cpu_time_ms);
        rows.push(ThreadDelta {
            name: name.to_string(),
            stack_top_frame: frame.map(str::to_string),
            baseline_occurrences: Some(l.occurrences),
            current_occurrences,
            occurrences_delta_signed: signed(current_occurrences.unwrap_or(0))
                - signed(l.occurrences),
            baseline_wait_buckets: l.buckets.clone(),
            current_wait_buckets: current_buckets,
            baseline_cpu_time_ms: l.cpu_time_ms,
            current_cpu_time_ms: current_cpu,
            cpu_time_delta_signed: match (l.cpu_time_ms, current_cpu) {
                (Some(previous), Some(now)) => Some(signed(now) - signed(previous)),
                _ => None,
            },
            verdict,
        });
    }
    for ((name, frame), r) in &right {
        if left.contains_key(&(*name, *frame)) {
            continue;
        }
        rows.push(ThreadDelta {
            name: name.to_string(),
            stack_top_frame: frame.map(str::to_string),
            baseline_occurrences: None,
            current_occurrences: Some(r.occurrences),
            occurrences_delta_signed: signed(r.occurrences),
            baseline_wait_buckets: Vec::new(),
            current_wait_buckets: r.buckets.clone(),
            baseline_cpu_time_ms: None,
            current_cpu_time_ms: r.cpu_time_ms,
            cpu_time_delta_signed: None,
            verdict: ThreadDeltaVerdict::CurrentOnly,
        });
    }
    rows.sort_by(|a, b| {
        a.verdict
            .change_rank()
            .cmp(&b.verdict.change_rank())
            .then_with(|| {
                b.occurrences_delta_signed
                    .abs()
                    .cmp(&a.occurrences_delta_signed.abs())
            })
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.stack_top_frame.cmp(&b.stack_top_frame))
    });
    let verdict_counts = ThreadDeltaVerdict::ALL
        .iter()
        .map(|verdict| {
            (
                *verdict,
                rows.iter().filter(|row| row.verdict == *verdict).count(),
            )
        })
        .filter(|(_, count)| *count > 0)
        .collect();
    let wait_bucket_deltas = WaitBucket::ALL
        .iter()
        .map(|bucket| {
            let previous = baseline
                .threads
                .iter()
                .filter(|sample| sample.wait_bucket == *bucket)
                .count();
            let now = current
                .threads
                .iter()
                .filter(|sample| sample.wait_bucket == *bucket)
                .count();
            WaitBucketDelta {
                bucket: *bucket,
                baseline_threads: previous,
                current_threads: now,
                threads_delta_signed: signed(now as u64) - signed(previous as u64),
            }
        })
        .filter(|row| row.baseline_threads > 0 || row.current_threads > 0)
        .collect();
    let swapped = match (baseline.captured_at_ms, current.captured_at_ms) {
        (Some(previous), Some(now)) => previous > now,
        _ => false,
    };
    ThreadDiff {
        baseline_label: baseline.label.clone(),
        current_label: current.label.clone(),
        rows,
        verdict_counts,
        baseline_thread_count: baseline.threads.len(),
        current_thread_count: current.threads.len(),
        thread_count_delta_signed: signed(current.threads.len() as u64)
            - signed(baseline.threads.len() as u64),
        wait_bucket_deltas,
        comparability: baseline.comparability.max(current.comparability),
        swapped,
        note: concat!(
            "线程按（名字, 栈顶帧）配对，不是按对象身份：跨快照没有可靠的线程同一性判据。",
            "同名一组计条数，条数变化不等于同一批线程增减。",
            "cpu 差只在两侧都有头行计数时才给，缺侧不补 0。"
        )
        .to_string(),
    }
}

/// 去重升序插入。一组的桶数只会是个位数，`binary_search` + `insert`
/// 比再开一个 `BTreeSet` 便宜，而且直接给出可比较的稳定序。
fn push_bucket(buckets: &mut Vec<WaitBucket>, bucket: WaitBucket) {
    if let Err(index) = buckets.binary_search(&bucket) {
        buckets.insert(index, bucket);
    }
}

/// `u64 → i64` 的饱和转换（线程条数与毫秒计数都够不到 `i64::MAX`，
/// 但饱和比 `as` 的静默截断好读：截断会把一个巨大的差写成负数）。
fn signed(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// 一份 dump 里 `(名字, 栈顶帧)` 同键一组的基线侧累加器。
#[derive(Debug)]
struct LeftGroup {
    occurrences: u64,
    buckets: Vec<WaitBucket>,
    cpu_time_ms: Option<u64>,
}

/// 对比侧的累加器。
#[derive(Debug)]
struct RightGroup {
    occurrences: u64,
    buckets: Vec<WaitBucket>,
    cpu_time_ms: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(
        name: &str,
        frame: Option<&str>,
        bucket: WaitBucket,
        cpu: Option<u64>,
    ) -> ThreadSample {
        ThreadSample {
            name: name.to_string(),
            stack_top_frame: frame.map(str::to_string),
            wait_bucket: bucket,
            cpu_time_ms: cpu,
        }
    }

    fn dump(label: &str, threads: Vec<ThreadSample>) -> ThreadDump {
        ThreadDump {
            label: label.to_string(),
            captured_at_ms: None,
            threads,
            comparability: ComparabilityVerdict::Comparable,
        }
    }

    /// 同键的一批线程并成一行并按条数相减；名字不同不跨侧假装配对。
    #[test]
    fn same_key_aggregates_by_occurrences() {
        let baseline = dump(
            "d1",
            vec![
                sample("exec", Some("read0"), WaitBucket::SocketRead, Some(100)),
                sample("exec", Some("read0"), WaitBucket::SocketRead, Some(90)),
                sample("exec-9", Some("read0"), WaitBucket::SocketRead, Some(80)),
            ],
        );
        // 三条同名同栈顶 ⇒ 一行，`current_occurrences = 3`（计条数而不是覆盖）
        let current = dump(
            "d2",
            vec![
                sample("exec", Some("read0"), WaitBucket::SocketRead, Some(200)),
                sample("exec", Some("read0"), WaitBucket::SocketRead, Some(210)),
                sample("exec", Some("read0"), WaitBucket::SocketRead, Some(220)),
            ],
        );
        let diff = diff_dumps(&baseline, &current);
        assert_eq!(diff.baseline_thread_count, 3);
        assert_eq!(diff.current_thread_count, 3);
        assert_eq!(diff.thread_count_delta_signed, 0);
        assert_eq!(
            diff.rows.len(),
            2,
            "同名聚合 + 孤儿行，不应多出假配行: {:?}",
            diff.rows
        );
        let exec = diff
            .rows
            .iter()
            .find(|row| row.name == "exec")
            .expect("exec 行缺失");
        assert_eq!(exec.baseline_occurrences, Some(2));
        assert_eq!(exec.current_occurrences, Some(3));
        assert_eq!(exec.occurrences_delta_signed, 1);
        assert_eq!(exec.verdict, ThreadDeltaVerdict::SamePosition);
        assert_eq!(exec.baseline_wait_buckets, [WaitBucket::SocketRead]);
        // cpu 取组内最大值（而不是首条：首条可能恰好没头行计数）
        assert_eq!(exec.baseline_cpu_time_ms, Some(100));
        assert_eq!(exec.current_cpu_time_ms, Some(220));
        assert_eq!(exec.cpu_time_delta_signed, Some(120));
        // `exec-9` 对不上任何键：它是「只在基线侧」，不是「从 exec 动了」
        let orphan = diff
            .rows
            .iter()
            .find(|row| row.name == "exec-9")
            .expect("exec-9 行缺失");
        assert_eq!(orphan.verdict, ThreadDeltaVerdict::BaselineOnly);
        assert_eq!(orphan.current_occurrences, None);
        assert_eq!(orphan.current_wait_buckets, []);
        assert_eq!(orphan.occurrences_delta_signed, -1);
        assert_eq!(orphan.cpu_time_delta_signed, None);
    }

    /// 同键但两侧的等待形态集合不同 ⇒ `Moved`（栈顶帧相同也能读出变化）。
    #[test]
    fn same_key_with_a_different_bucket_set_is_moved() {
        let baseline = dump(
            "d1",
            vec![
                sample("parked", Some("park"), WaitBucket::Park, None),
                sample("parked", Some("park"), WaitBucket::BlockingQueueTake, None),
            ],
        );
        let current = dump(
            "d2",
            vec![sample("parked", Some("park"), WaitBucket::Park, None)],
        );
        let diff = diff_dumps(&baseline, &current);
        assert_eq!(diff.rows.len(), 1);
        let row = &diff.rows[0];
        assert_eq!(row.verdict, ThreadDeltaVerdict::Moved);
        assert_eq!(row.baseline_occurrences, Some(2));
        assert_eq!(row.current_occurrences, Some(1));
        assert_eq!(row.occurrences_delta_signed, -1);
        assert_eq!(
            row.baseline_wait_buckets,
            [WaitBucket::BlockingQueueTake, WaitBucket::Park]
        );
        assert_eq!(row.current_wait_buckets, [WaitBucket::Park]);
    }

    /// 名字相同但栈顶换了 ⇒ 两行（一侧一行），必须读成「只在某侧」而不是「动了」。
    #[test]
    fn a_changed_top_frame_shows_as_two_one_side_rows() {
        let baseline = dump(
            "d1",
            vec![sample(
                "w-1",
                Some("take"),
                WaitBucket::BlockingQueueTake,
                None,
            )],
        );
        let current = dump(
            "d2",
            vec![sample("w-1", Some("read0"), WaitBucket::SocketRead, None)],
        );
        let diff = diff_dumps(&baseline, &current);
        assert_eq!(diff.rows.len(), 2, "{:?}", diff.rows);
        let verdicts: Vec<_> = diff.rows.iter().map(|row| row.verdict).collect();
        assert!(verdicts.contains(&ThreadDeltaVerdict::BaselineOnly));
        assert!(verdicts.contains(&ThreadDeltaVerdict::CurrentOnly));
    }

    /// 参数交换 ⇒ 条数差反号，等待桶读数差也反号。
    #[test]
    fn swapping_the_arguments_flips_every_delta() {
        let a = dump(
            "d1",
            vec![
                sample("t", Some("f"), WaitBucket::SocketRead, Some(10)),
                sample("u", Some("g"), WaitBucket::Park, Some(20)),
            ],
        );
        let b = dump(
            "d2",
            vec![sample("t", Some("f"), WaitBucket::SocketRead, Some(35))],
        );
        let forward = diff_dumps(&a, &b);
        let backward = diff_dumps(&b, &a);
        assert_eq!(forward.thread_count_delta_signed, -1);
        assert_eq!(backward.thread_count_delta_signed, 1);
        let left = forward
            .wait_bucket_deltas
            .iter()
            .map(|row| (row.bucket, row.threads_delta_signed))
            .collect::<HashMap<_, _>>();
        let right = backward
            .wait_bucket_deltas
            .iter()
            .map(|row| (row.bucket, row.threads_delta_signed))
            .collect::<HashMap<_, _>>();
        assert_eq!(left.get(&WaitBucket::Park), Some(&-1));
        assert_eq!(right.get(&WaitBucket::Park), Some(&1));
        for (bucket, value) in &left {
            assert_eq!(right.get(bucket), Some(&-*value), "{bucket:?} 的反号不成立");
        }
        // cpu 差同样反号，且缺侧不补 0
        let row = forward
            .rows
            .iter()
            .find(|item| item.name == "t")
            .expect("t 行缺失");
        assert_eq!(row.cpu_time_delta_signed, Some(25));
        let flipped = backward
            .rows
            .iter()
            .find(|item| item.name == "t")
            .expect("交换后 t 行缺失");
        assert_eq!(flipped.cpu_time_delta_signed, Some(-25));
    }

    /// 任一侧没有头行计数 ⇒ cpu 差是 `None`，不能算成 0。
    #[test]
    fn a_missing_counter_is_not_zeroed() {
        let baseline = dump(
            "d1",
            vec![sample("t", Some("f"), WaitBucket::SocketRead, None)],
        );
        let current = dump(
            "d2",
            vec![sample("t", Some("f"), WaitBucket::SocketRead, Some(50))],
        );
        let diff = diff_dumps(&baseline, &current);
        assert_eq!(diff.rows.len(), 1);
        assert_eq!(diff.rows[0].cpu_time_delta_signed, None);
        assert_eq!(diff.rows[0].baseline_cpu_time_ms, None);
        assert_eq!(diff.rows[0].current_cpu_time_ms, Some(50));
    }

    /// 时刻乱序只披露、不换序。
    #[test]
    fn a_later_baseline_is_disclosed_not_relabelled() {
        let mut baseline = dump("newer", vec![sample("t", None, WaitBucket::Other, None)]);
        baseline.captured_at_ms = Some(2000);
        let mut current = dump("older", vec![sample("t", None, WaitBucket::Other, None)]);
        current.captured_at_ms = Some(1000);
        let diff = diff_dumps(&baseline, &current);
        assert!(diff.swapped, "参数顺序反了却没披露");
        assert_eq!(diff.baseline_label, "newer");
        assert!(!diff_dumps(&current, &baseline).swapped);
    }

    /// 无栈线程的栈顶是 `None`：它得能单独成行，不能被当成「和任何帧都同档」。
    #[test]
    fn a_thread_without_a_stack_stands_on_its_own() {
        let baseline = dump("d1", vec![sample("ghost", None, WaitBucket::Other, None)]);
        let current = dump("d2", vec![sample("ghost", None, WaitBucket::Other, None)]);
        let diff = diff_dumps(&baseline, &current);
        assert_eq!(diff.rows.len(), 1);
        assert_eq!(diff.rows[0].stack_top_frame, None);
        assert_eq!(diff.rows[0].verdict, ThreadDeltaVerdict::SamePosition);
    }

    /// 行序是「变化优先」：同键同形态的多数行不得把换档行挤出窗口。
    #[test]
    fn unchanged_rows_sort_last_so_top_n_keeps_the_changed_ones() {
        let mut baseline_threads = vec![sample("moved", Some("park"), WaitBucket::Park, None)];
        let mut current_threads = vec![sample(
            "moved",
            Some("park"),
            WaitBucket::BlockingQueueTake,
            None,
        )];
        for name in ["same-0", "same-1", "same-2", "same-3", "same-4"] {
            baseline_threads.push(sample(name, Some("f"), WaitBucket::SocketRead, None));
            current_threads.push(sample(name, Some("f"), WaitBucket::SocketRead, None));
        }
        baseline_threads.push(sample("vanished", Some("z"), WaitBucket::Other, None));
        current_threads.push(sample("appeared", Some("z"), WaitBucket::Other, None));
        let diff = diff_dumps(&dump("d1", baseline_threads), &dump("d2", current_threads));
        let ranks: Vec<u8> = diff
            .rows
            .iter()
            .map(|row| row.verdict.change_rank())
            .collect();
        assert_eq!(
            ranks,
            {
                let mut sorted = ranks.clone();
                sorted.sort_unstable();
                sorted
            },
            "行序没按变化优先度单调递增: {:?}",
            diff.rows
                .iter()
                .map(|row| row.verdict.label())
                .collect::<Vec<_>>()
        );
        assert_eq!(diff.rows[0].verdict, ThreadDeltaVerdict::Moved);
        assert_eq!(
            diff.rows.last().expect("至少有一行").verdict,
            ThreadDeltaVerdict::SamePosition
        );
        // 截断到 3 行时留下的必须是有变化的三行
        let top3: Vec<_> = diff
            .rows
            .iter()
            .take(3)
            .map(|row| row.name.as_str())
            .collect();
        assert_eq!(top3, ["moved", "vanished", "appeared"]);
    }

    /// 措辞红线 + 档位标签自反：每个变体都得有自己的标签，且不含结论级用词。
    #[test]
    fn every_verdict_has_a_label_and_none_of_them_concludes() {
        const FORBIDDEN: [&str; 6] = ["泄漏", "卡死", "根因是", "必然", "导致了", "确认"];
        let mut seen = std::collections::BTreeSet::new();
        for verdict in ThreadDeltaVerdict::ALL {
            assert!(
                seen.insert(verdict.label()),
                "标签重复：{}",
                verdict.label()
            );
            for text in [verdict.label(), verdict.describe()] {
                for word in FORBIDDEN {
                    assert!(!text.contains(word), "{text} 含结论级用词 {word:?}");
                }
            }
        }
        let note = diff_dumps(&ThreadDump::default(), &ThreadDump::default()).note;
        for word in FORBIDDEN {
            assert!(!note.contains(word), "口径说明含结论级用词 {word:?}");
        }
    }

    /// 空对空：零行、零计数，但不能崩，也不能冒出任何一档计数。
    #[test]
    fn two_empty_dumps_diff_to_nothing() {
        let diff = diff_dumps(&ThreadDump::default(), &ThreadDump::default());
        assert!(diff.rows.is_empty());
        assert!(diff.verdict_counts.is_empty());
        assert!(diff.wait_bucket_deltas.is_empty());
        assert_eq!(diff.thread_count_delta_signed, 0);
    }
}
