//! HPROF 全量普查（POC-04 §7.2 的 11 个解析面 + §7.3 的四维记录）。
//!
//! 语义与 `tests/fixtures/scripts/hprof-census.py` **逐项对齐**（度量名与顺序也一致），
//! 这样双臂对账是逐数字可比的；差异只允许出现在有意为之的地方，并在 POC-04 报告 §10
//! 逐条列出（例：本实现额外支持 §3.6 的 0xFD/0xFE 扩展子记录，census 把它们记为未知）。
//!
//! 三条硬约束（都来自真实缺陷，不是想象）：
//! 1. **流式读取**：一次只持有当前顶层记录的 payload，用完即弃。整文件读进内存的做法在
//!    2.2 GB / 214 万对象的 H4 档上会把峰值 RSS 推到文件大小的同量级；声明长度直接
//!    分配（`Vec::with_capacity(declared)`）更是 §7.4 第 4 项明令禁止的行为。
//! 2. **CLASS_DUMP 可能晚于 INSTANCE_DUMP**（跨 segment 实测存在）⇒ 布局未知的实例先挂账，
//!    扫描结束后二次解释；仍未解出的记 unresolved，**计入对象总数**而不是静默丢弃。
//! 3. **未知 heap 子记录没有长度字段**⇒ 段内无法继续，整段判降级并停在段尾，绝不猜跳。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, Read, Seek, SeekFrom};

use crate::hprof::{
    basic_size, heap_tag, parse_class_dump, prim_sig, read_header, read_record_head, root_tail,
    Cur, Halt, Header, RecordHead, TAG_ALLOC_CONTEXT, TAG_CLOSE_FILE, TAG_CONTROL_SETTINGS,
    TAG_CPU_SAMPLE, TAG_END_THREAD, TAG_GC_ROOT_THREAD_OBJ_DEPRECATED, TAG_HEAP_DUMP,
    TAG_HEAP_DUMP_END, TAG_HEAP_DUMP_SEGMENT, TAG_LOAD_CLASS, TAG_METHOD_TYPE, TAG_OPEN_FILE,
    TAG_STACK_FRAME, TAG_STACK_TRACE, TAG_START_THREAD, TAG_STRING, TAG_THREAD_GC_ROOT_TIME,
    TAG_UNLOAD_CLASS,
};

/// 浅容积压口径：合成真值臂用统一 16 B 头，真实 dump 用 HotSpot 口径
/// （instance 12 / array 16 / class 16）。两套数都出，不混用。
#[derive(Debug, Clone)]
pub struct Opt {
    pub light: bool,
    /// 顶层记录数上限：到点即停（§7.4 第 10 项「解析中断恢复」的注入点）。
    pub abort_after: Option<u64>,
    /// 单条记录 payload 的字节预算。超过即 `Halt::Budget`，**不先分配再失败**。
    pub max_payload: u64,
    pub instance_header: u64,
    pub array_header: u64,
    pub class_header: u64,
}

impl Default for Opt {
    fn default() -> Self {
        Self {
            light: false,
            abort_after: None,
            // 1 GiB：真实 HotSpot 的 HEAP_DUMP_SEGMENT 在 MB 量级，够宽；而畸形件的
            // 「声明 2^31-1 个元素」必须落在这条线外。
            max_payload: 1 << 30,
            instance_header: 12,
            array_header: 16,
            class_header: 16,
        }
    }
}

const KIND_INSTANCE: usize = 0;
const KIND_OBJ_ARRAY: usize = 1;
const KIND_PRIM_ARRAY: usize = 2;
const KIND_CLASS_DUMP: usize = 3;

fn align(n: u64) -> u64 {
    n.div_ceil(8) * 8
}

