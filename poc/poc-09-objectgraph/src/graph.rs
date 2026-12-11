//! §12.3 第 1–2 项：对象节点构建 + 引用边构建。
//!
//! 结构口径按 P5 裁定 §4：**分析层不得持有 domain 对象全量**，图必须是紧凑索引
//! 结构 —— 节点用 `u32` 索引（对象 id 单独一张 `Vec<u64>`），边用 CSR
//! （`off: Vec<u64>` + `to: Vec<u32>`），每节点一个 `shallow: Vec<u32>`。
//! 千万级对象图上这套布局的每节点固定成本是 4+4+1+4 ≈ 13 B、每边 4 B，
//! 用 `Vec<(u64,u64)>` 的朴素写法则是 16 B/节点 + 16 B/边（差 4 倍，直接决定
//! 16 GiB 能不能装下 H2/H3）。真实数字由 `resource.rs` 实测，不靠推算。
//!
//! 两遍扫描（pass1 学类布局、pass2 建图）：HPROF 允许 INSTANCE_DUMP 出现在其
//! CLASS_DUMP 之前，单遍建图会让字段布局未知的实例**永远没有出边**——POC-04 的
//! census 用 pending 挂账解决，这里用重扫解决，两条路都要在报告里写明并给出
//! 逐数字一致性证据（同一份 dump 两遍读出的对象/边数必须与 census 臂相等）。
//!
//! 子记录**分帧逻辑只有一份**（`scan_heap`）：pass1 与 pass2 通过 `HeapSink`
//! 分别实现「只学布局」和「建节点建边」。若在两处各写一遍跳字节代码，一处修了
//! 宽度另一处没修，症状是两臂节点数悄悄不同 —— 这是 POC-04 发现⑤（STACK_TRACE
//! 少读一个 u4、两臂同错所以对照零差异）的同类风险，从结构上堵掉。

use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use poc_04_hprof::hprof::{
    basic_size, heap_tag, parse_class_dump, read_header, read_record_head, root_tail, ClassDump,
    Cur, HResult, Halt, TAG_HEAP_DUMP, TAG_HEAP_DUMP_SEGMENT, TAG_LOAD_CLASS, TAG_STRING,
};

pub const SUPER: u32 = 0;
pub const NO_CLASS: u32 = u32::MAX;

pub const KIND_SUPER: u8 = 0;
pub const KIND_CLASS: u8 = 1;
pub const KIND_INSTANCE: u8 = 2;
pub const KIND_OBJ_ARRAY: u8 = 3;
pub const KIND_PRIM_ARRAY: u8 = 4;

/// 8 字节对齐。与 census 的 `align()`、参考实现的 `align8()` 同式（三臂共用口径，
/// 差一个对齐就是 shallow 总量对不上，而那不是算法差）。
pub fn align8(n: u64) -> u64 {
    n.div_ceil(8) * 8
}

/// Shallow Size 的头部口径（JPA-04-004 §4.1 / JPA-03-007 §4）。真实 dump 用
/// HotSpot 口径 12/16；合成件的生成器按「含长度域的统一 16 B 头」构造，必须可切换，
/// 否则第 ① 臂的逐节点 Retained 期望值会对不上（口径差不是算法错）。
#[derive(Debug, Clone, Copy)]
pub struct Headers {
    pub instance: u64,
    pub array: u64,
    pub class: u64,
}

impl Default for Headers {
    fn default() -> Self {
        Self {
            instance: 12,
            array: 16,
            class: 12,
        }
    }
}

impl Headers {
    /// 合成件口径：三类头都是 16（生成器的 `FIXED_HEADER_BYTES`）。
    pub fn synthetic() -> Self {
        Self {
            instance: 16,
            array: 16,
            class: 16,
        }
    }
}

/// 引用强度策略（裁定 §5 / JPA-04-004 §5.3）：**必须显式传入**，不得藏在默认值里。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// 全部边按强引用：支配树的基线口径。
    Strong,
    /// `java/lang/ref/*` 实例的第一条出边按可弱化对待，只作为**证据集**输出，
    /// 不改变可达性与支配结果（快照不证语义，改语义要 GC 日志配合）。
    WeakIn,
}

#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct Stats {
    pub records: u64,
    pub segments: u64,
    pub root_records: u64,
    pub null_roots: u64,
    pub unresolved_layout_instances: u64,
    pub dangling_edges: u64,
    pub dangling_roots: u64,
    pub self_edges: u64,
    pub duplicate_objects: u64,
    pub malformed: u64,
    pub unknown_subrecords: u64,
    pub class_dumps: u64,
    pub instances: u64,
    pub obj_arrays: u64,
    pub prim_arrays: u64,
    pub weak_ref_instances: u64,
    pub weak_first_edges: u64,
    pub class_link_edges: u64,
    pub static_edges: u64,
    pub instance_edges: u64,
    pub array_edges: u64,
    pub layout_mismatch: u64,
    pub degraded: u64,
    pub bytes_scanned: u64,
}

