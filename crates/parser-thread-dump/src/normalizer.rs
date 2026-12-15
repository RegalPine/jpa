//! §10.6 语义映射：快照字段、锁/等待关系记录与会话统计。

use crate::error::{issue_codes, ParseIssue, ParserResult};
use crate::input::truncate_text;
use crate::sink::{BatchWriter, ParseSink};
use crate::*;
use jpa_kernel::{Duration, Timestamp};

/// 单次解析的中转统计。
#[derive(Debug, Default)]
pub(crate) struct Tally {
    pub(crate) counts: OutcomeCounts,
    pub(crate) issues: Vec<ParseIssue>,
    pub(crate) blocks: u64,
    pub(crate) with_java_state: u64,
    pub(crate) without_java_state: u64,
    pub(crate) name_only: u64,
    pub(crate) transitions: u64,
    pub(crate) deadlocks: u64,
    pub(crate) unmatched_smr: u64,
    pub(crate) last_byte: u64,
}

/// 一次 `parse` 调用内的会话状态（记录 ID 发号 + 溯源 + 计数）。
///
/// 独立成结构而不是把可变状态堆在 `parse` 局部变量里，是为了让每一类记录生成
/// 函数都能拿到同一份 `source_id / format_version / options` 口径（§19.2 九项
/// 可追溯要素必须在所有记录上保持一致）。
pub(crate) struct Session {
    /// `options.fingerprint()` 是一次 SHA-256 加 64 次 `format!`，整份输入内不会变，
    /// 因此会话开始时算一次，逐记录的来源引用只克隆它（原先是每条记录算一次）。
    pub(crate) options_fingerprint: String,
    pub(crate) source_id: String,
    pub(crate) format_version: String,
    /// JVM 实例关联键（会话级，理由见 [`ThreadIdentity::from_block`]）
    pub(crate) instance_key: Option<String>,
    pub(crate) seq: u64,
    pub(crate) tally: Tally,
}

/// 快照级聚合字段（`THREAD_DUMP_SNAPSHOT` 记录携带）。
///
/// 这些字段不是便利品而是**验收断言的落点**：`tests/fixtures/INDEX.csv` 对
/// GD-003 的 `expected_summary` 直接要求 `thread_count>=10`、`state_line_count>=10`、
/// `blocked_count>=1`、`timed_waiting_count>=1`，下游必须能从**一条**快照记录读到
/// 它们，而不是自己重算一遍各层口径。
fn snapshot_fields(snapshot: &DumpSnapshot<'_>) -> Vec<(String, String)> {
    let mut fields = Vec::new();
    let state_count = snapshot.java_state_count() as u64;
    let total = snapshot.blocks.len() as u64;
    fields.push(("thread_count".to_string(), total.to_string()));
    fields.push(("state_line_count".to_string(), state_count.to_string()));
    for state in ThreadState::ALL {
        let key = match state {
            ThreadState::New => "new_count",
            ThreadState::Runnable => "runnable_count",
            ThreadState::Blocked => "blocked_count",
            ThreadState::Waiting => "waiting_count",
            ThreadState::TimedWaiting => "timed_waiting_count",
            ThreadState::Terminated => "terminated_count",
            ThreadState::Unknown => "unknown_state_count",
        };
        fields.push((
            key.to_string(),
            (snapshot.count_state(state) as u64).to_string(),
        ));
    }
    let mut kinds = [0u64; 4];
    for block in &snapshot.blocks {
        let kind = block.header.classify(block.has_virtual_mount_evidence());
        let slot = ThreadKind::ALL
            .iter()
            .position(|candidate| *candidate == kind)
            .unwrap_or(3);
        kinds[slot] += 1;
    }
    fields.push(("platform_thread_count".to_string(), kinds[0].to_string()));
    fields.push(("virtual_thread_count".to_string(), kinds[1].to_string()));
    fields.push(("carrier_thread_count".to_string(), kinds[2].to_string()));
    fields.push(("unmarked_thread_count".to_string(), kinds[3].to_string()));
    if let Some(pid) = snapshot.pid {
        fields.push(("pid".to_string(), pid.to_string()));
    }
    if let Some(major) = snapshot.jdk_major {
        fields.push(("jdk_major".to_string(), major.to_string()));
    }
    if let Some(vm_line) = &snapshot.vm_line {
        fields.push(("vm_line".to_string(), truncate_text(vm_line, 256)));
    }
    if let Some(length) = snapshot.smr_length {
        fields.push((
            "smr_java_thread_list_length".to_string(),
            length.to_string(),
        ));
        fields.push((
            "smr_matches_state_lines".to_string(),
            (length == state_count).to_string(),
        ));
    }
    if let Some(elements) = snapshot.smr_elements {
        fields.push(("smr_listed_element_count".to_string(), elements.to_string()));
        if let Some(length) = snapshot.smr_length {
            // JVM 自报长度与实际列出地址数的自洽性：不一致说明 dump 本身被截断，
            // 而不能归因于解析器漏行
            fields.push((
                "smr_elements_match_length".to_string(),
                (elements == length).to_string(),
            ));
        }
    }
    fields.push((
        "deadlock_section_count".to_string(),
        snapshot.deadlocks.len().to_string(),
    ));
    // JVM 自报总数与实际重建出的段数并列给出，且直接给出是否一致：GD-S07 的
    // `analysis_must` 要求「不一致时报来源冲突而不是取其一」，那就不能让下游自己
    // 去比两个来源（它会比不回来），也不能在这里替它选一个。
    if let Some(declared) = snapshot.deadlock_declared_total {
        fields.push(("deadlock_declared_total".to_string(), declared.to_string()));
        fields.push((
            "deadlock_counts_match".to_string(),
            (declared == snapshot.deadlocks.len() as u64).to_string(),
        ));
    }
    for (key, value) in &snapshot.metadata {
        fields.push((
            format!("vm_{}", key.to_ascii_lowercase().replace(' ', "_")),
            value.clone(),
        ));
    }
    fields
}