/// 一次扫描的全部事实。任何降级都在 `notes` 里留痕，不靠返回值掩盖（census 同规）。
#[derive(Debug)]
pub struct Census {
    pub opt: Opt,
    // header
    pub format: String,
    pub idsize: usize,
    pub header_ts: u64,
    pub body_start: u64,
    // 顶层记录
    pub record_count: u64,
    pub record_tags: [u64; 256],
    pub unknown_records: BTreeMap<String, u64>,
    pub malformed_records: u64,
    pub bytes_scanned: u64,
    pub size_bytes: u64,
    // UTF8 / LOAD_CLASS / 栈
    pub strings: HashMap<u64, String>,
    pub load_class_names: HashMap<u64, u64>,
    pub stack_frames: u64,
    pub stack_traces: u64,
    pub alloc_contexts: u64,
    pub threads_started: u64,
    pub threads_ended: u64,
    pub cpu_samples: u64,
    pub control_settings: u64,
    pub open_files: u64,
    pub close_files: u64,
    pub unload_classes: u64,
    // heap 子记录
    pub heap_dump_records: u64,
    pub heap_dump_segments: u64,
    pub heap_dump_ends: u64,
    pub subrecord_counts: [u64; 256],
    pub unknown_subrecords: BTreeMap<String, u64>,
    pub malformed_subrecords: u64,
    // 计数
    pub instance_count: u64,
    pub object_array_count: u64,
    pub primitive_array_count: u64,
    pub class_dump_count: u64,
    pub root_count: u64,
    pub null_roots: u64,
    pub root_by_type: [u64; 256],
    pub root_ids: HashSet<u64>,
    // 边
    pub edges_instance: u64,
    pub edges_object_array: u64,
    pub edges_static: u64,
    pub edges_class_link: u64,
    pub edge_slots_retained: u64,
    // 类维度
    pub class_stats: HashMap<u64, (u64, u64)>,
    pub class_bytes: HashMap<u64, u64>,
    pub array_stats: BTreeMap<String, (u64, u64)>,
    pub prim_array_elems: [u64; 256],
    pub loader_ids: HashSet<u64>,
    pub field_layout: HashMap<u64, Vec<(u64, u8)>>,
    pub super_of: HashMap<u64, u64>,
    pub class_dump_info: u64,
    pub gc_root_info: u64,
    // shallow
    pub shallow_payload: u64,
    pub shallow_hotspot: u64,
    pub shallow_by_kind: [u64; 4],
    // 挂账与可达性
    pub pending: Vec<(u64, u64, Vec<u8>)>,
    pub unresolved_classes: HashSet<u64>,
    pub object_ids: HashSet<u64>,
    pub out_edges: HashMap<u64, Vec<u64>>,
    pub reachable: u64,
    pub unreachable: u64,
    pub dangling_refs: u64,
    pub reachable_ids: HashSet<u64>,
    // 状态
    pub degraded: u64,
    pub notes: Vec<String>,
    pub halt: Option<Halt>,
    pub aborted_at: Option<u64>,
    pub peak_payload: u64,
    pub layout_mismatch: u64,
    // §7.2 的 Constant Pool / Class Loader 两个面要用到的细粒度计数
    pub constant_pool_entries: u64,
    pub static_field_entries: u64,
    pub instance_field_entries: u64,
    pub classes_with_fields: u64,
    pub super_chain: u64,
    /// 同一 object id 重复落记录的数量（§7.4 第 5 项）。非 light 才有意义。
    pub duplicate_ids: u64,
    /// 进度样本（§7.5 第 6 条）：每 4096 条顶层记录采一次 (字节, 记录数, 对象数)。
    pub progress: Vec<(u64, u64, u64)>,
    layout_cache: HashMap<u64, Vec<u8>>,
}

impl Census {
    pub fn new(opt: Opt, size_bytes: u64) -> Self {
        Self {
            opt,
            format: String::new(),
            idsize: 0,
            header_ts: 0,
            body_start: 0,
            record_count: 0,
            record_tags: [0; 256],
            unknown_records: BTreeMap::new(),
            malformed_records: 0,
            bytes_scanned: 0,
            size_bytes,
            strings: HashMap::new(),
            load_class_names: HashMap::new(),
            stack_frames: 0,
            stack_traces: 0,
            alloc_contexts: 0,
            threads_started: 0,
            threads_ended: 0,
            cpu_samples: 0,
            control_settings: 0,
            open_files: 0,
            close_files: 0,
            unload_classes: 0,
            heap_dump_records: 0,
            heap_dump_segments: 0,
            heap_dump_ends: 0,
            subrecord_counts: [0; 256],
            unknown_subrecords: BTreeMap::new(),
            malformed_subrecords: 0,
            instance_count: 0,
            object_array_count: 0,
            primitive_array_count: 0,
            class_dump_count: 0,
            root_count: 0,
            null_roots: 0,
            root_by_type: [0; 256],
            root_ids: HashSet::new(),
            edges_instance: 0,
            edges_object_array: 0,
            edges_static: 0,
            edges_class_link: 0,
            edge_slots_retained: 0,
            class_stats: HashMap::new(),
            class_bytes: HashMap::new(),
            array_stats: BTreeMap::new(),
            prim_array_elems: [0; 256],
            loader_ids: HashSet::new(),
            field_layout: HashMap::new(),
            super_of: HashMap::new(),
            class_dump_info: 0,
            gc_root_info: 0,
            shallow_payload: 0,
            shallow_hotspot: 0,
            shallow_by_kind: [0; 4],
            pending: Vec::new(),
            unresolved_classes: HashSet::new(),
            object_ids: HashSet::new(),
            out_edges: HashMap::new(),
            reachable: 0,
            unreachable: 0,
            dangling_refs: 0,
            reachable_ids: HashSet::new(),
            degraded: 0,
            notes: Vec::new(),
            halt: None,
            aborted_at: None,
            peak_payload: 0,
            layout_mismatch: 0,
            constant_pool_entries: 0,
            static_field_entries: 0,
            instance_field_entries: 0,
            classes_with_fields: 0,
            super_chain: 0,
            duplicate_ids: 0,
            progress: Vec::new(),
            layout_cache: HashMap::new(),
        }
    }

    fn note(&mut self, s: impl Into<String>) {
        if self.notes.len() < 64 {
            self.notes.push(s.into());
        }
    }

    fn bump_unknown(&mut self, key: String) {
        *self.unknown_records.entry(key).or_insert(0) += 1;
    }