pub struct Graph {
    pub idsize: usize,
    pub headers: Headers,
    pub ids: Vec<u64>,
    pub shallow: Vec<u32>,
    pub kind: Vec<u8>,
    pub class_of: Vec<u32>,
    /// class 节点索引 → 类名（JVM 内部类名写法 `a/b/C`）。
    pub names: HashMap<u32, String>,
    pub off: Vec<u64>,
    pub to: Vec<u32>,
    pub roots: Vec<u32>,
    /// 根对象索引 → root 类型名（与 census 的 `hprof_root_<name>_count` 同一词表）。
    pub root_type: HashMap<u32, &'static str>,
    pub stats: Stats,
    pub notes: Vec<String>,
    id_index: HashMap<u64, u32>,
}

impl Graph {
    fn new(idsize: usize, headers: Headers) -> Self {
        Self {
            idsize,
            headers,
            ids: vec![0],
            shallow: vec![0],
            kind: vec![KIND_SUPER],
            class_of: vec![NO_CLASS],
            names: HashMap::new(),
            off: Vec::new(),
            to: Vec::new(),
            roots: Vec::new(),
            root_type: HashMap::new(),
            stats: Stats::default(),
            notes: Vec::new(),
            id_index: HashMap::new(),
        }
    }

    fn note(&mut self, s: String) {
        // note 上限 64 条：真实 dump 的降级证据可以是几百万条，全存会吃掉内存预算。
        if self.notes.len() < 64 {
            self.notes.push(s);
        }
    }

    /// 建节点。返回 (索引, 是否新建)。重复 id 复用原节点并计数 —— **不静默丢弃**
    /// （§12.5 第 5 条），也不产生第二个节点（否则对象数会大于唯一 id 数）。
    fn node(&mut self, id: u64, kind: u8, class_of: u32, shallow: u64) -> (u32, bool) {
        if let Some(&ix) = self.id_index.get(&id) {
            self.stats.duplicate_objects += 1;
            // 复用原节点：shallow 取较大值（重复 CLASS_DUMP 的两次声明理论上等值，
            // 不等值时宁可高估也不能让支配树出现 0 字节节点）。
            let i = ix as usize;
            if shallow > u64::from(self.shallow[i]) {
                self.shallow[i] = shallow as u32;
            }
            return (ix, false);
        }
        let ix = self.ids.len() as u32;
        self.ids.push(id);
        self.shallow.push(shallow as u32);
        self.kind.push(kind);
        self.class_of.push(class_of);
        self.id_index.insert(id, ix);
        (ix, true)
    }

    pub fn node_count(&self) -> usize {
        self.ids.len()
    }

    /// 对象数（不含超级根）——与 census 的 `hprof_object_count` 同口径。
    pub fn object_count(&self) -> usize {
        self.ids.len().saturating_sub(1)
    }

    pub fn edge_count(&self) -> usize {
        self.to.len()
    }

    pub fn index_of(&self, id: u64) -> Option<u32> {
        self.id_index.get(&id).copied()
    }

    pub fn id_of(&self, idx: u32) -> u64 {
        self.ids[idx as usize]
    }

    pub fn out(&self, idx: u32) -> &[u32] {
        let a = self.off[idx as usize] as usize;
        let b = self.off[idx as usize + 1] as usize;
        &self.to[a..b]
    }

    pub fn is_class(&self, idx: u32) -> bool {
        self.kind[idx as usize] == KIND_CLASS
    }

    pub fn total_shallow(&self) -> u64 {
        self.shallow.iter().map(|&s| u64::from(s)).sum()
    }

    pub fn shallow_of(&self, id: u64) -> Option<u64> {
        self.index_of(id)
            .map(|ix| u64::from(self.shallow[ix as usize]))
    }

    pub fn name_of(&self, idx: u32) -> Option<&str> {
        self.names.get(&idx).map(|s| s.as_str())
    }

    /// 入边表（支配树与最近根路径都要用）。返回 CSR 形式的反向图。
    pub fn transpose(&self) -> (Vec<u64>, Vec<u32>) {
        let n = self.ids.len();
        let mut indeg = vec![0u32; n];
        for &d in &self.to {
            indeg[d as usize] += 1;
        }
        let mut off = vec![0u64; n + 1];
        for i in 0..n {
            off[i + 1] = off[i] + u64::from(indeg[i]);
        }
        let mut to = vec![0u32; self.to.len()];
        let mut cursor = off.clone();
        for s in 0..n {
            let a = self.off[s] as usize;
            let b = self.off[s + 1] as usize;
            for &d in &self.to[a..b] {
                let at = cursor[d as usize] as usize;
                to[at] = s as u32;
                cursor[d as usize] += 1;
            }
        }
        (off, to)
    }
}

#[derive(Debug)]
pub enum BuildError {
    Halt(Halt),
    Io(String),
    /// 超过节点/边预算：**拒绝**而不是继续吃内存（POC-08 A3 的三态之一）。
    Budget {
        what: &'static str,
        have: usize,
        limit: usize,
    },
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BuildError::Halt(h) => write!(f, "解析中止 {h:?}"),
            BuildError::Io(s) => write!(f, "{s}"),
            BuildError::Budget { what, have, limit } => {
                write!(
                    f,
                    "{what} 预算超限：已用 {have} / 上限 {limit}（拒绝，不猜）"
                )
            }
        }
    }
}