impl Session {
    /// 下一个记录 ID（批内唯一，§13.2）。
    fn next_id(&mut self) -> String {
        self.seq += 1;
        format!("tdr-{}", self.seq)
    }

    /// 构造带完整定位的来源引用（§13.2 七段溯源的原料）。
    fn reference(&self, byte_start: u64, byte_end: u64, record_index: u64) -> SourceReference {
        SourceReference::native(
            &self.source_id,
            THREAD_DUMP_PARSER_ID,
            THREAD_DUMP_PARSER_VERSION,
        )
        .with_bytes(byte_start, byte_end.saturating_sub(byte_start))
        .with_record(record_index)
        .with_format_version(&self.format_version)
        .with_options_fingerprint(self.options_fingerprint.clone())
    }

    /// 交付记录并更新计数。
    ///
    /// 三档分开而不是只看 `partial`：带阻断级问题的记录（`ERROR`）既不是成功
    /// 也不能与普通残缺记录混为一谈，`options.max_errors` 要靠 `failed` 才能
    /// 真正实现「问题数达上限即终止」（§4.5）。
    pub(crate) fn emit(
        &mut self,
        writer: &mut BatchWriter<'_, dyn ParseSink + '_>,
        records: Vec<ParsedRecord>,
        at: &Timestamp,
    ) -> ParserResult<()> {
        for record in records {
            if record.quality.has_blocking_issue() {
                self.tally.counts.failed += 1;
            } else if record.is_partial() {
                self.tally.counts.unknown += 1;
            } else if record.quality.state == jpa_kernel::QualityState::Observed {
                // 兜底行只保留了原文、「它是什么」仍未定：算成 success 会虚报解析成功率
                self.tally.counts.unknown += 1;
            } else {
                self.tally.counts.success += 1;
            }
            writer.push(record, at.clone())?;
        }
        Ok(())
    }

    /// 构造一条事件型记录（§10.6 除 `THREAD_SNAPSHOT` 外全部走该通道）。
    fn event_record(
        &mut self,
        kind: &str,
        byte_start: u64,
        byte_end: u64,
        record_index: u64,
        timestamp: Option<ParsedTimestamp>,
        fields: Vec<(String, String)>,
        quality: RecordQuality,
    ) -> ParsedRecord {
        let reference = self.reference(byte_start, byte_end, record_index);
        let event = JvmEventPayload {
            event_name: kind.to_string(),
            type_id: None,
            jvm_instance_id: None,
            duration: None,
            timestamp,
            fields,
        };
        ParsedRecord::new(
            self.next_id(),
            reference,
            kind,
            ParsedPayload::JvmEvent(event),
            quality,
        )
    }