    fn bump_unknown_sub(&mut self, key: String) {
        *self.unknown_subrecords.entry(key).or_insert(0) += 1;
    }

    /// 只统计被保留的边槽位，用于「不因超大对象数组导致不可控内存分配」的量化证据。
    fn add_edge(&mut self, src: u64, dst: u64) {
        if self.opt.light {
            return;
        }
        self.out_edges.entry(src).or_default().push(dst);
        self.edge_slots_retained += 1;
    }

    fn add_edges(&mut self, src: u64, dsts: &[u64]) {
        if self.opt.light {
            return;
        }
        self.edge_slots_retained += dsts.len() as u64;
        self.out_edges
            .entry(src)
            .or_default()
            .extend_from_slice(dsts);
    }

    fn note_object(&mut self, oid: u64) {
        if !self.opt.light && !self.object_ids.insert(oid) {
            self.duplicate_ids += 1;
        }
    }

    pub fn object_total(&self) -> u64 {
        self.instance_count
            + self.object_array_count
            + self.primitive_array_count
            + self.class_dump_count
    }

    /// 引用边总数（四个来源同口径，与 census 的 `hprof_reference_edge_count` 一致）。
    pub fn edges_total(&self) -> u64 {
        self.edges_instance + self.edges_object_array + self.edges_static + self.edges_class_link
    }

    // ---------------------------------------------------------------- 主循环

    /// 流式扫描。`resume` 为 Some 时从该字节偏移续跑（沿用调用方已有的 `Census` 状态），
    /// 这是 §7.4 第 10 项「中断后恢复的结果必须与不中断结果逐数字相等」的实现基础。
    pub fn scan<R: Read + Seek>(&mut self, r: &mut R, resume: Option<u64>) -> Result<(), Halt> {
        let mut buf: Vec<u8> = Vec::new();
        // 先走「续跑」臂：`if resume.is_none() {…} else { resume.unwrap() }` 的写法
        // 让 unwrap 与前一个 is_none 判据脱钩（clippy::unnecessary_unwrap），
        // 改成 `if let Some(at)` 后 at 的来源由类型系统保证，不再依赖两处的同步。
        if let Some(at) = resume {
            r.seek(SeekFrom::Start(at)).map_err(|_| Halt::Invalid {
                at,
                what: "seek-resume",
            })?;
            if self.idsize == 0 {
                return Err(Halt::Invalid {
                    at,
                    what: "resume-without-header",
                });
            }
        } else {
            let mut reader = r.by_ref();
            let h: Header = read_header(&mut Peek::new(&mut reader))?;
            self.format = h.format.clone();
            self.idsize = h.identifier_size as usize;
            self.header_ts = h.timestamp_ms;
            self.body_start = h.body_start;
            reader
                .seek(SeekFrom::Start(h.body_start))
                .map_err(|_| Halt::Invalid {
                    at: h.body_start,
                    what: "seek-body",
                })?;
        }
        let mut pos = resume.unwrap_or(self.body_start);
        self.bytes_scanned = pos;

        loop {
            if let Some(limit) = self.opt.abort_after {
                if self.record_count >= limit {
                    self.aborted_at = Some(pos);
                    return Ok(());
                }
            }
            let head = match read_record_head(r, pos) {
                Ok(h) => h,
                Err(Halt::Truncated { at, want, got }) => {
                    if got == 0 && at == pos {
                        // 干净结束：EOF 恰好在记录头边界。
                        return Ok(());
                    }
                    // 凑不满 9 B 的尾巴：census 记「trailing N B 无法组成完整记录头」。
                    self.malformed_records += 1;
                    self.degraded = 1;
                    self.note(format!(
                        "trailing {got} B 无法组成完整记录头 @ {at}（want {want}）"
                    ));
                    return Ok(());
                }
                Err(e) => return Err(e),
            };
            let RecordHead {
                tag,
                length,
                offset,
                ..
            } = head;
            if offset + length as u64 > self.size_bytes {
                self.malformed_records += 1;
                self.degraded = 1;
                self.note(format!(
                    "truncated: 最后一条记录 tag=0x{tag:02X} 声明 {length} B，实际只剩 {} B @ {pos}",
                    self.size_bytes.saturating_sub(offset)
                ));
                self.halt = Some(Halt::Truncated {
                    at: pos,
                    want: length as usize,
                    got: 0,
                });
                return Ok(());
            }
            if length as u64 > self.opt.max_payload {
                // §7.4 第 4 项：按声明长度分配是不可接受的，这里**先比预算再决定要不要分配**。
                self.degraded = 1;
                self.halt = Some(Halt::Budget {
                    at: pos,
                    needed: length as u64,
                    budget: self.opt.max_payload,
                });
                return Err(self.halt.unwrap());
            }
            buf.clear();
            buf.resize(length as usize, 0);
            r.read_exact(&mut buf).map_err(|_| Halt::Truncated {
                at: offset,
                want: length as usize,
                got: 0,
            })?;
            if length as u64 > self.peak_payload {
                self.peak_payload = length as u64;
            }
            pos = offset + length as u64;
            self.bytes_scanned = pos;
            self.record_count += 1;
            self.record_tags[tag as usize] += 1;
            if self.record_count % 4096 == 0 {
                self.progress
                    .push((pos, self.record_count, self.object_total()));
            }
            let body = std::mem::take(&mut buf);
            let res = self.dispatch(tag, &body);
            buf = body;
            match res {
                Err(Halt::Truncated { at, want, got }) => {
                    self.malformed_records += 1;
                    self.degraded = 1;
                    self.bump_unknown(format!("malformed:0x{tag:02X}"));
                    self.note(format!(
                        "tag=0x{tag:02X} payload 不完整: need {want} bytes at {at}, end {at}"
                    ));
                    let _ = got;
                }
                Err(other) => {
                    self.malformed_records += 1;
                    self.degraded = 1;
                    self.halt = Some(other);
                    self.note(format!("tag=0x{tag:02X} 解析中止: {other}"));
                }
                Ok(()) => {}
            }
        }
    }