impl From<Halt> for BuildError {
    fn from(h: Halt) -> Self {
        BuildError::Halt(h)
    }
}

/// 超预算处置（POC-08 A3 的先例，三态中的两态在 PoC 里可复现）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnBudget {
    /// 直接拒绝：返回 `BuildError::Budget`，不产出半成品结论。
    Reject,
    /// 降级部分交付：停掉超限的那一类，保留已建节点并在 `notes` 里留痕，调用方
    /// 必须把它当 DEGRADED 而不是 PASS。磁盘**溢写**本轮未实现，报告里记
    /// `NOT_REACHED`，不拿这一态冒充溢写。
    Degrade,
}

#[derive(Debug, Clone, Copy)]
pub struct BuildOpts {
    pub headers: Headers,
    pub policy: Policy,
    /// 节点/边预算（0 = 不限）。资源专项靠它复现「超预算拒绝」这一态。
    pub max_nodes: usize,
    pub max_edges: usize,
    pub on_budget: OnBudget,
}

impl Default for BuildOpts {
    fn default() -> Self {
        Self {
            headers: Headers::default(),
            policy: Policy::Strong,
            max_nodes: 0,
            max_edges: 0,
            on_budget: OnBudget::Reject,
        }
    }
}

/// pass1 的产物：类布局、父类链、类名、UTF8 表。
#[derive(Debug, Default)]
struct Layouts {
    fields: HashMap<u64, Vec<u8>>,
    super_of: HashMap<u64, u64>,
    name_of_class: HashMap<u64, u64>,
    strings: HashMap<u64, String>,
    class_ids: BTreeSet<u64>,
}

impl Layouts {
    /// 父类链展平成「字段类型码序列」。与 census 的 `flatten_layout_uncached` 同规：
    /// **父类无 CLASS_DUMP 则整体判未知**（返回 None）——写成「跳过后继续」会给出
    /// 一个前缀布局，实例的引用边被截断，症状是 retained 偏小而数字仍然自洽。
    fn flatten(&self, cls: u64) -> Option<Vec<u8>> {
        if !self.fields.contains_key(&cls) {
            return None;
        }
        let mut chain = Vec::new();
        let mut seen: BTreeSet<u64> = BTreeSet::new();
        let mut cur = cls;
        while cur != 0 && seen.insert(cur) {
            {
                let f = self.fields.get(&cur)?;
                chain.extend(f.iter().copied())
            }
            cur = self.super_of.get(&cur).copied().unwrap_or(0);
        }
        Some(chain)
    }

    fn class_name(&self, cls: u64) -> Option<String> {
        let nid = self.name_of_class.get(&cls).copied()?;
        self.strings.get(&nid).cloned()
    }
}

/// heap 子记录的消费口。两遍扫描各自实现，分帧代码共用 `scan_heap`。
trait HeapSink {
    fn stats(&mut self) -> &mut Stats;
    fn note(&mut self, s: String);
    fn root(&mut self, code: u8, obj: u64);
    fn class(&mut self, d: &ClassDump) -> bool;
    fn instance(&mut self, obj: u64, cls: u64, payload: &[u8]) -> bool;
    fn obj_array(&mut self, obj: u64, elem_cls: u64, ids: &[u8]) -> bool;
    fn prim_array(&mut self, obj: u64, ty: u8, elems: u64) -> bool;
    fn class_dump_info(&mut self, cls: u64, name_id: u64);
    fn unknown(&mut self, code: u8);
}