    /// §10.4 第 1 层：会话记录（把 N 份快照串成一个可追溯整体）。
    pub(crate) fn session_record(
        &mut self,
        snapshots: &[DumpSnapshot<'_>],
        total_blocks: u64,
        timestamp: Option<ParsedTimestamp>,
    ) -> ParsedRecord {
        let byte_start = snapshots.first().map_or(0, |snapshot| snapshot.byte_start);
        let byte_end = snapshots
            .last()
            .map_or(0, |snapshot| snapshot.byte_end.max(byte_start + 1));
        let mut fields = vec![
            ("snapshot_count".to_string(), snapshots.len().to_string()),
            ("thread_block_count".to_string(), total_blocks.to_string()),
        ];
        if let Some(first) = snapshots.first() {
            if let Some(major) = first.jdk_major {
                fields.push(("jdk_major".to_string(), major.to_string()));
            }
            if let Some(pid) = first.pid {
                fields.push(("pid".to_string(), pid.to_string()));
            }
        }
        let multi = snapshots.len() > 1;
        let quality = RecordQuality::verified().with_issue(ParseIssue::info(
            if multi {
                issue_codes::DUPLICATE_RECORD
            } else {
                issue_codes::MISSING_REQUIRED_FIELD
            },
            if multi {
                format!(
                    "会话含 {} 份快照，线程身份按跨快照匹配聚合（§10.4 第 4 层依赖快照顺序）",
                    snapshots.len()
                )
            } else {
                "只有 1 份快照：无法产出 Thread State Transition Candidate，\
                 也不得据此断言长期死锁（§10.4/§10.6）"
                    .to_string()
            },
        ));
        self.event_record(
            record_type::THREAD_SESSION,
            byte_start,
            byte_end,
            0,
            timestamp,
            fields,
            quality,
        )
    }

    /// §10.4 第 2 层 + §10.6 聚合字段。
    pub(crate) fn snapshot_records(
        &mut self,
        snapshot: &DumpSnapshot<'_>,
        timestamp: Option<ParsedTimestamp>,
    ) -> Vec<ParsedRecord> {
        let fields = snapshot_fields(snapshot);
        let mut quality = RecordQuality::verified();
        if snapshot.time_raw.is_none() {
            quality = quality
                .with_issue(ParseIssue::warning(
                    td_issue::MISSING_DUMP_TIME,
                    "快照内未出现可判定的 dump 时刻，本快照所有记录只保留相对顺序",
                ))
                .partial("dump 时刻缺失，绝对时间不可用");
        }
        if snapshot.title.is_none() {
            quality = quality.with_issue(ParseIssue::warning(
                issue_codes::INVALID_HEADER,
                "未见 `Full thread dump` 标题行，快照边界按整体处理",
            ));
        }
        // SMR 自报长度与状态行数交叉校验：这是 JVM 自己给出的断言，
        // 不一致说明 dump 被截断或格式超出预期，必须可见而不是静默通过
        if let Some(length) = snapshot.smr_length {
            let observed = snapshot.java_state_count() as u64;
            if length != observed {
                quality = quality.with_issue(ParseIssue::warning(
                    issue_codes::INVALID_REFERENCE,
                    format!(
                        "`Threads class SMR info` 自报 length={length}，实际解析到 {observed} 条 \
                         `java.lang.Thread.State` 行，二者不一致（dump 可能截断或含未识别格式）"
                    ),
                ));
                self.tally.unmatched_smr += 1;
            }
        }
        let mut records = vec![self.event_record(
            record_type::THREAD_DUMP_SNAPSHOT,
            snapshot.byte_start,
            snapshot.byte_end,
            snapshot.index,
            timestamp.clone(),
            fields,
            quality,
        )];
        for (key, value) in &snapshot.metadata {
            records.push(self.metadata_record(key, value, snapshot, timestamp.as_ref()));
        }
        if let Some(length) = snapshot.smr_length {
            records.push(self.metadata_record(
                "threads_class_smr_info",
                &length.to_string(),
                snapshot,
                timestamp.as_ref(),
            ));
        }
        if let Some(pid) = snapshot.pid {
            records.push(self.metadata_record(
                "pid",
                &pid.to_string(),
                snapshot,
                timestamp.as_ref(),
            ));
        }
        records
    }

    /// VM 级元数据单条记录（§10.2 里不属于任何线程的信息）。
    fn metadata_record(
        &mut self,
        key: &str,
        value: &str,
        snapshot: &DumpSnapshot<'_>,
        timestamp: Option<&ParsedTimestamp>,
    ) -> ParsedRecord {
        let quality = RecordQuality::verified();
        self.event_record(
            record_type::VM_METADATA,
            snapshot.byte_start,
            snapshot.byte_end,
            snapshot.index,
            timestamp.cloned(),
            vec![
                ("name".to_string(), key.to_string()),
                ("value".to_string(), value.to_string()),
            ],
            quality,
        )
    }

    /// §10.2 + §10.4 第 3 层 + §10.6 前四类：一个线程块展开成多条记录。
    ///
    /// 一个块产 `THREAD_SNAPSHOT`（结构化线程观测）、`THREAD_ENTITY`（身份）、
    /// `THREAD_STACK`（栈本体）、`THREAD_STATE`（状态观测），再按锁行追加
    /// `LOCK_OWNERSHIP` / `LOCK_WAIT`。拆开的理由与 `gc_log` 的 usage 一致：
    /// 下游按类型过滤即可拿到干净视图，不必从一个大对象里挑字段。
    pub(crate) fn block_records(
        &mut self,
        block: &ThreadBlock<'_>,
        snapshot: &DumpSnapshot<'_>,
        timestamp: Option<&ParsedTimestamp>,
    ) -> Vec<ParsedRecord> {
        let mut records = Vec::new();
        let identity =
            ThreadIdentity::from_block(&block.header, snapshot.index, self.instance_key.as_deref());
        let kind = block.header.classify(block.has_virtual_mount_evidence());
        let mut quality = RecordQuality::verified();
        let mut uncertainty = Vec::new();

        if block.java_state.is_none() {
            quality = quality
                .with_issue(ParseIssue::warning(
                    td_issue::NO_JAVA_STATE,
                    format!(
                        "线程 `{}` 无 `java.lang.Thread.State:` 行（JVM 内部线程属正常情形），\
                         状态按 §10.3 UNKNOWN 处理；头部描述 `{}` 是 OS 描述，不得当 Java 状态",
                        truncate_text(&block.header.name, 64),
                        block.header.description.as_deref().unwrap_or("-")
                    ),
                ))
                // 状态是 §10.2 的主字段，拿不到就是不完整：显式标 PARTIAL 而不只留
                // 一条 warning——下游需要能按「这条记录的 Java 状态未经确认」检索
                .partial("无 java.lang.Thread.State 行，Java 状态按 §10.3 UNKNOWN 处理");
            uncertainty.push("无 Java 状态行".to_string());
            self.tally.without_java_state += 1;
        } else {
            self.tally.with_java_state += 1;
        }
        if identity.name_only() {
            quality = quality
                .with_issue(ParseIssue::warning(
                    td_issue::NAME_ONLY_IDENTITY,
                    "该线程只有名称可用，§10.4 明确线程名不得单独作唯一身份，跨快照不合并",
                ))
                .partial("身份仅由线程名确定");
            self.tally.name_only += 1;
        }
        if block.no_stack_trace {
            quality = quality.with_issue(ParseIssue::warning(
                td_issue::STACK_TRUNCATED,
                "JVM 明确给出 `No stack trace`，栈信息缺失（不得推断为无栈）",
            ));
        }
        if !block.header.unknown_attributes.is_empty() {
            quality = quality.with_issue(ParseIssue::warning(
                issue_codes::UNKNOWN_SEMANTIC_FIELD,
                format!(
                    "线程头部出现未识别属性 {:?}，已原文保留（§6.2 未知字段策略）",
                    block
                        .header
                        .unknown_attributes
                        .iter()
                        .map(|(key, _)| key.clone())
                        .collect::<Vec<_>>()
                ),
            ));
        }
        if block.thread_group.is_none() {
            // §10.2 要求解析 Thread Group，但 HotSpot 默认不输出：如实标注而不是
            // 留个 None 让下游以为「解析到了空线程组」
            uncertainty.push("该格式未输出 Thread Group（§10.2 字段位保留但无值）".to_string());
        }
        if kind == ThreadKind::Carrier {
            uncertainty.push("载体线程状态不得解释为所挂载虚拟线程的状态（§10.5）".to_string());
            quality = quality.with_issue(ParseIssue::info(
                td_issue::VIRTUAL_MOUNT_UNKNOWN,
                "识别到虚拟线程挂载证据，但未挂载/已挂载的虚拟线程清单不在本 dump 中，\
                     不得由载体状态外推",
            ));
        }
        for line in &block.other_lines {
            quality = quality.with_issue(ParseIssue::warning(
                issue_codes::UNKNOWN_SEMANTIC_FIELD,
                format!(
                    "块内出现未归类行 `{}`，已原文保留",
                    truncate_text(line.text, 160)
                ),
            ));
        }
        quality.uncertainty.extend(uncertainty);

        // ① THREAD_SNAPSHOT：§10.4 第 3 层，用专用载荷，时间需手工回填
        let lock_lines: Vec<String> = block
            .monitors()
            .iter()
            .map(|line| format!("{} {}", line.kind.label(), line.raw))
            .collect();
        let stack_truncated =
            block.no_stack_trace || (block.frames.is_empty() && !block.other_lines.is_empty());
        let snapshot_payload = ThreadSnapshotPayload {
            thread_name: block.header.name.clone(),
            java_thread_id: block.header.java_thread_id,
            native_thread_id: block.header.native_thread_id.clone(),
            java_state: block
                .java_state
                .or(Some(ThreadState::Unknown))
                .map(ThreadState::label)
                .map(str::to_string),
            daemon: block.header.daemon,
            priority: block.header.priority,
            frames: block
                .frames
                .iter()
                .map(|frame| frame.raw.to_string())
                .collect(),
            stack_truncated,
            lock_lines,
            thread_kind: Some(kind),
            snapshot_index: Some(snapshot.index),
        };
        let reference = self.reference(block.byte_start, block.byte_end, block.lineno);
        let mut record = ParsedRecord::new(
            self.next_id(),
            reference,
            record_type::THREAD_SNAPSHOT,
            ParsedPayload::ThreadSnapshot(snapshot_payload),
            quality.clone(),
        );
        // `ParsedRecord::new` 只从 JvmEvent 派生时间，此处必须显式回填
        record.timestamp = timestamp.cloned();
        records.push(record);
        self.tally.blocks += 1;

        // ② THREAD_ENTITY：身份视图（名称改判、跨快照合并都以此为准）
        let mut entity_fields = vec![
            ("identity".to_string(), identity.describe()),
            ("thread_kind".to_string(), kind.label().to_string()),
            (
                "name_only_identity".to_string(),
                identity.name_only().to_string(),
            ),
        ];
        if let Some(key) = identity.key() {
            entity_fields.push(("identity_key".to_string(), key));
        }
        if let Some(group) = &block.thread_group {
            entity_fields.push(("thread_group".to_string(), group.clone()));
        }
        records.push(self.event_record(
            record_type::THREAD_ENTITY,
            block.byte_start,
            block.byte_end,
            block.lineno,
            timestamp.cloned(),
            entity_fields,
            quality.clone(),
        ));

        // ③ THREAD_STACK：栈本体（§10.6 独立输出，帧序即调用序）
        //
        // 帧形态计数是 WP-P3-009「JNI/native 帧」的落库位置：native 帧与 Java 帧在
        // 锁分析里完全不同（native 帧里拿不到监视器行），只存 `frame_count` 会让
        // 下游无法区分「4 帧全在 JDK」与「4 帧里 3 帧已进本机代码」。
        let mut stack_fields = vec![
            ("frame_count".to_string(), block.frames.len().to_string()),
            (
                "top_frame".to_string(),
                block
                    .frames
                    .first()
                    .map_or_else(|| "-".to_string(), |frame| truncate_text(frame.raw, 256)),
            ),
            (
                "top_frame_kind".to_string(),
                block.frames.first().map_or_else(
                    || "NONE".to_string(),
                    |frame| frame.kind.label().to_string(),
                ),
            ),
            (
                "java_frame_count".to_string(),
                block.count_frames(FrameKind::Java).to_string(),
            ),
            (
                "native_frame_count".to_string(),
                block.count_frames(FrameKind::Native).to_string(),
            ),
            (
                "jvm_native_frame_count".to_string(),
                block.count_frames(FrameKind::JvmNative).to_string(),
            ),
            (
                "unknown_source_frame_count".to_string(),
                block.count_frames(FrameKind::UnknownSource).to_string(),
            ),
            (
                "unclassified_frame_count".to_string(),
                block.count_frames(FrameKind::Other).to_string(),
            ),
            (
                "no_stack_trace".to_string(),
                block.no_stack_trace.to_string(),
            ),
        ];
        if let Some(top) = block.frames.first() {
            stack_fields.push(("top_frame_class".to_string(), top.class().to_string()));
        }
        if block.has_native_frame() {
            // 只登记「执行体进过本机代码」这个事实，不下 Pinning 结论（§6.5 要
            // 求 Pinning 必须有明确证据，单靠 dump 里的 native 帧不够）
            stack_fields.push(("has_native_frame".to_string(), "true".to_string()));
        }
        if stack_truncated {
            stack_fields.push(("stack_truncated".to_string(), "true".to_string()));
        }
        records.push(self.event_record(
            record_type::THREAD_STACK,
            block.byte_start,
            block.byte_end,
            block.lineno,
            timestamp.cloned(),
            stack_fields,
            quality.clone(),
        ));

        // ④ THREAD_STATE：状态观测（含 §10.3 禁令的显式标记）
        let state = block.java_state.unwrap_or(ThreadState::Unknown);
        let mut state_fields = vec![
            ("state".to_string(), state.label().to_string()),
            (
                "state_note".to_string(),
                block.state_note.clone().unwrap_or_default(),
            ),
            (
                "implies_cpu_running".to_string(),
                state.implies_cpu_running().to_string(),
            ),
        ];
        if let Some(elapsed) = duration_from_nanos(block.header.elapsed_ns) {
            state_fields.push(("elapsed_ms".to_string(), (elapsed.as_millis()).to_string()));
        }
        if let Some(cpu) = duration_from_nanos(block.header.cpu_ns) {
            state_fields.push(("cpu_ms".to_string(), cpu.as_millis().to_string()));
        }
        records.push(self.event_record(
            record_type::THREAD_STATE,
            block.byte_start,
            block.byte_end,
            block.lineno,
            timestamp.cloned(),
            state_fields,
            quality,
        ));

        // ⑤⑥ LOCK_OWNERSHIP / LOCK_WAIT（§10.6）
        for monitor in &block.locked_monitors {
            records.push(self.monitor_record(monitor, &identity, block, timestamp, true));
        }
        for monitor in block
            .waiting_to_lock
            .iter()
            .chain(block.waiting_on.iter())
            .chain(block.parking_on.iter())
        {
            records.push(self.monitor_record(monitor, &identity, block, timestamp, false));
        }
        for monitor in &block.ownable_synchronizers {
            // ownable 条目也必须有 `lock_address`：GD-S07 的 AQS 死锁环只能由「谁持有
            // 哪个地址」与「谁 park 在哪个地址」两条联起来，只存一句话就退化成给人看的文本。
            // 字段名与监视器侧保持一致（`thread` 而不是另建一个 `owner`）：下游问
            // 「这把锁谁持」时不能因为持锁来自 `- locked` 还是 ownable 段而查不同的键。
            let fields = vec![
                ("thread".to_string(), identity.describe()),
                ("lock_address".to_string(), monitor.address.to_string()),
                // ownable 段条目同样带 1 基行号：AQS 死锁环的「持有侧」证据
                // 只存在于 `jstack -l` 的这一段，缺行号就无法逐跳复核。
                ("line".to_string(), (monitor.lineno + 1).to_string()),
                (
                    "lock_class".to_string(),
                    monitor.class.unwrap_or("-").to_string(),
                ),
                // 与监视器持有区分开：AQS 持锁不是 monitor owner，不能拿它去解释 BLOCKED
                ("monitor_kind".to_string(), "OWNABLE_HELD".to_string()),
                ("holder_source".to_string(), "SELF".to_string()),
                ("synchronizer".to_string(), truncate_text(monitor.raw, 256)),
                ("raw".to_string(), truncate_text(monitor.raw, 256)),
            ];
            records.push(self.event_record(
                record_type::LOCK_OWNERSHIP,
                block.byte_start,
                block.byte_end,
                block.lineno,
                timestamp.cloned(),
                fields,
                RecordQuality::verified(),
            ));
        }
        // 块内未归类行也必须落成记录：只在 quality.issues 里留一句话，下游按记录
        // 类型检索时看不到原文，等于静默丢弃（§13.3）。
        for line in &block.other_lines {
            records.push(self.log_record(line, snapshot.index, "线程块"));
        }
        records
    }

    /// 一条锁记录。
    ///
    /// 等待侧默认带 `owner_of_waited_lock=UNKNOWN`：单份 dump 里 `waiting to lock <0x..>`
    /// 的持有者要靠**全快照反查**才能确定，本函数不做该反查（反查属于 `analysis`
    /// 层，JPA-07-004 §2.3 明确解析器不越界），但必须把「不知道」写出来。例外是 JVM
    /// 自己在同一行里写了 `held by thread N`——那是 JVM 声明的事实，直接转述。
    fn monitor_record(
        &mut self,
        monitor: &MonitorLine<'_>,
        identity: &ThreadIdentity,
        block: &ThreadBlock<'_>,
        timestamp: Option<&ParsedTimestamp>,
        ownership: bool,
    ) -> ParsedRecord {
        let kind = if ownership {
            record_type::LOCK_OWNERSHIP
        } else {
            record_type::LOCK_WAIT
        };
        let mut fields = vec![
            ("lock_address".to_string(), monitor.address.to_string()),
            // 1 基行号（编辑器与 `waitgraph-census.py` 同一口径）：死锁证据要能
            // 逐跳指回原文那一行，只用 `record_index`（= 线程头行）会全部指到头行。
            ("line".to_string(), (monitor.lineno + 1).to_string()),
            (
                "lock_class".to_string(),
                monitor.class.unwrap_or("-").to_string(),
            ),
            ("monitor_kind".to_string(), monitor.kind.label().to_string()),
            ("thread".to_string(), identity.describe()),
            ("raw".to_string(), truncate_text(monitor.raw, 256)),
        ];
        let mut quality = RecordQuality::verified();
        if ownership {
            fields.push(("holder_source".to_string(), "SELF".to_string()));
            return self.event_record(
                kind,
                block.byte_start,
                block.byte_end,
                block.lineno,
                timestamp.cloned(),
                fields,
                quality,
            );
        }
        match &monitor.holder {
            // 持有者由 JVM 写在本行：转述声明，不扩展成「已经等了多久」
            Some(holder) => {
                fields.push(("owner_of_waited_lock".to_string(), holder.label()));
                fields.push(("holder_source".to_string(), "DECLARED".to_string()));
                if let Some(name) = &holder.name {
                    fields.push(("holder_thread_name".to_string(), name.clone()));
                }
                if let Some(id) = holder.thread_id {
                    fields.push(("holder_thread_id".to_string(), id.to_string()));
                }
            }
            None => {
                fields.push(("owner_of_waited_lock".to_string(), "UNKNOWN".to_string()));
                fields.push(("holder_source".to_string(), "NOT_DECLARED".to_string()));
                // 持有者可由同快照的 `- locked` 反查，但那是分析层职责；此处只登记
                // 问题，不伪造结论（§10.6「不得仅凭单份快照自动断言」的同源纪律）
                quality = quality.with_issue(ParseIssue::info(
                    td_issue::LOCK_OWNER_UNKNOWN,
                    format!(
                        "线程 `{}` 等待 `<{}>`，持有者需由分析层在同快照内反查（解析器不越界推断）",
                        truncate_text(&block.header.name, 64),
                        monitor.address
                    ),
                ));
            }
        }
        self.event_record(
            kind,
            block.byte_start,
            block.byte_end,
            block.lineno,
            timestamp.cloned(),
            fields,
            quality,
        )
    }

    /// §10.6 Deadlock Evidence：只转述 JVM 的明确声明。
    pub(crate) fn deadlock_records(
        &mut self,
        snapshot: &DumpSnapshot<'_>,
        timestamp: Option<&ParsedTimestamp>,
    ) -> Vec<ParsedRecord> {
        let mut records = Vec::new();
        for section in &snapshot.deadlocks {
            let mut quality = RecordQuality::verified();
            if section.is_inconsistent() {
                quality = quality.with_issue(ParseIssue::warning(
                    td_issue::UNPAIRED_DEADLOCK_SECTION,
                    "JVM 声明了 Java 级死锁，但段落内未能解析出成对的等待/持有条目\
                     （段落可能被截断），证据完整性受限",
                ));
                quality = quality.partial("死锁段落条目不完整");
            }
            let mut fields = vec![
                ("reported_by_jvm".to_string(), section.reported.to_string()),
                (
                    "participants".to_string(),
                    truncate_text(&section.participants.join(","), 512),
                ),
                (
                    "participant_count".to_string(),
                    section.participants.len().to_string(),
                ),
                (
                    "wait_edge_count".to_string(),
                    section.waits.len().to_string(),
                ),
                (
                    "declared_deadlock_count".to_string(),
                    section
                        .declared_count
                        .map_or_else(|| "UNKNOWN".to_string(), |value| value.to_string()),
                ),
                // 单次快照的证据只能支撑「候选」：既没写等待时长，也没写长期阻塞
                // 结论（JPA-09-001 §18 / JPA-07-004 §10.6），并且把这两点作为字段
                // 暴露出去，计成用例断言而不是注释。
                (
                    "assertion_scope".to_string(),
                    "JVM 单次快照声明，不代表长期死锁结论（§10.6）".to_string(),
                ),
                ("candidate_only".to_string(), "true".to_string()),
                ("duration_claimed".to_string(), "false".to_string()),
                ("long_blocking_claim".to_string(), "false".to_string()),
            ];
            let mut holder_declared = 0u64;
            let mut form_counts: std::collections::BTreeMap<&'static str, u64> =
                std::collections::BTreeMap::new();
            for wait in &section.waits {
                *form_counts.entry(wait.form.label()).or_insert(0) += 1;
                if wait.holder.is_some() {
                    holder_declared += 1;
                }
                let holder = wait
                    .holder
                    .as_ref()
                    .map_or_else(|| "UNKNOWN".to_string(), |value| value.label());
                fields.push((
                    format!("waits:{}", wait.waiter),
                    truncate_text(
                        &format!(
                            "{} <{}> (a {}) holder={}",
                            wait.form.label(),
                            wait.lock_address,
                            wait.lock_class.as_deref().unwrap_or("-"),
                            holder
                        ),
                        256,
                    ),
                ));
            }
            fields.push((
                "holder_declared_edges".to_string(),
                holder_declared.to_string(),
            ));
            fields.push((
                "holder_unknown_edges".to_string(),
                (section.waits.len() as u64 - holder_declared).to_string(),
            ));
            for (form, count) in form_counts {
                fields.push((format!("wait_form:{form}"), count.to_string()));
            }
            fields.push(("excerpt".to_string(), section.excerpt.clone()));
            records.push(self.event_record(
                record_type::DEADLOCK_EVIDENCE,
                section.byte_start,
                section.byte_end.max(section.byte_start + 1),
                snapshot.index,
                timestamp.cloned(),
                fields,
                quality,
            ));
            self.tally.deadlocks += 1;
        }
        records
    }

    /// §10.4 第 4 层：相邻两份快照之间的状态转移**候选**。
    ///
    /// 命名为 Candidate 且可信度取 [`jpa_kernel::QualityState::Inferred`] 是有意的：
    /// 两次快照之间的真实状态序列不可观测，只能推断「前值→后值」。把它标成
    /// `VERIFIED` 就是把推断伪装成观测（§14.1 第 8 条）。
    pub(crate) fn transition_records(
        &mut self,
        previous: &DumpSnapshot<'_>,
        current: &DumpSnapshot<'_>,
        timestamp: Option<&ParsedTimestamp>,
    ) -> Vec<ParsedRecord> {
        let mut previous_index: std::collections::HashMap<String, &ThreadBlock<'_>> =
            std::collections::HashMap::new();
        for block in &previous.blocks {
            let identity = ThreadIdentity::from_block(
                &block.header,
                previous.index,
                self.instance_key.as_deref(),
            );
            if let Some(key) = identity.key() {
                previous_index.entry(key).or_insert(block);
            }
        }
        let mut records = Vec::new();
        for block in &current.blocks {
            let identity = ThreadIdentity::from_block(
                &block.header,
                current.index,
                self.instance_key.as_deref(),
            );
            // 名_only 身份不参与跨快照匹配（§10.4 禁令），因此不会产生转移候选
            let Some(key) = identity.key() else { continue };
            let Some(before) = previous_index.get(&key) else {
                continue;
            };
            let from = before.java_state.unwrap_or(ThreadState::Unknown);
            let to = block.java_state.unwrap_or(ThreadState::Unknown);
            if from == to {
                continue;
            }
            let mut quality = RecordQuality {
                state: jpa_kernel::QualityState::Inferred,
                ..RecordQuality::default()
            }
            .with_issue(ParseIssue::info(
                issue_codes::PARTIAL_STACK,
                format!(
                    "状态转移由第 {} 份与第 {} 份快照之间的差值推断，中间过程未被观测，\
                     因此是候选而非结论",
                    previous.index, current.index
                ),
            ));
            quality.completeness_percent = Some(50);
            let fields = vec![
                ("identity_key".to_string(), key),
                ("from_snapshot".to_string(), previous.index.to_string()),
                ("to_snapshot".to_string(), current.index.to_string()),
                ("from_state".to_string(), from.label().to_string()),
                ("to_state".to_string(), to.label().to_string()),
                ("is_candidate".to_string(), "true".to_string()),
            ];
            records.push(self.event_record(
                record_type::THREAD_STATE_TRANSITION,
                block.byte_start,
                block.byte_end,
                block.lineno,
                timestamp.cloned(),
                fields,
                quality,
            ));
            self.tally.transitions += 1;
        }
        records
    }

    /// 未能映射语义的行（§13.3 兜底不丢数据）。
    pub(crate) fn log_record(
        &mut self,
        line: &TextLine<'_>,
        snapshot_index: u64,
        scope: &str,
    ) -> ParsedRecord {
        let reference = self.reference(line.byte_start, line.byte_end, line.lineno);
        let quality = RecordQuality {
            state: jpa_kernel::QualityState::Observed,
            ..RecordQuality::default()
        }
        .with_issue(ParseIssue::warning(
            issue_codes::UNKNOWN_RECORD_TYPE,
            format!(
                "快照 {} 的{scope}内该行不属于任何已知语义位，已按原文保留",
                snapshot_index
            ),
        ));
        ParsedRecord::new(
            self.next_id(),
            reference,
            record_type::LOG_LINE,
            ParsedPayload::Log(LogPayload {
                level: None,
                tags: Vec::new(),
                message: truncate_text(line.text, 512),
            }),
            quality,
        )
    }
}

/// 由时长纳秒构造 `Duration`；无值为 `None`，绝不填 0 冒充「零耗时」。
fn duration_from_nanos(value: Option<i64>) -> Option<Duration> {
    value.map(|nanos| Duration::from_nanos(nanos.max(0)))
}