    fn dispatch(&mut self, tag: u8, body: &[u8]) -> Result<(), Halt> {
        let mut r = Cur::new(body, 0, self.idsize);
        match tag {
            TAG_STRING => {
                let sid = r.id()?;
                let raw = r.take(r.rest())?;
                self.strings
                    .insert(sid, String::from_utf8_lossy(raw).into_owned());
            }
            TAG_LOAD_CLASS => {
                let _serial = r.u4()?;
                let cls = r.id()?;
                let _ts = r.u4()?;
                let name = r.id()?;
                self.load_class_names.insert(cls, name);
            }
            TAG_UNLOAD_CLASS => {
                let _serial = r.u4()?;
                self.unload_classes += 1;
            }
            TAG_STACK_FRAME => {
                for _ in 0..4 {
                    r.id()?;
                }
                r.u4()?;
                r.u4()?;
                self.stack_frames += 1;
            }
            TAG_STACK_TRACE => {
                // u4 serial, u4 thread serial, u4 num_frames, num_frames × id。
                // 与 census.py 同步修正：少读一个 u4 会把 thread serial 当帧数，
                // 在真实 JDK 21 dump 上让 12 条 STACK_TRACE 里的 7 条误判为不完整。
                r.u4()?;
                r.u4()?;
                let frames = r.u4()? as usize;
                r.skip(frames * self.idsize)?;
                self.stack_traces += 1;
            }
            TAG_ALLOC_CONTEXT => self.alloc_contexts += 1,
            TAG_START_THREAD => {
                r.u4()?;
                for _ in 0..4 {
                    r.id()?;
                }
                r.u4()?;
                self.threads_started += 1;
            }
            TAG_END_THREAD => {
                r.u4()?;
                self.threads_ended += 1;
            }
            TAG_HEAP_DUMP => {
                self.heap_dump_records += 1;
                self.parse_heap(&mut r)?;
            }
            TAG_HEAP_DUMP_SEGMENT => {
                self.heap_dump_segments += 1;
                self.parse_heap(&mut r)?;
            }
            TAG_HEAP_DUMP_END => self.heap_dump_ends += 1,
            TAG_CPU_SAMPLE => self.cpu_samples += 1,
            TAG_CONTROL_SETTINGS => self.control_settings += 1,
            TAG_OPEN_FILE => self.open_files += 1,
            TAG_CLOSE_FILE => self.close_files += 1,
            TAG_GC_ROOT_THREAD_OBJ_DEPRECATED => {}
            TAG_METHOD_TYPE | TAG_THREAD_GC_ROOT_TIME => {
                self.bump_unknown(format!("extension:0x{tag:02X}"));
            }
            _ => {
                self.bump_unknown(format!("unknown:0x{tag:02X}"));
                self.degraded = 1;
                self.note(format!(
                    "unknown record tag=0x{tag:02X} length={}",
                    body.len()
                ));
            }
        }
        Ok(())
    }

    // ---------------------------------------------------------------- heap 段

    fn parse_heap(&mut self, r: &mut Cur<'_>) -> Result<(), Halt> {
        while r.rest() > 0 {
            let start = r.off();
            let code = r.u1()?;
            self.subrecord_counts[code as usize] += 1;
            let res = self.heap_dispatch(code, r);
            if let Err(e) = res {
                match e {
                    Halt::Truncated { .. } => {
                        // 段内截断后无法再对齐：整段判不完整（§7.4 第 10 项）。
                        r.pos = r.buf_len();
                        self.malformed_subrecords += 1;
                        self.degraded = 1;
                        self.note(format!("heap 子记录 0x{code:02X} @ {start} 不完整: {e}"));
                    }
                    other => {
                        self.malformed_subrecords += 1;
                        self.degraded = 1;
                        self.note(format!("heap 子记录 0x{code:02X} @ {start} 中止: {other}"));
                        r.pos = r.buf_len();
                    }
                }
                return Ok(());
            }
        }
        Ok(())
    }