/// 段内遍历。返回 false 表示段被截断/无法分帧（调用方计入 malformed）。
fn scan_heap<S: HeapSink + ?Sized>(sub: &[u8], base: u64, idsize: usize, sink: &mut S) {
    let mut r = Cur::new(sub, base, idsize);
    while r.rest() > 0 {
        let at = r.off();
        let Ok(code) = r.u1() else {
            sink.stats().malformed += 1;
            sink.note(format!("heap 段尾不足 1 字节 @ {at}"));
            return;
        };
        if let Some(tail) = root_tail(code) {
            match read_root_id(&mut r, tail) {
                Ok(obj) => sink.root(code, obj),
                Err(e) => {
                    let st = sink.stats();
                    st.malformed += 1;
                    sink.note(format!("GC root 0x{code:02X} @ {at} 不完整: {e}"));
                    return;
                }
            }
            continue;
        }
        let ok = match code {
            heap_tag::CLASS_DUMP => match parse_class_dump(&mut r) {
                Ok(d) => sink.class(&d),
                Err(e) => {
                    let st = sink.stats();
                    st.malformed += 1;
                    sink.note(format!("CLASS_DUMP @ {at} 解析失败: {e}"));
                    return;
                }
            },
            heap_tag::INSTANCE_DUMP => match read_instance(&mut r) {
                Ok((obj, cls, payload)) => sink.instance(obj, cls, payload),
                Err(e) => {
                    let st = sink.stats();
                    st.malformed += 1;
                    sink.note(format!("INSTANCE_DUMP @ {at} 不完整: {e}"));
                    return;
                }
            },
            heap_tag::OBJECT_ARRAY_DUMP => match read_obj_array(&mut r, idsize) {
                Ok((obj, elem_cls, ids)) => sink.obj_array(obj, elem_cls, ids),
                Err(e) => {
                    let st = sink.stats();
                    st.malformed += 1;
                    sink.note(format!("OBJECT_ARRAY_DUMP @ {at} 超声明长度: {e}"));
                    return;
                }
            },
            heap_tag::PRIMITIVE_ARRAY_DUMP => match read_prim_array(&mut r) {
                Ok((obj, ty, elems)) => sink.prim_array(obj, ty, elems),
                Err(e) => {
                    let st = sink.stats();
                    st.malformed += 1;
                    sink.note(format!("PRIMITIVE_ARRAY_DUMP @ {at} 超声明长度: {e}"));
                    return;
                }
            },
            heap_tag::CLASS_DUMP_INFO => match read_class_dump_info(&mut r) {
                Ok((cls, name)) => {
                    sink.class_dump_info(cls, name);
                    true
                }
                Err(_) => {
                    sink.stats().malformed += 1;
                    return;
                }
            },
            heap_tag::GC_ROOT_INFO => match read_gc_root_info(&mut r, idsize) {
                Ok(obj) => {
                    sink.root(0xFD, obj);
                    true
                }
                Err(_) => {
                    sink.stats().malformed += 1;
                    return;
                }
            },
            other => {
                // 无长度字段的未知子记录：段内剩余无法再对齐（POC-04 同规）。
                let st = sink.stats();
                st.unknown_subrecords += 1;
                st.malformed += 1;
                sink.unknown(other);
                sink.note(format!(
                    "unknown heap 子记录 0x{other:02X} @ {at} ⇒ 段内剩余丢弃"
                ));
                return;
            }
        };
        if !ok {
            return;
        }
    }
}

fn read_root_id(r: &mut Cur<'_>, tail: &str) -> HResult<u64> {
    let obj = r.id()?;
    match tail {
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
    Ok(obj)
}

fn read_instance<'a>(r: &mut Cur<'a>) -> HResult<(u64, u64, &'a [u8])> {
    let obj = r.id()?;
    r.u4()?;
    let cls = r.id()?;
    let n = r.u4()? as usize;
    let payload = r.take(n)?;
    Ok((obj, cls, payload))
}

fn read_obj_array<'a>(r: &mut Cur<'a>, idsize: usize) -> HResult<(u64, u64, &'a [u8])> {
    let obj = r.id()?;
    r.u4()?;
    let elems = r.u4()? as usize;
    let elem_cls = r.id()?;
    // **先比声明字节数与段内剩余再决定读不读**：少了这句，`elems = 2^31-1` 的声明
    // 会先分配同样量级的 Vec（POC-04 §7.4 第 4 项的实质）。
    let need = elems as u64 * idsize as u64;
    if need > r.rest() as u64 {
        return Err(Halt::Budget {
            at: r.off(),
            needed: need,
            budget: r.rest() as u64,
        });
    }
    let ids = r.take(need as usize)?;
    Ok((obj, elem_cls, ids))
}

fn read_prim_array(r: &mut Cur<'_>) -> HResult<(u64, u8, u64)> {
    let obj = r.id()?;
    r.u4()?;
    let elems = r.u4()? as u64;
    let ty = r.u1()?;
    let esize = match basic_size(ty) {
        Some(n) if n > 0 => n,
        _ => {
            return Err(Halt::Invalid {
                at: r.off(),
                what: "bad-primitive-element-type",
            })
        }
    };
    let need = elems * esize as u64;
    if need > r.rest() as u64 {
        return Err(Halt::Budget {
            at: r.off(),
            needed: need,
            budget: r.rest() as u64,
        });
    }
    r.skip(need as usize)?;
    Ok((obj, ty, elems))
}

fn read_class_dump_info(r: &mut Cur<'_>) -> HResult<(u64, u64)> {
    r.u4()?;
    let cls = r.id()?;
    let name = r.id()?;
    Ok((cls, name))
}

fn read_gc_root_info(r: &mut Cur<'_>, idsize: usize) -> HResult<u64> {
    let obj = r.id()?;
    r.u4()?;
    let rt = r.u4()?;
    let extra = match rt {
        0x02 => 1 + idsize,
        0x03 | 0x04 | 0x08 | 0x8E => 8,
        0x05 => 4,
        _ => 0,
    };
    r.skip(extra)?;
    Ok(obj)
}

// ---------------------------------------------------------------- pass 1：学布局

struct LayoutSink<'a> {
    lay: &'a mut Layouts,
    st: Stats,
    notes: Vec<String>,
}