    fn heap_dispatch(&mut self, code: u8, r: &mut Cur<'_>) -> Result<(), Halt> {
        if root_tail(code).is_some() {
            return self.read_root(code, r);
        }
        match code {
            heap_tag::CLASS_DUMP => self.class_dump(r),
            heap_tag::INSTANCE_DUMP => self.instance_dump(r),
            heap_tag::OBJECT_ARRAY_DUMP => self.object_array(r),
            heap_tag::PRIMITIVE_ARRAY_DUMP => self.primitive_array(r),
            heap_tag::CLASS_DUMP_INFO => {
                // §3.6：u4 class serial + id class object + id name。census 臂把它记成
                // 未知子记录；本实现按规范解出并保留位置（差异在报告 §10 披露）。
                let _serial = r.u4()?;
                let cls = r.id()?;
                let name = r.id()?;
                self.load_class_names.entry(cls).or_insert(name);
                self.class_dump_info += 1;
                Ok(())
            }
            heap_tag::GC_ROOT_INFO => {
                let obj = r.id()?;
                let _index = r.u4()?;
                let rt = r.u4()?;
                // 尾部宽度按 root type 分派（与 ROOT_TABLE 同一张表的 4 位码版本）。
                let extra = match rt {
                    0x02 => 1 + self.idsize,        // JNI global: 一个 handle id
                    0x03 | 0x04 | 0x08 | 0x8E => 8, // thread local / java frame / monitor: 两个 u4
                    0x05 => 4,                      // native stack: 一个 u4
                    _ => 0,
                };
                r.skip(extra)?;
                if obj != 0 {
                    self.root_ids.insert(obj);
                }
                self.gc_root_info += 1;
                Ok(())
            }
            0x8F => {
                // HPROF_GC_UNREACHABLE（已废弃）：instance dump + u4。计扩展、保留位置。
                self.bump_unknown_sub("obsolete:0x8F".into());
                self.instance_dump(r)?;
                r.u4()?;
                Ok(())
            }
            0x41..=0x43 => {
                self.bump_unknown_sub(format!("extension:0x{code:02X}"));
                self.degraded = 1;
                r.pos = r.buf_len();
                Ok(())
            }
            other => {
                self.bump_unknown_sub(format!("unknown:0x{other:02X}"));
                self.degraded = 1;
                self.note(format!(
                    "unknown heap sub-record 0x{other:02X}（无长度字段，段内无法继续）"
                ));
                r.pos = r.buf_len();
                Ok(())
            }
        }
    }

    fn read_root(&mut self, code: u8, r: &mut Cur<'_>) -> Result<(), Halt> {
        let obj = r.id()?;
        match root_tail(code).unwrap_or("") {
            "I" => {
                r.id()?;
            }
            "4" => {
                r.u4()?;
            }
            "44" => {
                r.u4()?;
                r.u4()?;
            }
            _ => {}
        }
        self.root_count += 1;
        self.root_by_type[code as usize] += 1;
        if obj == 0 {
            // 无效根：计数并留痕，不得当成「0 号对象」建节点（§7.4 负例件 malformed-null-root）。
            self.null_roots += 1;
            self.degraded = 1;
            self.note(format!(
                "GC root 0x{code:02X} 指向 id=0 ⇒ 记为无效根，不建节点"
            ));
        } else {
            self.root_ids.insert(obj);
        }
        Ok(())
    }

    fn class_dump(&mut self, r: &mut Cur<'_>) -> Result<(), Halt> {
        let d = parse_class_dump(r)?;
        self.class_dump_count += 1;
        self.note_object(d.obj_id);
        let hdr = align(self.opt.class_header);
        self.shallow_hotspot += hdr;
        self.shallow_by_kind[KIND_CLASS_DUMP] += hdr;
        if d.loader_id != 0 {
            self.loader_ids.insert(d.loader_id);
        }
        self.class_stats
            .entry(d.obj_id)
            .or_insert((0, d.instance_size))
            .1 = d.instance_size;
        self.super_of.insert(d.obj_id, d.super_id);
        if d.super_id != 0 {
            self.super_chain += 1;
        }
        self.constant_pool_entries += d.constant_pool.len() as u64;
        self.static_field_entries += d.statics.len() as u64;
        if !d.fields.is_empty() {
            self.classes_with_fields += 1;
        }
        self.instance_field_entries += d.fields.len() as u64;
        let mut link = 0u64;
        for target in [d.super_id, d.loader_id, d.signers_id, d.protdom_id] {
            if target != 0 {
                link += 1;
                self.add_edge(d.obj_id, target);
            }
        }
        self.edges_class_link += link;
        for (nid, ty, v) in &d.statics {
            let _ = nid;
            if *ty == 2 && *v != 0 {
                self.edges_static += 1;
                self.add_edge(d.obj_id, *v);
            }
        }
        self.field_layout.insert(d.obj_id, d.fields.clone());
        Ok(())
    }

    fn instance_dump(&mut self, r: &mut Cur<'_>) -> Result<(), Halt> {
        let obj = r.id()?;
        r.u4()?;
        let cls = r.id()?;
        let nbytes = r.u4()? as usize;
        let payload = r.take(nbytes)?.to_vec();
        self.instance_count += 1;
        self.note_object(obj);
        self.class_stats.entry(cls).or_insert((0, 0)).0 += 1;
        self.shallow_payload += nbytes as u64;
        let bytes = align(self.opt.instance_header + nbytes as u64);
        self.shallow_hotspot += bytes;
        self.shallow_by_kind[KIND_INSTANCE] += bytes;
        match self.layout_for(cls) {
            Some(layout) => {
                let _ = self.apply_layout(obj, &layout, &payload);
            }
            None => self.pending.push((obj, cls, payload)),
        }
        Ok(())
    }

    fn apply_layout(&mut self, obj: u64, layout: &[u8], payload: &[u8]) -> u64 {
        let mut fr = Cur::new(payload, 0, self.idsize);
        let mut count = 0u64;
        for t in layout {
            let val = if *t == 2 {
                match fr.id() {
                    Ok(v) => v,
                    Err(_) => break,
                }
            } else {
                match basic_size(*t) {
                    Some(n) => match fr.skip(n) {
                        Ok(()) => 0,
                        Err(_) => break,
                    },
                    None => break,
                }
            };
            if *t == 2 && val != 0 {
                count += 1;
                self.add_edge(obj, val);
            }
        }
        if fr.rest() > 0 {
            // 字段表比 payload 短 ⇒ 尾部有未声明字节。只计计数器（不逐对象刷 note），
            // 否则 64 条 note 上限会被这一个口径问题占满、掉下真正的降级证据。
            self.layout_mismatch += 1;
        }
        self.edges_instance += count;
        count
    }

    fn object_array(&mut self, r: &mut Cur<'_>) -> Result<(), Halt> {
        let obj = r.id()?;
        r.u4()?;
        let elems = r.u4()? as usize;
        let elem_cls = r.id()?;
        // **先比声明长度与段内剩余，再决定读不读**：少了这一句，`elems = 2^31-1` 的
        // 声明会先让循环跳二十多亿次（或先分配同样量级的 Vec）——§7.4 第 4 项的实质就是它。
        if elems as u64 * self.idsize as u64 > r.rest() as u64 {
            return Err(Halt::Budget {
                at: r.off(),
                needed: elems as u64 * self.idsize as u64,
                budget: r.rest() as u64,
            });
        }
        let mut ids = Vec::with_capacity(elems.min(1 << 16));
        for _ in 0..elems {
            let v = r.id()?;
            if v != 0 {
                ids.push(v);
            }
        }
        self.object_array_count += 1;
        self.note_object(obj);
        self.class_stats.entry(elem_cls).or_insert((0, 0)).0 += 1;
        let payload = (elems * self.idsize) as u64;
        self.shallow_payload += payload;
        let bytes = align(self.opt.array_header + payload);
        self.shallow_hotspot += bytes;
        self.shallow_by_kind[KIND_OBJ_ARRAY] += bytes;
        *self.class_bytes.entry(elem_cls).or_insert(0) += bytes;
        self.add_edges(obj, &ids);
        self.edges_object_array += ids.len() as u64;
        Ok(())
    }

    fn primitive_array(&mut self, r: &mut Cur<'_>) -> Result<(), Halt> {
        let obj = r.id()?;
        r.u4()?;
        let elems = r.u4()? as usize;
        let t = r.u1()?;
        let esize = match basic_size(t) {
            Some(n) if n > 0 => n,
            _ => {
                self.bump_unknown_sub(format!("bad-element-type:0x{t:02X}"));
                return Err(Halt::Invalid {
                    at: r.off(),
                    what: "bad-primitive-element-type",
                });
            }
        };
        // 关键：先按声明字节数对账段内剩余，不足则受控失败；**绝不按 elems 预分配**。
        let payload = elems as u64 * esize as u64;
        if payload > r.rest() as u64 {
            return Err(Halt::Budget {
                at: r.off(),
                needed: payload,
                budget: r.rest() as u64,
            });
        }
        r.skip(payload as usize)?;
        self.primitive_array_count += 1;
        self.note_object(obj);
        self.shallow_payload += payload;
        let bytes = align(self.opt.array_header + payload);
        self.shallow_hotspot += bytes;
        self.shallow_by_kind[KIND_PRIM_ARRAY] += bytes;
        self.prim_array_elems[t as usize] += 1;
        let aname = format!("[{}", prim_sig(t));
        let row = self.array_stats.entry(aname.clone()).or_insert((0, 0));
        row.0 += 1;
        row.1 += bytes;
        Ok(())
    }

    /// 带缓存的布局展开：真实 dump 上同一类有几万个实例，逐实例走父类链会把
    /// 解析时间拉到不可接受（214 万对象的 H4 档实测）。
    pub fn layout_for(&mut self, cls: u64) -> Option<Vec<u8>> {
        if let Some(hit) = self.layout_cache.get(&cls) {
            return Some(hit.clone());
        }
        let chain = self.flatten_layout_uncached(cls)?;
        self.layout_cache.insert(cls, chain.clone());
        Some(chain)
    }