impl HeapSink for LayoutSink<'_> {
    fn stats(&mut self) -> &mut Stats {
        &mut self.st
    }
    fn note(&mut self, s: String) {
        if self.notes.len() < 64 {
            self.notes.push(s);
        }
    }
    fn root(&mut self, _code: u8, _obj: u64) {}
    fn class(&mut self, d: &ClassDump) -> bool {
        self.st.class_dumps += 1;
        self.lay.class_ids.insert(d.obj_id);
        self.lay
            .fields
            .insert(d.obj_id, d.fields.iter().map(|(_, t)| *t).collect());
        self.lay.super_of.insert(d.obj_id, d.super_id);
        true
    }
    fn instance(&mut self, _obj: u64, _cls: u64, _payload: &[u8]) -> bool {
        true
    }
    fn obj_array(&mut self, _obj: u64, _elem_cls: u64, _ids: &[u8]) -> bool {
        true
    }
    fn prim_array(&mut self, _obj: u64, _ty: u8, _elems: u64) -> bool {
        true
    }
    fn class_dump_info(&mut self, cls: u64, name_id: u64) {
        // CLASS_DUMP_INFO 是 Helizon/JDK 早期写法：类名从段内回填。
        self.lay.name_of_class.entry(cls).or_insert(name_id);
    }
    fn unknown(&mut self, _code: u8) {}
}

fn dispatch_layout(tag: u8, pay: &[u8], idsize: usize, sink: &mut LayoutSink<'_>) {
    match tag {
        TAG_STRING => {
            let mut r = Cur::new(pay, 0, idsize);
            if let (Ok(id), Ok(n)) = (r.id(), r.u4()) {
                if let Ok(bytes) = r.take(n as usize) {
                    sink.lay
                        .strings
                        .insert(id, String::from_utf8_lossy(bytes).into_owned());
                }
            }
        }
        TAG_LOAD_CLASS => {
            let mut r = Cur::new(pay, 0, idsize);
            let _ = r.u4();
            if let (Ok(cls), Ok(_), Ok(name)) = (r.id(), r.u4(), r.id()) {
                sink.lay.name_of_class.insert(cls, name);
            }
        }
        TAG_HEAP_DUMP | TAG_HEAP_DUMP_SEGMENT => {
            if tag == TAG_HEAP_DUMP_SEGMENT {
                sink.st.segments += 1;
            }
            scan_heap(pay, 0, idsize, sink);
        }
        _ => {}
    }
}

// ---------------------------------------------------------------- pass 2：建图

struct GraphSink<'a> {
    g: &'a mut Graph,
    lay: &'a Layouts,
    cache: &'a mut HashMap<u64, Option<Vec<u8>>>,
    edges: &'a mut Vec<(u32, u64)>,
    roots_raw: &'a mut Vec<(u64, &'static str)>,
    opts: BuildOpts,
    budget: &'a mut Option<(&'static str, usize, usize)>,
}

impl GraphSink<'_> {
    fn hit_budget(&mut self, what: &'static str, have: usize) {
        let limit = if what == "节点" {
            self.opts.max_nodes
        } else {
            self.opts.max_edges
        };
        if limit > 0 && have > limit && self.budget.is_none() {
            *self.budget = Some((what, have, limit));
        }
    }

    fn push_edge(&mut self, src: u32, dst: u64) -> bool {
        // 边预算在**入表前**判：写成 push 完再判总量，峰值内存已经上去了，「拒绝」
        // 就只是事后声明而不是真正的保护。
        if self.opts.max_edges > 0 && self.edges.len() + 1 > self.opts.max_edges {
            self.hit_budget("边", self.edges.len() + 1);
            return false;
        }
        self.edges.push((src, dst));
        true
    }

    fn obj_node(&mut self, id: u64, kind: u8, class_of: u32, shallow: u64) -> Option<u32> {
        if self.budget.is_some() {
            return None;
        }
        let (ix, _) = self.g.node(id, kind, class_of, shallow);
        self.hit_budget("节点", self.g.ids.len());
        Some(ix)
    }

    /// 实例字段表 → 引用目标。与 census 的 `apply_layout` 同式：类型码 2 = object，
    /// 其余按 `basic_size` 跳字节；payload 比字段表长只计数不逐条 note。
    fn fields_of(&mut self, obj: u32, cls: u64, payload: &[u8], layout: &[u8]) {
        let idsize = self.g.idsize;
        let mut r = Cur::new(payload, 0, idsize);
        let mut count = 0usize;
        for &t in layout {
            if t == 2 {
                match r.id() {
                    Ok(v) => {
                        if v != 0 {
                            if !self.push_edge(obj, v) {
                                return;
                            }
                            count += 1;
                        }
                    }
                    Err(_) => break,
                }
            } else {
                match basic_size(t) {
                    Some(n) if r.skip(n).is_ok() => {}
                    _ => break,
                }
            }
        }
        if r.rest() > 0 {
            self.g.stats.layout_mismatch += 1;
        }
        self.g.stats.instance_edges += count as u64;
        let _ = cls;
    }
}