    fn flatten_layout_uncached(&self, cls: u64) -> Option<Vec<u8>> {
        if !self.field_layout.contains_key(&cls) {
            return None;
        }
        let mut chain = Vec::new();
        let mut seen: HashSet<u64> = HashSet::new();
        let mut cur = cls;
        while cur != 0 && seen.insert(cur) {
            // 缺布局 = 该条继承链断裂，整个 chain 不可信 → 交 None（`?` 语义）
            chain.extend(self.field_layout.get(&cur)?.iter().map(|(_, t)| *t));
            cur = self.super_of.get(&cur).copied().unwrap_or(0);
        }
        Some(chain)
    }

    /// 二次解释布局未知的实例；仍未知的记 unresolved（对象仍计入总数）。
    pub fn resolve_pending(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let items = std::mem::take(&mut self.pending);
        let mut still = 0u64;
        for (obj, cls, payload) in items {
            match self.layout_for(cls) {
                Some(layout) => {
                    let _ = self.apply_layout(obj, &layout, &payload);
                }
                None => {
                    still += 1;
                    self.unresolved_classes.insert(cls);
                }
            }
        }
        if still > 0 {
            self.degraded = 1;
            self.note(format!(
                "{still} 个实例的类没有 CLASS_DUMP ⇒ 引用边无法提取；对象仍计入总数（不静默丢弃）"
            ));
        }
    }

    /// DFS 可达闭包。非 light 档才算，light 档**不输出**可达性三维而不是输出 0。
    pub fn reachability(&mut self) {
        if self.opt.light {
            self.note("light-mode: reachability not measured");
            return;
        }
        let mut seen: HashSet<u64> = HashSet::new();
        let mut stack: Vec<u64> = Vec::new();
        for oid in self.root_ids.clone() {
            if seen.insert(oid) {
                stack.push(oid);
            }
        }
        while let Some(cur) = stack.pop() {
            if let Some(out) = self.out_edges.get(&cur) {
                for &nxt in out {
                    if seen.insert(nxt) {
                        stack.push(nxt);
                    }
                }
            }
        }
        self.dangling_refs = seen
            .iter()
            .filter(|id| !self.object_ids.contains(*id))
            .count() as u64;
        self.reachable_ids = seen
            .iter()
            .copied()
            .filter(|id| self.object_ids.contains(id))
            .collect();
        self.reachable = self.reachable_ids.len() as u64;
        self.unreachable = self.object_total().saturating_sub(self.reachable);
    }

    pub fn finish(&mut self) {
        self.resolve_pending();
        self.reachability();
    }

    // ---------------------------------------------------------------- 输出

    /// 度量表：名字与顺序与 census.py 的 `metrics()` 一致，便于逐行 diff。
    pub fn metrics(&self) -> Vec<(&'static str, u64)> {
        let mut m: Vec<(&'static str, u64)> = Vec::new();
        m.push((
            "hprof_format_identifier_ok",
            if self.format.starts_with("JAVA PROFILE") {
                1
            } else {
                0
            },
        ));
        m.push(("hprof_identifier_size", self.idsize as u64));
        m.push(("hprof_record_count", self.record_count));
        m.push((
            "hprof_utf8_record_count",
            self.record_tags[TAG_STRING as usize],
        ));
        m.push((
            "hprof_load_class_count",
            self.record_tags[TAG_LOAD_CLASS as usize],
        ));
        m.push(("hprof_stack_frame_count", self.stack_frames));
        m.push(("hprof_stack_trace_count", self.stack_traces));
        m.push(("hprof_start_thread_count", self.threads_started));
        m.push(("hprof_end_thread_count", self.threads_ended));
        if !self.opt.light {
            m.push(("hprof_dangling_reference_count", self.dangling_refs));
        }
        m.push(("hprof_heap_dump_count", self.heap_dump_records));
        m.push(("hprof_heap_dump_segment_count", self.heap_dump_segments));
        m.push(("hprof_heap_dump_end_count", self.heap_dump_ends));
        m.push((
            "hprof_unknown_record_count",
            self.unknown_records.values().sum(),
        ));
        m.push(("hprof_malformed_record_count", self.malformed_records));
        m.push(("hprof_malformed_subrecord_count", self.malformed_subrecords));
        // 与 census.py 同步：未知 heap 子记录单独成项，不与「子记录截断」混为一个数。
        m.push((
            "hprof_unknown_subrecord_count",
            self.unknown_subrecords.values().sum(),
        ));
        m.push(("hprof_object_count", self.object_total()));
        m.push(("hprof_instance_dump_count", self.instance_count));
        m.push(("hprof_object_array_dump_count", self.object_array_count));
        m.push((
            "hprof_primitive_array_dump_count",
            self.primitive_array_count,
        ));
        m.push(("hprof_class_dump_count", self.class_dump_count));
        m.push(("hprof_class_loader_count", self.loader_ids.len() as u64));
        m.push(("hprof_root_count", self.root_count));
        for (code, name, _) in crate::hprof::ROOT_TABLE {
            m.push((root_metric_name(name), self.root_by_type[*code as usize]));
        }
        m.push((
            "hprof_reference_edge_count",
            self.edges_instance
                + self.edges_object_array
                + self.edges_static
                + self.edges_class_link,
        ));
        m.push(("hprof_edge_instance_field_count", self.edges_instance));
        m.push(("hprof_edge_object_array_count", self.edges_object_array));
        m.push(("hprof_edge_static_field_count", self.edges_static));
        m.push(("hprof_edge_class_link_count", self.edges_class_link));
        if !self.opt.light {
            m.push(("hprof_reachable_object_count", self.reachable));
            m.push(("hprof_unreachable_object_count", self.unreachable));
        }
        m.push(("hprof_unique_class_count", self.field_layout.len() as u64));
        m.push(("hprof_shallow_bytes_payload", self.shallow_payload));
        m.push(("hprof_shallow_bytes_hotspot", self.shallow_hotspot));
        m.push((
            "hprof_shallow_bytes_hotspot_instance",
            self.shallow_by_kind[KIND_INSTANCE],
        ));
        m.push((
            "hprof_shallow_bytes_hotspot_object_array",
            self.shallow_by_kind[KIND_OBJ_ARRAY],
        ));
        m.push((
            "hprof_shallow_bytes_hotspot_primitive_array",
            self.shallow_by_kind[KIND_PRIM_ARRAY],
        ));
        m.push((
            "hprof_shallow_bytes_hotspot_class_dump",
            self.shallow_by_kind[KIND_CLASS_DUMP],
        ));
        m.push(("hprof_degraded", self.degraded));
        m.push(("hprof_size_bytes", self.size_bytes));
        m.push(("record_count", self.object_total()));
        m
    }

    /// 类名解析（§7.2 的 Class Loader 信息面要用）：LOAD_CLASS→UTF8 两级查，缺任一级
    /// 降级为 id 显示并留痕，绝不编一个名字。
    pub fn class_name(&self, cls: u64) -> String {
        match self.load_class_names.get(&cls) {
            None => format!("0x{cls:X}(no-load-class)"),
            Some(name_id) => match self.strings.get(name_id) {
                Some(s) => s.clone(),
                None => format!("0x{cls:X}(no-utf8)"),
            },
        }
    }

    /// 直方图行（实例数降序、同数按类名升序 —— 与 census 同排序键）。
    pub fn histogram(&self, top: usize) -> Vec<(String, u64, u64)> {
        let mut rows: Vec<(String, u64, u64)> = Vec::new();
        for (cls, (count, inst_size)) in &self.class_stats {
            if *count == 0 {
                continue;
            }
            let bytes = match self.class_bytes.get(cls) {
                Some(b) if *b > 0 => *b,
                _ => count * align(self.opt.instance_header + *inst_size),
            };
            rows.push((self.class_name(*cls), *count, bytes));
        }
        for (aname, (count, bytes)) in &self.array_stats {
            rows.push((aname.clone(), *count, *bytes));
        }
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        if top > 0 {
            rows.truncate(top);
        }
        rows
    }

    /// light 档之外的内存驻留量级估计（§7.5 第 6 条「具备内存预算信息」）。
    pub fn retained_bytes_est(&self) -> u64 {
        let objs = self.object_ids.len() as u64;
        let edges = self.edge_slots_retained;
        let roots = self.root_ids.len() as u64;
        let classes = self
            .field_layout
            .values()
            .map(|v| v.len() as u64 * 16)
            .sum::<u64>();
        objs * 48 + edges * 8 + roots * 48 + classes + self.strings.len() as u64 * 96
    }
}

/// census 的度量名是 `hprof_root_<name>_count`；ROOT_TABLE 里 `thread_object` /
/// `reference_cleanup` 与 census 的拼写必须逐字一致，否则第 ①/③ 臂对照全线误判。
fn root_metric_name(name: &str) -> &'static str {
    match name {
        "unknown" => "hprof_root_unknown_count",
        "jni_global" => "hprof_root_jni_global_count",
        "jni_local" => "hprof_root_jni_local_count",
        "java_frame" => "hprof_root_java_frame_count",
        "native_stack" => "hprof_root_native_stack_count",
        "sticky_class" => "hprof_root_sticky_class_count",
        "thread_block" => "hprof_root_thread_block_count",
        "monitor_used" => "hprof_root_monitor_used_count",
        "thread_object" => "hprof_root_thread_object_count",
        "interned_string" => "hprof_root_interned_string_count",
        "finalizing" => "hprof_root_finalizing_count",
        "debugger" => "hprof_root_debugger_count",
        "reference_cleanup" => "hprof_root_reference_cleanup_count",
        "vm_internal" => "hprof_root_vm_internal_count",
        "jni_monitor" => "hprof_root_jni_monitor_count",
        _ => "hprof_root_unmodeled_count",
    }
}

/// `read_header` 需要一个能逐字节读的游标：`&[u8]` 的 `read` 一次只给 1 字节，
/// 直接用它即可，但 `io::BufReader` 会吃掉后续 seek 的位置，所以这里包一层。
struct Peek<'a, R> {
    inner: &'a mut R,
}

impl<'a, R> Peek<'a, R> {
    fn new(inner: &'a mut R) -> Self {
        Self { inner }
    }
}

impl<R: Read> Read for Peek<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl<R: Seek> Seek for Peek<'_, R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}