impl HeapSink for GraphSink<'_> {
    fn stats(&mut self) -> &mut Stats {
        &mut self.g.stats
    }

    fn note(&mut self, s: String) {
        self.g.note(s);
    }

    fn root(&mut self, code: u8, obj: u64) {
        self.g.stats.root_records += 1;
        if obj == 0 {
            // 无效根：计数留痕，**不建 0 号节点**（否则可达集会凭空多一个对象）。
            self.g.stats.null_roots += 1;
            self.g.note(format!(
                "GC root 0x{code:02X} 指向 id=0 ⇒ 记为无效根，不建节点"
            ));
            return;
        }
        self.roots_raw
            .push((obj, poc_04_hprof::hprof::root_name(code)));
    }

    fn class(&mut self, d: &ClassDump) -> bool {
        self.g.stats.class_dumps += 1;
        let Some(ix) = self.obj_node(d.obj_id, KIND_CLASS, NO_CLASS, align8(self.g.headers.class))
        else {
            return false;
        };
        if let Some(n) = self.lay.class_name(d.obj_id) {
            self.g.names.insert(ix, n);
        }
        let mut link = 0u64;
        for target in [d.super_id, d.loader_id, d.signers_id, d.protdom_id] {
            if target != 0 && self.push_edge(ix, target) {
                link += 1;
            }
        }
        self.g.stats.class_link_edges += link;
        let mut stat = 0u64;
        for (_nid, ty, v) in &d.statics {
            if *ty == 2 && *v != 0 && self.push_edge(ix, *v) {
                stat += 1;
            }
        }
        self.g.stats.static_edges += stat;
        true
    }

    fn instance(&mut self, obj: u64, cls: u64, payload: &[u8]) -> bool {
        self.g.stats.instances += 1;
        // 类的 CLASS_DUMP 可能存在但排在后面 —— pass2 开始前已按 pass1 的类集合
        // 预建节点，所以这里 class_of 一定能拿到索引（两遍扫描的全部意义）。
        let class_of = self.g.index_of(cls).unwrap_or(NO_CLASS);
        let shallow = align8(self.g.headers.instance + payload.len() as u64);
        let Some(ix) = self.obj_node(obj, KIND_INSTANCE, class_of, shallow) else {
            return false;
        };
        let layout = match self.cache.get(&cls) {
            Some(hit) => hit.clone(),
            None => {
                let flat = self.lay.flatten(cls);
                self.cache.insert(cls, flat.clone());
                flat
            }
        };
        if cls == 0 {
            // 无类信息：对象计入总数但引用边无法提取（§12.5 第 5 条：不得静默丢弃）。
            self.g.stats.unresolved_layout_instances += 1;
            return true;
        }
        match layout {
            Some(l) => self.fields_of(ix, cls, payload, &l),
            None => self.g.stats.unresolved_layout_instances += 1,
        }
        if let Some(name) = self.lay.class_name(cls) {
            if name.starts_with("java/lang/ref/") {
                self.g.stats.weak_ref_instances += 1;
            }
        }
        true
    }

    fn obj_array(&mut self, obj: u64, elem_cls: u64, ids: &[u8]) -> bool {
        self.g.stats.obj_arrays += 1;
        let idsize = self.g.idsize;
        let class_of = self.g.index_of(elem_cls).unwrap_or(NO_CLASS);
        let shallow = align8(self.g.headers.array + ids.len() as u64);
        let Some(ix) = self.obj_node(obj, KIND_OBJ_ARRAY, class_of, shallow) else {
            return false;
        };
        let mut count = 0usize;
        for chunk in ids.chunks(idsize) {
            if chunk.len() != idsize {
                break;
            }
            let mut v = 0u64;
            for &b in chunk {
                v = (v << 8) | u64::from(b);
            }
            if v != 0 {
                if !self.push_edge(ix, v) {
                    break;
                }
                count += 1;
            }
        }
        self.g.stats.array_edges += count as u64;
        true
    }

    fn prim_array(&mut self, obj: u64, ty: u8, elems: u64) -> bool {
        self.g.stats.prim_arrays += 1;
        let esize = read_prim_elem_size(ty).unwrap_or(self.g.idsize);
        let shallow = align8(self.g.headers.array + elems * esize as u64);
        self.obj_node(obj, KIND_PRIM_ARRAY, NO_CLASS, shallow)
            .is_some()
    }

    fn class_dump_info(&mut self, cls: u64, name_id: u64) {
        if let (Some(ix), Some(name)) = (self.g.index_of(cls), self.lay.strings.get(&name_id)) {
            self.g.names.entry(ix).or_insert_with(|| name.clone());
        }
    }

    fn unknown(&mut self, _code: u8) {}
}

fn read_prim_elem_size(ty: u8) -> Option<usize> {
    basic_size(ty).filter(|&n| n > 0)
}

// ---------------------------------------------------------------- 顶层遍历
/// 顶层记录遍历。两遍扫描共用同一段代码以避免口径漂移：干净 EOF 返回 `Ok`，
/// 声明长度超出文件则计入 `malformed` 后**部分交付**（POC-04 §7.4 第 10 项）。
fn walk<R: Read>(
    r: &mut R,
    mut pos: u64,
    buf: &mut Vec<u8>,
    st: &mut Stats,
    mut on: impl FnMut(u8, &[u8], &mut Stats),
) -> Result<(), BuildError> {
    loop {
        let h = match read_record_head(r, pos) {
            Ok(h) => h,
            Err(Halt::Truncated { got: 0, .. }) => return Ok(()),
            Err(e) => {
                st.malformed += 1;
                st.bytes_scanned += pos;
                return Err(BuildError::Halt(e));
            }
        };
        buf.clear();
        buf.resize(h.length as usize, 0);
        if h.length > 0 && r.read_exact(buf).is_err() {
            st.malformed += 1;
            return Ok(());
        }
        st.records += 1;
        st.bytes_scanned += 9 + u64::from(h.length);
        pos = h.offset + u64::from(h.length);
        on(h.tag, buf, st);
    }
}

/// 直接按 (对象 id, shallow, 边, 根) 构图 —— 供 `selftest.rs` 用 §12.2 的构造图
/// 独立验算法，不经过 HPROF 解析面（两条链的错误不能互相掩盖）。
pub fn from_edges_raw(
    object_ids: &[u64],
    shallow: &[u64],
    root_ids: &[u64],
    edges: &[(u64, u64)],
) -> Graph {
    from_edges_raw_policy(object_ids, shallow, root_ids, edges, &[], Policy::Strong)
}

/// 构造用类键：`names` 以 class 节点索引为键（`name_of`/`count_weak_first` 只查表），
/// 自测图不需要真的建一个 class 节点，用一个不可能与节点索引冲突的哨兵键即可。
const RAW_WEAK_CLASS: u32 = u32::MAX - 1;

/// 同上，但可指定「哪些对象是 `java/lang/ref/*` 实例」与引用强度入参 —— 没有这个
/// 入口，`weak_first_edges` 在自测臂里恒为 0，「强度只作证据」就退化成一句空话。
pub fn from_edges_raw_policy(
    object_ids: &[u64],
    shallow: &[u64],
    root_ids: &[u64],
    edges: &[(u64, u64)],
    weak_ids: &[u64],
    policy: Policy,
) -> Graph {
    let mut g = Graph::new(8, Headers::synthetic());
    for (&id, &sh) in object_ids.iter().zip(shallow.iter()) {
        g.node(id, KIND_INSTANCE, NO_CLASS, sh);
    }
    let mut deg = vec![0u32; g.ids.len()];
    let mut resolved: Vec<(u32, u32)> = Vec::new();
    for &(a, b) in edges {
        let (Some(si), Some(di)) = (g.index_of(a), g.index_of(b)) else {
            g.stats.dangling_edges += 1;
            continue;
        };
        resolved.push((si, di));
        deg[si as usize] += 1;
    }
    g.off = vec![0u64; g.ids.len() + 1];
    // 前缀和必须同时摸 `off[i]` 与 `off[i+1]`，迭代器版要么引入 running sum 临时量
    // 要么写成 zip + scan，都比这一行更难审（CSR 的 off 错位是静默错误）。
    #[allow(clippy::needless_range_loop)]
    for i in 0..g.ids.len() {
        g.off[i + 1] = g.off[i] + u64::from(deg[i]);
    }
    g.to = vec![0u32; resolved.len()];
    let mut cursor = g.off.clone();
    for (s, d) in resolved {
        let at = cursor[s as usize] as usize;
        g.to[at] = d;
        cursor[s as usize] += 1;
    }
    for i in 0..g.ids.len() {
        let a = g.off[i] as usize;
        let b = g.off[i + 1] as usize;
        g.to[a..b].sort_unstable();
    }
    let mut rs: BTreeSet<u32> = BTreeSet::new();
    for &rid in root_ids {
        if let Some(ix) = g.index_of(rid) {
            rs.insert(ix);
        } else {
            g.stats.dangling_roots += 1;
        }
    }
    g.roots = rs.into_iter().collect();
    for &wid in weak_ids {
        if let Some(ix) = g.index_of(wid) {
            g.class_of[ix as usize] = RAW_WEAK_CLASS;
            g.names
                .insert(RAW_WEAK_CLASS, "java/lang/ref/WeakReference".to_string());
        }
    }
    if policy == Policy::WeakIn {
        g.stats.weak_first_edges = count_weak_first(&g);
    }
    g
}

/// 构建对象图。`opts.max_nodes / max_edges` 用于复现「超预算拒绝」那一态。
pub fn build(path: &Path, opts: BuildOpts) -> Result<Graph, BuildError> {
    let mut lay = Layouts::default();
    let mut lnotes: Vec<String> = Vec::new();
    // walk 自己的计数器与 sink 的计数器分开：sink 已持有 `&mut lay`，再把
    // 同一个 Stats 递进 walk 就是双重可变借用 —— 用独立局部量后合并。
    let mut lsink = LayoutSink {
        lay: &mut lay,
        st: Stats::default(),
        notes: Vec::new(),
    };
    {
        let mut f = BufReader::new(
            File::open(path).map_err(|e| BuildError::Io(format!("{}: {e}", path.display())))?,
        );
        let header = read_header(&mut f)?;
        let idsize = header.identifier_size as usize;
        let mut buf: Vec<u8> = Vec::new();
        let mut wst = Stats::default();
        let sink = &mut lsink;
        walk(
            &mut f,
            header.body_start,
            &mut buf,
            &mut wst,
            |tag, pay, _st| {
                dispatch_layout(tag, pay, idsize, sink);
            },
        )?;
        lsink.st.records = wst.records;
        lsink.st.bytes_scanned = wst.bytes_scanned;
        lsink.st.malformed += wst.malformed;
        lnotes.append(&mut lsink.notes);
    }
    let lstats = lsink.st.clone();

    let mut f = BufReader::new(
        File::open(path).map_err(|e| BuildError::Io(format!("{}: {e}", path.display())))?,
    );
    let header = read_header(&mut f)?;
    let idsize = header.identifier_size as usize;
    let mut g = Graph::new(idsize, opts.headers);
    g.notes.append(&mut lnotes);
    g.stats.segments = lstats.segments;

    // 预建类节点：按 id 升序，索引顺序与记录出现顺序无关（两臂顺序差不是算法差）。
    for cid in lay.class_ids.iter().copied() {
        let (ix, _) = g.node(cid, KIND_CLASS, NO_CLASS, align8(opts.headers.class));
        if let Some(n) = lay.class_name(cid) {
            g.names.insert(ix, n);
        }
    }

    let mut edges: Vec<(u32, u64)> = Vec::new();
    let mut roots_raw: Vec<(u64, &'static str)> = Vec::new();
    let mut cache: HashMap<u64, Option<Vec<u8>>> = HashMap::new();
    let mut budget: Option<(&'static str, usize, usize)> = None;
    {
        let mut buf: Vec<u8> = Vec::new();
        let mut sink = GraphSink {
            g: &mut g,
            lay: &lay,
            cache: &mut cache,
            edges: &mut edges,
            roots_raw: &mut roots_raw,
            opts,
            budget: &mut budget,
        };
        let sink = &mut sink;
        let mut wst = Stats::default();
        walk(
            &mut f,
            header.body_start,
            &mut buf,
            &mut wst,
            |tag, pay, _st| match tag {
                TAG_HEAP_DUMP | TAG_HEAP_DUMP_SEGMENT => {
                    if tag == TAG_HEAP_DUMP_SEGMENT {
                        sink.g.stats.segments += 1;
                    }
                    scan_heap(pay, 0, idsize, sink);
                }
                _ => {}
            },
        )?;
        g.stats.records = wst.records;
        g.stats.bytes_scanned = wst.bytes_scanned;
        g.stats.malformed += wst.malformed;
    }
    if let Some((what, have, limit)) = budget {
        if opts.on_budget == OnBudget::Reject {
            return Err(BuildError::Budget { what, have, limit });
        }
        g.note(format!(
            "{what} 预算超限（已用 {have} / 上限 {limit}）⇒ 部分交付，判 DEGRADED"
        ));
        g.stats.degraded = 1;
    }

    // 节点索引确定后解析边：目标 id 不存在 = 悬空引用，**显式计数而不是丢弃**。
    let mut deg = vec![0u32; g.ids.len()];
    let mut resolved: Vec<(u32, u32)> = Vec::with_capacity(edges.len());
    for (s, dst) in edges {
        let Some(&d) = g.id_index.get(&dst) else {
            g.stats.dangling_edges += 1;
            continue;
        };
        if d == s {
            g.stats.self_edges += 1;
        }
        resolved.push((s, d));
        deg[s as usize] += 1;
    }
    g.off = vec![0u64; g.ids.len() + 1];
    // 前缀和必须同时摸 `off[i]` 与 `off[i+1]`，迭代器版要么引入 running sum 临时量
    // 要么写成 zip + scan，都比这一行更难审（CSR 的 off 错位是静默错误）。
    #[allow(clippy::needless_range_loop)]
    for i in 0..g.ids.len() {
        g.off[i + 1] = g.off[i] + u64::from(deg[i]);
    }
    g.to = vec![0u32; resolved.len()];
    let mut cursor = g.off.clone();
    for (s, d) in resolved {
        let at = cursor[s as usize] as usize;
        g.to[at] = d;
        cursor[s as usize] += 1;
    }
    // 出边按目标索引排序：支配树与路径的遍历顺序必须与实现无关（否则同层多解时
    // 两臂会给出不同的「首条路径」，那是顺序差而不是算法差）。
    for i in 0..g.ids.len() {
        let a = g.off[i] as usize;
        let b = g.off[i + 1] as usize;
        g.to[a..b].sort_unstable();
    }

    let mut root_set: BTreeSet<u32> = BTreeSet::new();
    for (rid, rt) in roots_raw {
        if let Some(&ix) = g.id_index.get(&rid) {
            root_set.insert(ix);
            g.root_type.entry(ix).or_insert(rt);
        } else {
            g.stats.dangling_roots += 1;
            g.note(format!("root id {rid:#x} 不在对象表内（悬空根）"));
        }
    }
    g.roots = root_set.into_iter().collect();
    if opts.policy == Policy::WeakIn {
        g.stats.weak_first_edges = count_weak_first(&g);
    }
    Ok(g)
}

/// `WeakIn` 证据集：`java/lang/ref/*` 实例中带出边的那些（其第一条出边按规范
/// 是可弱化的）。只统计、不改图 —— 改图需要 GC 日志配合（裁定 §5）。
fn count_weak_first(g: &Graph) -> u64 {
    let mut n = 0u64;
    for (ix, cls) in g.class_of.iter().enumerate() {
        if *cls == NO_CLASS {
            continue;
        }
        let Some(name) = g.names.get(cls) else {
            continue;
        };
        if name.starts_with("java/lang/ref/") && !g.out(ix as u32).is_empty() {
            n += 1;
        }
    }
    n
}
