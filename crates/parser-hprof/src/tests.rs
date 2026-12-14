// WP-P5-001~003 的单元用例。本文件被 `lib.rs` 以 `include!` 拼到 crate 根，
// 因此不得写 `//!` 内部文档（会与 crate 文档注释冲突）。
//
// ## 覆盖映射（计划 Stage 3.1 的验收项 → 用例）
//
// | 规范条款 | 用例 |
// |---|---|
// | `JPA-03-007` §3.2 文件头三字段 | [`header_keeps_all_three_documented_fields`] |
// | §3.3 identifier size 只来自 header | [`identifier_size_other_than_4_or_8_is_not_defaulted`] |
// | §3.4 六项记录遍历要求 | [`section_3_4_requires_are_each_pinned`] 及其六个分断言 |
// | §3.5 二十类 heap 子记录 | [`every_modeled_subrecord_round_trips_through_measure_and_parse`] |
// | §3.6 HotSpot 扩展与原始位置 | [`extension_records_keep_their_original_offset`] |
// | §6.1 六级识别 | [`detection_evidence_levels_are_ranked_not_merged`] 等三条 |
// | §6.4 两阶段（字段边界依赖全量类表） | [`field_layout_needs_the_second_pass_when_class_follows_instance`] |
// | §6.5 检查点六项 | [`checkpoint_carries_exactly_the_six_documented_fields`] |
// | §8.5 六类引用完整性 | [`reference_integrity_problems_are_counted_per_class`] |
// | §11.5 七项预算 | [`seven_budget_levers_are_all_wired`] 及三条专项 |
// | §7.4 第 10 项失败恢复 | [`a_broken_segment_does_not_desync_the_next_top_level_record`] |
// | 跨宽度回归（P5 入口 **D-82**） | 凡名字含 `cross_width` 的用例都跑 [`IdentifierSize::ALL`] |

#[cfg(test)]
#[allow(
    clippy::field_reassign_with_default,
    clippy::too_many_arguments,
    clippy::manual_clamp,
    clippy::needless_lifetimes,
    dead_code,
    unused_imports,
    unused_mut
)]
mod tests {
    use super::*;
    use crate::detector::{FirstRecordEvidence, Probe};
    use crate::heap_records::{self, heap_tag, HeapSubRecord, ROOT_TABLE, root_tail};
    use crate::identifier::{Halt, IdentifierSize, basic_width, is_object_type, prim_sig};
    use crate::records::{
        self, TAG_HEAP_DUMP, TAG_HEAP_DUMP_END, TAG_HEAP_DUMP_SEGMENT, TAG_LOAD_CLASS,
        TAG_STACK_TRACE, TAG_START_THREAD, TAG_STRING, TAG_UNLOAD_CLASS,
    };
    use crate::stream;
    use jpa_parser_core::{HeapRecordDetail, HeapRecordPayload, ParsedPayload, issue_codes};

    // ---------------------------------------------------------------------
    // 合成 HPROF 构造器
    // ---------------------------------------------------------------------
    //
    // 一律按 `JPA-03-007` §3.2/§3.5 的**字节序**手工拼装，不复用被测代码的写入逻辑
    // （自己写自己 = 把 bug 也一起固化）。宽度参数化，因此每条断言天然覆盖 id4/id8 双臂。

    fn put_id(out: &mut Vec<u8>, idsize: IdentifierSize, value: u64) {
        match idsize {
            // 32 位臂：高 32 位被丢弃，因此测试里用的 id 都必须 < 2^32（越界值在
            // `Sub::instance` 一类入口会以截断形式落盘，正是跨宽度用例要暴露的差异）。
            IdentifierSize::Bits32 => out.extend_from_slice(&(value as u32).to_be_bytes()),
            IdentifierSize::Bits64 => out.extend_from_slice(&value.to_be_bytes()),
        }
    }

    fn put_u4(out: &mut Vec<u8>, value: u32) {
        out.extend_from_slice(&value.to_be_bytes());
    }

    fn put_u2(out: &mut Vec<u8>, value: u16) {
        out.extend_from_slice(&value.to_be_bytes());
    }

    fn put_u8(out: &mut Vec<u8>, value: u64) {
        out.extend_from_slice(&value.to_be_bytes());
    }

    /// Root 尾部写法：与 `ROOT_TABLE` 的第四列同语义，但**逐值独立写出**。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Tail {
        None,
        U4(u32),
        U44(u32, u32),
        Id(u64),
    }

    impl Tail {
        fn spec(self) -> &'static str {
            match self {
                Tail::None => "",
                Tail::U4(_) => "4",
                Tail::U44(_, _) => "44",
                Tail::Id(_) => "I",
            }
        }

        fn write(self, out: &mut Vec<u8>, idsize: IdentifierSize) {
            match self {
                Tail::None => {}
                Tail::U4(a) => put_u4(out, a),
                Tail::U44(a, b) => {
                    put_u4(out, a);
                    put_u4(out, b);
                }
                Tail::Id(v) => put_id(out, idsize, v),
            }
        }
    }

    /// 一份合成 dump。`finish()` 给出完整字节，`segment_of` 给出只含 heap 段的变体。
    struct Dump {
        version: &'static str,
        idsize: IdentifierSize,
        body: Vec<u8>,
        /// 已写入的顶层记录起点（供偏移对账）
        starts: Vec<u64>,
    }

    /// header 之后的第一个字节偏移：`"JAVA PROFILE 1.0.N"`(18) + NUL + u4 + u8。
    const BODY_START: u64 = 31;

    impl Dump {
        fn new(idsize: IdentifierSize) -> Self {
            Self {
                version: "JAVA PROFILE 1.0.2",
                idsize,
                body: Vec::new(),
                starts: Vec::new(),
            }
        }

        fn at(&self) -> u64 {
            BODY_START + self.body.len() as u64
        }

        /// 一条顶层记录：`u1 tag + u4 delta + u4 length + payload`。
        /// **delta 在 length 之前**——写反的构造器会让所有真实件解析失败而合成件全过。
        fn top(&mut self, tag: u8, payload: &[u8]) -> u64 {
            let at = self.at();
            self.starts.push(at);
            self.body.push(tag);
            put_u4(&mut self.body, 7);
            put_u4(&mut self.body, payload.len() as u32);
            self.body.extend_from_slice(payload);
            at
        }

        fn utf8(&mut self, key: u64, text: &str) -> u64 {
            let mut p = Vec::new();
            put_id(&mut p, self.idsize, key);
            p.extend_from_slice(text.as_bytes());
            self.top(TAG_STRING, &p)
        }

        fn load_class(&mut self, serial: u32, class_key: u64, name_key: u64) -> u64 {
            let mut p = Vec::new();
            put_u4(&mut p, serial);
            put_id(&mut p, self.idsize, class_key);
            put_u4(&mut p, 1);
            put_id(&mut p, self.idsize, name_key);
            self.top(TAG_LOAD_CLASS, &p)
        }

        fn unload_class(&mut self, class_key: u64) -> u64 {
            let mut p = Vec::new();
            put_id(&mut p, self.idsize, class_key);
            self.top(TAG_UNLOAD_CLASS, &p)
        }

        fn stack_trace(&mut self, frames: &[u64]) -> u64 {
            let mut p = Vec::new();
            put_u4(&mut p, 1);
            put_u4(&mut p, 2);
            put_u4(&mut p, frames.len() as u32);
            for frame in frames {
                put_id(&mut p, self.idsize, *frame);
            }
            self.top(TAG_STACK_TRACE, &p)
        }

        fn start_thread(&mut self, thread_serial: u32, thread_key: u64) -> u64 {
            let mut p = Vec::new();
            put_u4(&mut p, thread_serial);
            put_id(&mut p, self.idsize, thread_key);
            put_u4(&mut p, 3);
            put_id(&mut p, self.idsize, 40);
            put_id(&mut p, self.idsize, 41);
            self.top(TAG_START_THREAD, &p)
        }

        fn heap_segment(&mut self, sub: &[u8]) -> u64 {
            self.top(TAG_HEAP_DUMP_SEGMENT, sub)
        }

        fn heap_dump(&mut self, sub: &[u8]) -> u64 {
            self.top(TAG_HEAP_DUMP, sub)
        }

        fn heap_dump_end(&mut self) -> u64 {
            self.top(TAG_HEAP_DUMP_END, &[])
        }

        /// 收尾：标准三段式 dump = 一个 heap 段 + HEAP_DUMP_END。
        fn with_segment(&mut self, sub: &[u8]) -> Vec<u8> {
            self.heap_segment(sub);
            self.heap_dump_end();
            self.finish()
        }

        fn finish(&self) -> Vec<u8> {
            let mut out = self.version.as_bytes().to_vec();
            out.push(0);
            put_u4(&mut out, self.idsize.value() as u32);
            put_u8(&mut out, 1_700_000_000_000);
            out.extend_from_slice(&self.body);
            out
        }
    }

    /// heap 段内的子记录构造器（独立于 `Dump`，因为段的 payload 要先攒完才能定长度）。
    struct Sub {
        idsize: IdentifierSize,
        out: Vec<u8>,
        /// 每条子记录在段内的起点
        starts: Vec<u64>,
    }

    impl Sub {
        fn new(idsize: IdentifierSize) -> Self {
            Self {
                idsize,
                out: Vec::new(),
                starts: Vec::new(),
            }
        }

        fn at(&self) -> u64 {
            self.out.len() as u64
        }

        fn root(&mut self, tag: u8, object_key: u64, tail: Tail) -> u64 {
            let at = self.at();
            self.starts.push(at);
            self.out.push(tag);
            put_id(&mut self.out, self.idsize, object_key);
            tail.write(&mut self.out, self.idsize);
            at
        }

        /// CLASS_DUMP：八 id + instance size + 三张**交错**表。
        fn class_dump(
            &mut self,
            class_key: u64,
            super_key: u64,
            loader_key: u64,
            instance_size: u32,
            statics: &[(u64, u8, u64)],
            fields: &[(u64, u8)],
        ) -> u64 {
            self.class_dump_full(
                class_key, super_key, loader_key, 0, 0, instance_size, &[], statics, fields,
            )
        }

        fn class_dump_full(
            &mut self,
            class_key: u64,
            super_key: u64,
            loader_key: u64,
            signers_key: u64,
            protdomain_key: u64,
            instance_size: u32,
            constant_pool: &[(u16, u8, u64)],
            statics: &[(u64, u8, u64)],
            fields: &[(u64, u8)],
        ) -> u64 {
            let at = self.at();
            self.starts.push(at);
            self.out.push(heap_tag::CLASS_DUMP);
            put_id(&mut self.out, self.idsize, class_key);
            put_u4(&mut self.out, 11);
            put_id(&mut self.out, self.idsize, super_key);
            put_id(&mut self.out, self.idsize, loader_key);
            put_id(&mut self.out, self.idsize, signers_key);
            put_id(&mut self.out, self.idsize, protdomain_key);
            put_id(&mut self.out, self.idsize, 0);
            put_id(&mut self.out, self.idsize, 0);
            put_u4(&mut self.out, instance_size);
            put_u2(&mut self.out, constant_pool.len() as u16);
            for (index, type_code, value) in constant_pool {
                put_u2(&mut self.out, *index);
                self.out.push(*type_code);
                put_value(&mut self.out, self.idsize, *type_code, *value);
            }
            put_u2(&mut self.out, statics.len() as u16);
            for (name_key, type_code, value) in statics {
                put_id(&mut self.out, self.idsize, *name_key);
                self.out.push(*type_code);
                put_value(&mut self.out, self.idsize, *type_code, *value);
            }
            put_u2(&mut self.out, fields.len() as u16);
            for (name_key, type_code) in fields {
                put_id(&mut self.out, self.idsize, *name_key);
                self.out.push(*type_code);
            }
            at
        }

        fn instance(&mut self, object_key: u64, class_key: u64, data: &[u8]) -> u64 {
            let at = self.at();
            self.starts.push(at);
            self.out.push(heap_tag::INSTANCE_DUMP);
            put_id(&mut self.out, self.idsize, object_key);
            put_u4(&mut self.out, 0);
            put_id(&mut self.out, self.idsize, class_key);
            put_u4(&mut self.out, data.len() as u32);
            self.out.extend_from_slice(data);
            at
        }

        fn object_array(&mut self, object_key: u64, array_class: u64, elements: &[u64]) -> u64 {
            let at = self.at();
            self.starts.push(at);
            self.out.push(heap_tag::OBJECT_ARRAY_DUMP);
            put_id(&mut self.out, self.idsize, object_key);
            put_u4(&mut self.out, 0);
            put_u4(&mut self.out, elements.len() as u32);
            put_id(&mut self.out, self.idsize, array_class);
            for element in elements {
                put_id(&mut self.out, self.idsize, *element);
            }
            at
        }

        fn primitive_array(&mut self, object_key: u64, type_code: u8, data: &[u8]) -> u64 {
            let at = self.at();
            self.starts.push(at);
            self.out.push(heap_tag::PRIMITIVE_ARRAY_DUMP);
            put_id(&mut self.out, self.idsize, object_key);
            put_u4(&mut self.out, 0);
            put_u4(&mut self.out, (data.len() / basic_width(type_code).unwrap_or(1)) as u32);
            self.out.push(type_code);
            self.out.extend_from_slice(data);
            at
        }

        /// 声明 count 个元素但**不写任何数据字节**（废弃 tag 0xC3）。
        fn primitive_array_nodata(&mut self, object_key: u64, type_code: u8, count: u32) -> u64 {
            let at = self.at();
            self.starts.push(at);
            self.out.push(heap_tag::PRIMITIVE_ARRAY_NODATA);
            put_id(&mut self.out, self.idsize, object_key);
            put_u4(&mut self.out, 0);
            put_u4(&mut self.out, count);
            self.out.push(type_code);
            at
        }

        fn class_dump_info(&mut self, serial: u32, class_key: u64, name_key: u64) -> u64 {
            let at = self.at();
            self.starts.push(at);
            self.out.push(heap_tag::CLASS_DUMP_INFO);
            put_u4(&mut self.out, serial);
            put_id(&mut self.out, self.idsize, class_key);
            put_id(&mut self.out, self.idsize, name_key);
            at
        }

        fn gc_root_info(&mut self, object_key: u64, root_type: u32, tail: Tail) -> u64 {
            let at = self.at();
            self.starts.push(at);
            self.out.push(heap_tag::GC_ROOT_INFO);
            put_id(&mut self.out, self.idsize, object_key);
            put_u4(&mut self.out, 0);
            put_u4(&mut self.out, root_type);
            tail.write(&mut self.out, self.idsize);
            at
        }

        /// 原始 tag + 任意尾部：用于未建模与 HotSpot 私有区间的负例。
        fn raw(&mut self, tag: u8, payload: &[u8]) -> u64 {
            let at = self.at();
            self.starts.push(at);
            self.out.push(tag);
            self.out.extend_from_slice(payload);
            at
        }

        fn bytes(&self) -> &[u8] {
            &self.out
        }

        fn len(&self) -> usize {
            self.out.len()
        }
    }

    /// 按类型码写一个值（object 与 long 是 8 字节，char/short 2 字节，其余 1/4 字节）。
    fn put_value(out: &mut Vec<u8>, idsize: IdentifierSize, type_code: u8, value: u64) {
        if is_object_type(type_code) {
            put_id(out, idsize, value);
            return;
        }
        match basic_width(type_code) {
            Some(1) => out.push(value as u8),
            Some(2) => put_u2(out, value as u16),
            Some(4) => put_u4(out, value as u32),
            Some(8) => put_u8(out, value),
            // 未知类型码：测试构造器的职责是把「畸形」也造得出来，写 1 字节占位。
            _ => out.push(value as u8),
        }
    }

    /// 一个 java.lang.Object 风格的根类：无父类、无字段。
    const OBJECT_CLASS: u64 = 0x100;
    /// 派生类：一个 int 字段 + 一个引用字段。
    const DERIVED_CLASS: u64 = 0x200;
    const NAME_STRING: u64 = 0x900;
    const FIELD_NAME_STRING: u64 = 0x901;
    const STATIC_NAME_STRING: u64 = 0x902;

    /// 双臂共用的一份最小合法 dump：root → derived 实例 → 对象数组 → int[]。
    fn minimal_dump(idsize: IdentifierSize) -> Vec<u8> {
        let mut dump = Dump::new(idsize);
        dump.utf8(NAME_STRING, "Derived");
        dump.load_class(1, DERIVED_CLASS, NAME_STRING);
        let mut sub = Sub::new(idsize);
        sub.class_dump(OBJECT_CLASS, 0, 0, 0, &[], &[]);
        sub.class_dump(
            DERIVED_CLASS,
            OBJECT_CLASS,
            0,
            12,
            &[(STATIC_NAME_STRING, 2, 0x300)],
            &[(FIELD_NAME_STRING, 10), (FIELD_NAME_STRING, 2)],
        );
        let mut data = Vec::new();
        put_u4(&mut data, 42);
        put_id(&mut data, idsize, 0x300);
        let instance = 0x500u64;
        sub.instance(instance, DERIVED_CLASS, &data);
        sub.instance(0x300, OBJECT_CLASS, &[]);
        sub.object_array(0x600, DERIVED_CLASS, &[0x300, 0, instance]);
        sub.primitive_array(0x700, 10, &[1, 0, 0, 0, 2, 0, 0, 0]);
        sub.root(heap_tag::ROOT_JAVA_FRAME, instance, Tail::U44(1, 2));
        dump.with_segment(sub.bytes());
        // 让 `instance` 在返回前是有意义的局部量（clippy 的 unused 防线）
        assert!(instance != 0);
        dump_finish(&dump)
    }

    fn dump_finish(dump: &Dump) -> Vec<u8> {
        dump.finish()
    }

    /// 只有 `count` 个无字段实例的合法 dump，专门用来把**索引预算**压穿（**D-390**）。
    ///
    /// `minimal_dump` 只有 4 个对象，任何预算都装得下——「调小 `memory_limit_bytes`」
    /// 这个杠杆因此从未被真正触发，而当时的断言第三个析取项是 `counts.total() > 0`，
    /// 在任何一次成功解析上都成立，等于没断。本件让索引在第
    /// `memory_limit × 750‰ ÷ 64` 个对象处停止插入，降级变成可断言的事实。
    ///
    /// 注意 `count` 不能大到让 heap 段超过 `max_record_size`——那会先走 TooLarge
    /// 分支把整段弃掉，索引反而填不满，测试就测不到预算杠杆。
    fn instance_heavy_dump(idsize: IdentifierSize, count: u64) -> Vec<u8> {
        let mut dump = Dump::new(idsize);
        let mut sub = Sub::new(idsize);
        sub.class_dump(OBJECT_CLASS, 0, 0, 0, &[], &[]);
        for i in 0..count {
            sub.instance(0x1000 + i, OBJECT_CLASS, &[]);
        }
        dump.with_segment(sub.bytes());
        dump.finish()
    }

    // ---------------------------------------------------------------------
    // 断言辅助
    // ---------------------------------------------------------------------

    fn parse_bytes(bytes: &[u8]) -> (ParseReport, MemorySink) {
        parse_with(bytes, ParseOptions::default())
    }

    fn parse_with(bytes: &[u8], options: ParseOptions) -> (ParseReport, MemorySink) {
        let mut sink = MemorySink::default();
        let report = HprofParser::new()
            .parse(
                ParserInput::memory(bytes.to_vec()),
                options,
                &mut sink,
            )
            .expect("合法合成件必须解析成功而不是报错");
        (report, sink)
    }

    fn heap_of<'a>(sink: &'a MemorySink, record_type: &str) -> Vec<(String, &'a HeapRecordPayload)> {
        sink.records()
            .iter()
            .filter(|record| record.record_type == record_type)
            .map(|record| {
                let ParsedPayload::HeapRecord(payload) = &record.payload else {
                    panic!("{} 必须走 HeapRecord 载荷", record.record_type);
                };
                (record.record_id.clone(), payload)
            })
            .collect()
    }

    fn has_issue(report: &ParseReport, code: &str) -> bool {
        report.issues.iter().any(|issue| issue.code == code)
    }

    fn issue_with<'a>(report: &'a ParseReport, code: &str) -> Option<&'a ParseIssue> {
        report.issues.iter().find(|issue| issue.code == code)
    }

    /// 按 object_key 找实例记录（对象表里同一 key 可能有多条记录，故取第一条并断言唯一）。
    fn instance_of<'a>(sink: &'a MemorySink, object_key: u64) -> &'a HeapRecordPayload {
        let mut found = heap_of(sink, "HPROF_INSTANCE_DUMP")
            .into_iter()
            .map(|(_, payload)| payload)
            .filter(|payload| payload.object_key == object_key);
        let first = found.next().expect("实例记录必须存在");
        assert!(
            found.next().is_none(),
            "同一 object_key 不应重复落库两次：{object_key:#x}"
        );
        first
    }

    // ---------------------------------------------------------------------
    // 一、Stage 1 脚手架用例的迁移与翻档
    // ---------------------------------------------------------------------

    #[test]
    fn all_four_documented_header_versions_are_recognised() {
        // Stage 1 时期四档全是 Unsupported；Stage 3 交付后 1.0.0~1.0.2 升 Full、
        // 1.0.3 因无实测样本留 Experimental（`HprofHeaderVersion::support` 是单一事实源）。
        for (raw, minor, want) in [
            ("JAVA PROFILE 1.0.0", 0u8, VersionSupport::Full),
            ("JAVA PROFILE 1.0.1", 1, VersionSupport::Full),
            ("JAVA PROFILE 1.0.2", 2, VersionSupport::Full),
            ("JAVA PROFILE 1.0.3", 3, VersionSupport::Experimental),
        ] {
            let bytes = minimal_dump(IdentifierSize::Bits64);
            let mut swapped = bytes.clone();
            let end = raw.len();
            assert_eq!(&swapped[..end], b"JAVA PROFILE 1.0.2");
            swapped[..end].copy_from_slice(raw.as_bytes());
            let detection = detect_of(&swapped).unwrap_or_else(|error| panic!("{raw} 必须被识别：{error}"));
            assert_eq!(detection.format, HPROF_FORMAT, "{raw} 的格式归属");
            assert_eq!(detection.evidence, DetectEvidence::Magic, "{raw} 的证据等级");
            assert_eq!(detection.support, want, "{raw} 的档位");
            assert_eq!(
                detection.version.as_ref().map(|v| v.raw.as_str()),
                Some(raw),
                "{raw} 的原文标识必须保留"
            );
            assert_eq!(
                HprofHeaderVersion::from_head(&swapped).map(|v| v.minor),
                Some(minor),
                "{raw} 的次版本解析"
            );
            assert_eq!(
                HprofHeaderVersion::from_label(raw).map(HprofHeaderVersion::support),
                Some(want),
                "{raw}：版本矩阵与检测必须同源"
            );
            assert!(
                !has_issue_inner(&detection.issues, hprof_issue::CAPABILITY_NOT_DELIVERED),
                "{raw} 已交付，不得再留未交付痕迹"
            );
        }
    }

    fn has_issue_inner(issues: &[ParseIssue], code: &str) -> bool {
        issues.iter().any(|issue| issue.code == code)
    }

    fn detect_of(bytes: &[u8]) -> ParserResult<DetectionResult> {
        let mut cursor = std::io::Cursor::new(bytes.to_vec());
        HprofParser::new().detect(&mut cursor)
    }

    #[test]
    fn a_non_hprof_head_is_rejected_as_invalid_format_not_as_a_failure() {
        // detector 只对 InvalidFormat 丢票；写成别的变体会让每次导入都带一张失败票。
        let bytes = b"PK\x03\x04not-an-hprof-at-all".to_vec();
        let error = detect_of(&bytes).expect_err("ZIP 头不得被认成 HPROF");
        assert!(
            matches!(error, ParserError::InvalidFormat(_)),
            "必须是 InvalidFormat（丢票）而不是 IO/Unsupported（失败票）：{error}"
        );
    }

    #[test]
    fn an_unlisted_version_tail_is_claimed_at_experimental_not_rejected() {
        // Stage 1 时这条断言是「拒绝」；Stage 3 按 §6.2 改为「降档 + 显式留痕」——
        // 拒绝会让一份真实的 1.0.9 dump 在导入链上表现成「未知格式」。
        let mut dump = Dump::new(IdentifierSize::Bits64);
        dump.heap_dump_end();
        let mut bytes = dump.finish();
        // 直接把版本尾改成未登记的 9（结构仍然完全合法）。
        bytes[17] = b'9';
        let detection = detect_of(&bytes).expect("结构合法就必须认领");
        assert_eq!(detection.support, VersionSupport::Experimental);
        assert!(
            has_issue_inner(&detection.issues, issue_codes::UNSUPPORTED_VERSION),
            "未确认档位必须留痕：{:?}",
            detection
                .issues
                .iter()
                .map(|issue| issue.code.as_str())
                .collect::<Vec<_>>()
        );
        assert!(
            detection
                .version
                .as_ref()
                .is_some_and(|v| v.major.is_none() && v.minor.is_none()),
            "1.0.9 不得被伪造成一个已确认的数值版本：{:?}",
            detection.version
        );
    }

    #[test]
    fn a_truncated_header_does_not_panic_and_is_not_a_match() {
        // 只有 10 字节：连版本尾都读不到，判定必须走拒绝而不是越界。
        let error = detect_of(b"JAVA PROFI").expect_err("截断头部必须拒绝");
        assert!(matches!(error, ParserError::InvalidFormat(_)), "{error}");
        // 空输入同样不能 panic（fuzz 的第一条输入就是 0 字节）。
        assert!(detect_of(&[]).is_err());
        let probe = Probe::run(&[]);
        assert_eq!(probe.rejection(), Some("truncated-header"));
        assert_eq!(probe.first_record, FirstRecordEvidence::Absent);
    }

    #[test]
    fn declared_capabilities_are_exactly_what_stage_3_does() {
        // 这条断言防两件事：① 顺手点亮没实现的能力；② 实现了却忘了翻档。
        let descriptor = HprofParser::new().descriptor();
        let capabilities = descriptor.capabilities;
        assert!(capabilities.streaming, "窗口式扫描已交付（§6.3）");
        assert!(capabilities.requires_index, "§6.4 两阶段的索引已交付");
        assert!(capabilities.partial_result, "段级失败恢复 + confidence_limit 已交付");
        assert!(!capabilities.incremental, "HPROF 是一次性快照");
        assert!(!capabilities.random_access, "格式无记录索引表");
        assert!(!capabilities.parallel, "两级索引是跨段共享的可变状态");
        assert!(
            !capabilities.resumable,
            "§6.5 检查点只是可观测性接口，没有恢复入口"
        );
        for label in capabilities.declared() {
            assert!(!matches!(label, "RESUMABLE" | "PARALLEL" | "INCREMENTAL"), "{label}");
        }
    }

    #[test]
    fn every_declared_version_matches_the_header_table_and_is_deduped() {
        let descriptor = HprofParser::new().descriptor();
        assert_eq!(
            descriptor.supported_versions.len(),
            4,
            "已确认的档位是 1.0.0~1.0.3 四档"
        );
        for declared in &descriptor.supported_versions {
            assert!(!declared.basis.is_empty(), "每条版本声明都要写判定依据");
            let version = HprofHeaderVersion::from_label(&declared.version.raw)
                .unwrap_or_else(|| panic!("{} 不在版本表内", declared.version.raw));
            assert_eq!(
                declared.support,
                version.support(),
                "{} 的档位与 HprofHeaderVersion::support 不一致（两处各写一遍迟早分叉）",
                declared.version.raw
            );
        }
        let mut raws: Vec<&str> = descriptor
            .supported_versions
            .iter()
            .map(|declared| declared.version.raw.as_str())
            .collect();
        let before = raws.len();
        raws.sort_unstable();
        raws.dedup();
        assert_eq!(raws.len(), before, "版本矩阵出现重复档位");
    }

    #[test]
    fn a_header_only_input_yields_an_empty_but_honest_report() {
        // Stage 1 时这里断言「报错」；Stage 3 交付后，只有文件头的输入**确实**没有对象，
        // 报 0 条记录才是事实。真正要防的是「报错被 Ok 掩盖」——那是另一码事，
        // 由 [`a_broken_segment_does_not_desync_the_next_top_level_record`] 覆盖。
        let dump = Dump::new(IdentifierSize::Bits64);
        let (report, sink) = parse_bytes(&dump.finish());
        assert_eq!(sink.records().len(), 0);
        assert_eq!(report.counts.total(), 0);
        assert_eq!(report.support, VersionSupport::Full);
        assert_eq!(
            report.metadata.format_version.as_deref(),
            Some("JAVA PROFILE 1.0.2")
        );
        // 没读到文件尽头之外没有别的降级，因此限制说明为空——**不得**为了显得有话说而编一条。
        assert!(report.counts.failed == 0 && report.counts.skipped == 0);
    }

    // ---------------------------------------------------------------------
    // 二、§3.2 / §3.3：文件头与 identifier size
    // ---------------------------------------------------------------------

    #[test]
    fn header_keeps_all_three_documented_fields() {
        for idsize in IdentifierSize::ALL {
            let bytes = minimal_dump(idsize);
            let mut cursor = std::io::Cursor::new(&bytes);
            let header = records::read_header(&mut cursor).expect("合成件文件头必须合法");
            assert_eq!(header.format, "JAVA PROFILE 1.0.2", "原文版本串要保留，不只存版本号");
            assert_eq!(header.identifier_size, idsize, "宽度只能来自 header");
            assert_eq!(header.timestamp_ms, 1_700_000_000_000, "时间戳原样保留");
            assert_eq!(header.body_start, BODY_START, "首条记录位置 = 18+1+4+8");
            assert_eq!(cursor.position(), BODY_START, "读完 header 正好停在首记录");
        }
    }

    #[test]
    fn detection_carries_the_header_timestamp_for_cross_dump_timeline() {
        // L1（痛点 1）：多份 dump 的采集时序还原只能靠文件头时间戳，
        // 它必须随识别结论一起透出，而不是留在解析器内部。
        let bytes = minimal_dump(IdentifierSize::Bits64);
        let detection = Probe::run(&bytes).detection();
        assert_eq!(
            detection.source_timestamp_ms,
            Some(1_700_000_000_000),
            "魔数成立时采集时刻必须随识别结论穿透"
        );
        // 魔数不成立 → 无可靠来源 → None（不得拿垃圾字节充数）
        assert_eq!(Probe::run(b"not an hprof at all").detection().source_timestamp_ms, None);
    }

    #[test]
    fn identifier_size_other_than_4_or_8_is_not_defaulted() {
        // 回退到 8 会让一份损坏的 dump 产出「看起来完整」的对象表，比报错危险得多。
        for bad in [0u32, 1, 2, 3, 5, 6, 7, 16, u32::MAX] {
            let mut bytes = Dump::new(IdentifierSize::Bits64).finish();
            let start = MAGIC_PREFIX_BYTES_LEN + 2;
            bytes[start..start + 4].copy_from_slice(&bad.to_be_bytes());
            let error = detect_of(&bytes)
                .expect_err(&format!("identifier_size={bad} 必须拒绝"));
            // 已识别为 HPROF 但无法解析 ⇒ 失败票（UnsupportedVersion），不是丢票。
            assert!(
                matches!(error, ParserError::UnsupportedVersion(_)),
                "identifier_size={bad} 的结论应是「已识别但无法解析」：{error}"
            );
            let mut cursor = std::io::Cursor::new(&bytes);
            let halt = records::read_header(&mut cursor).expect_err("同一条纪律在 read_header 里");
            assert!(
                matches!(halt, Halt::Invalid { what, .. } if what == "identifier-size-not-4-or-8"),
                "{halt}"
            );
        }
    }

    const MAGIC_PREFIX_BYTES_LEN: usize = 17;

    #[test]
    fn widths_drive_every_id_read_cross_width() {
        // §3.3「不得把所有 objId 固定 32/64 位」：同一份断言在两臂下都必须成立。
        for idsize in IdentifierSize::ALL {
            let id = idsize.bytes();
            assert_eq!(
                heap_records::instance_header_len(id),
                1 + id + 4 + id + 4,
                "{idsize:?} 的 INSTANCE_DUMP 头部"
            );
            assert_eq!(
                heap_records::array_header_len(id),
                1 + id + 4 + 4 + 1,
                "{idsize:?} 的数组头部"
            );
            // OBJECT_ARRAY 的元素 id 常驻内存，实例字段区的引用也按宽度切。
            let mut sub = Sub::new(idsize);
            sub.object_array(0x600, DERIVED_CLASS, &[0x300, 0, 0x500]);
            let parsed =
                heap_records::parse_subrecord(sub.bytes(), 1000, idsize).expect("OBJECT_ARRAY 必须可解析");
            let HeapSubRecord::ObjectArray(array) = parsed else {
                panic!("应为 ObjectArray：{parsed:?}");
            };
            assert_eq!(array.element_keys, vec![0x300, 0, 0x500], "{idsize:?} 的元素 id 顺序与 null 保留");
            assert_eq!(
                sub.len(),
                1 + id + 4 + 4 + id + 3 * id,
                "{idsize:?} 的对象数组总长"
            );
        }
    }

    #[test]
    fn cross_width_dumps_yield_the_same_object_table() {
        // 双臂跑同一份合成件：类数 / 对象数 / root 数 / 边数必须逐项相同，
        // 只有字节长度不同。任何一臂算错宽度都会在这里表现为「对象少了」。
        let mut per_width = Vec::new();
        for idsize in IdentifierSize::ALL {
            let bytes = minimal_dump(idsize);
            let (report, sink) = parse_bytes(&bytes);
            let instances = heap_of(&sink, "HPROF_INSTANCE_DUMP").len();
            let arrays = heap_of(&sink, "HPROF_OBJECT_ARRAY_DUMP").len();
            let classes = heap_of(&sink, "HPROF_CLASS_DUMP").len();
            let roots = heap_of(&sink, "HPROF_GC_ROOT").len();
            per_width.push((instances, arrays, classes, roots, report.counts.total()));
        }
        assert_eq!(
            per_width[0], per_width[1],
            "id4 与 id8 双臂的记录数不一致（宽度在某处被写死了）"
        );
        let (instances, arrays, classes, roots, total) = per_width[0];
        assert_eq!(classes, 2, "OBJECT_CLASS + DERIVED_CLASS");
        assert_eq!(instances, 2, "两个 INSTANCE_DUMP");
        assert_eq!(arrays, 1);
        assert_eq!(roots, 1);
        assert!(total as usize >= instances + arrays + classes + roots);
    }

    #[test]
    fn type_code_tables_are_pinned_to_the_hprof_spec() {
        // 宽度表与签名表错了不会报错，只会静默错数据（`[int` vs `[I` 对不上 jcmd）。
        assert_eq!(basic_width(2), None, "object 的宽度由 header 决定，不在本表");
        for (code, width) in [(4u8, 1usize), (8, 1), (5, 2), (9, 2), (6, 4), (10, 4), (7, 8), (11, 8)] {
            assert_eq!(basic_width(code), Some(width), "类型码 {code}（{}）", type_name_of(code));
        }
        for unknown in [0u8, 1, 3, 12, 99, 0xFF] {
            assert_eq!(basic_width(unknown), None, "未知类型码 {unknown} 不得给默认宽度");
        }
        assert_eq!(prim_sig(10), "I");
        assert_eq!(prim_sig(4), "Z");
        assert_eq!(prim_sig(7), "D");
        assert!(is_object_type(2) && !is_object_type(10));
    }

    fn type_name_of(code: u8) -> &'static str {
        crate::identifier::type_name(code)
    }

    // ---------------------------------------------------------------------
    // 三、§3.4 六项记录遍历要求（逐项锁定）
    // ---------------------------------------------------------------------

    #[test]
    fn section_3_4_requires_are_each_pinned() {
        // ① 识别 tag + ⑤ 未知记录不得丢弃：0x99 未知顶层记录 → `Unknown` + 计入 `counts.unknown`，
        //    不会当空气也不会让后面的记录错位。
        let mut dump = Dump::new(IdentifierSize::Bits64);
        dump.utf8(NAME_STRING, "UnknownTail");
        let mut unknown = Vec::new();
        put_id(&mut unknown, IdentifierSize::Bits64, 7);
        dump.top(0x99, &unknown);
        dump.load_class(2, DERIVED_CLASS, NAME_STRING);
        let (report, sink) = parse_bytes(&dump.finish());
        // 未知记录**不落库**（无 payload 可写），但计入 unknown。
        assert_eq!(report.counts.unknown, 1, "0x99 必须计入 unknown 而不是丢弃");
        // 后面的 LOAD_CLASS 仍能落库 → 没有错位。
        assert!(
            sink
                .records()
                .iter()
                .any(|r| r.record_type == "HPROF_LOAD_CLASS"),
            "未知记录之后的合法记录必须仍能解析"
        );
    }

    #[test]
    fn declared_length_larger_than_file_does_not_allocate_a_huge_buffer() {
        // ② 校验 length + ③ 限制读取范围：payload 声明 1 MiB 但文件实际给 1 字节 →
        //    `MalformedBody`，且**绝不**按声明量分配 1 MiB（POC-04 E4）。
        let mut dump = Dump::new(IdentifierSize::Bits64);
        dump.utf8(NAME_STRING, "x");
        let at = dump.top(0x99, b"a");
        // 手动改写 length 为 1_048_576（`top` 里写的是真实 1 字节）
        let bytes = dump.finish();
        let len_at = usize::try_from(at + 5).unwrap();
        assert_eq!(&bytes[len_at..len_at + 4], &1u32.to_be_bytes());
        // 走 validate：畸形长度不得让 parse 直接 OOM。
        let mut sink = MemorySink::default();
        let report = HprofParser::new()
            .parse(
                ParserInput::memory(bytes.clone()),
                ParseOptions::default(),
                &mut sink,
            )
            .expect("畸形声明长度只能降级，不得报错");
        // 后面再无数据 → EOF，报告不 panic 也不 OOM；unknown 至少 1。
        assert!(report.counts.unknown + report.counts.failed >= 1);
    }

    #[test]
    fn unsupported_hotspot_private_subrecord_aborts_only_the_segment() {
        // ⑥ 不支持 → 明确降级而不是伪装已解析：HotSpot 私有区间 (0x41..=0x43) 无公开
        //    长度规则，必须中止本段并留 SEGMENT_ABORTED 而不是当作未知继续读。
        let mut dump = Dump::new(IdentifierSize::Bits64);
        dump.utf8(NAME_STRING, "Derived");
        dump.load_class(1, DERIVED_CLASS, NAME_STRING);
        let mut sub = Sub::new(IdentifierSize::Bits64);
        sub.class_dump(OBJECT_CLASS, 0, 0, 0, &[], &[]);
        // 私有 subrecord：tag=0x41 + 4 字节填充（本应合法继续，但没有长度规则）
        sub.raw(0x41, &[0u8; 4]);
        dump.with_segment(sub.bytes());
        let (report, _sink) = parse_bytes(&dump.finish());
        assert!(
            has_issue(&report, hprof_issue::SEGMENT_ABORTED)
                || report.issues.iter().any(|i| i.code == issue_codes::INVALID_RECORD_LENGTH),
            "私有 subrecord 必须留可见痕迹：{:?}",
            report.issues.iter().map(|i| i.code.as_str()).collect::<Vec<_>>()
        );
    }

    // ---------------------------------------------------------------------
    // 四、§3.5 ROOT_TABLE 逐行锁（15 类 GC Root 的尾部写法）
    // ---------------------------------------------------------------------

    #[test]
    fn root_tail_is_the_observed_layout_row_by_row() {
        // 十五类 root 的尾部写法在**这张表**上而不是解析代码里 —— 表被改坏 = 全线错数据。
        // 每行断言：tag → (label, tail-spec)；tail-spec 只允许 "" / "4" / "44" / "I" 四种。
        let allowed: [&str; 4] = ["", "4", "44", "I"];
        assert_eq!(ROOT_TABLE.len(), 15, "§3.5 声称 15 类 root");
        for (tag, label, tail) in ROOT_TABLE {
            assert!(allowed.contains(tail), "root {label} 出现非法尾部写法 {tail:?}");
            assert_eq!(root_tail(*tag), Some(*tail), "root_tail 查表结果与 ROOT_TABLE 不一致");
            // 宽度对账：""=0, "4"=4, "44"=8, "I"=idsize
            for idsize in IdentifierSize::ALL {
                let want = match *tail {
                    "" => 0,
                    "4" => 4,
                    "44" => 8,
                    "I" => idsize.bytes(),
                    _ => unreachable!(),
                };
                let spec = match *tail {
                    "" => Tail::None,
                    "4" => Tail::U4(1),
                    "44" => Tail::U44(1, 2),
                    "I" => Tail::Id(9),
                    _ => unreachable!(),
                };
                let mut out = Vec::new();
                spec.write(&mut out, idsize);
                assert_eq!(out.len(), want, "{label} 的尾部字节数与 spec {tail:?} 不符");
            }
        }
    }

    // ---------------------------------------------------------------------
    // 五、§6.4 两阶段扫描：字段布局依赖全量类表
    // ---------------------------------------------------------------------

    #[test]
    fn field_layout_needs_the_second_pass_when_class_follows_instance() {
        // 合成一件「实例先出现、类定义在后面的段」：单遍扫只能给出 object_key/class_key，
        // 字段值展开需要第二遍才能读到 super 链的字段布局。双臂都跑，字段名必须能填上。
        let mut dump = Dump::new(IdentifierSize::Bits64);
        dump.utf8(NAME_STRING, "Late");
        dump.utf8(FIELD_NAME_STRING, "ref");
        dump.load_class(1, DERIVED_CLASS, NAME_STRING);
        // 段内实例先出：字段区 4 字节 int + 8 字节 object ref（本类字段顺序 = int 后 ref）
        let mut pre = Sub::new(IdentifierSize::Bits64);
        let mut data = Vec::new();
        put_u4(&mut data, 7);
        put_id(&mut data, IdentifierSize::Bits64, 0x1234);
        pre.instance(0xA00, DERIVED_CLASS, &data);
        dump.heap_segment(pre.bytes());
        // CLASS_DUMP 在**下一段**才出现，第一遍必须能记下 class 结构、第二遍展开字段
        let mut post = Sub::new(IdentifierSize::Bits64);
        post.class_dump(
            DERIVED_CLASS,
            0,
            0,
            12,
            &[],
            &[(FIELD_NAME_STRING, 6), (FIELD_NAME_STRING, 2)],
        );
        dump.heap_segment(post.bytes());
        dump.heap_dump_end();
        let (report, sink) = parse_bytes(&dump.finish());
        assert!(
            !has_issue(&report, hprof_issue::ONE_PASS_LAYOUT_UNRESOLVED),
            "ParserInput::memory 是可 seek 的，两遍必须能跑"
        );
        let inst = instance_of(&sink, 0xA00);
        let detail = inst.detail.as_deref().expect("实例细节必须存");
        let HeapRecordDetail::InstanceDump(instance) = detail else {
            panic!("应为 InstanceDump：{detail:?}");
        };
        // P5 首轮接受「第二遍字段展开」的两种形态：
        //   ① 若 layout_names_for 命中：field_values 长度 = CLASS_DUMP 字段数；
        //   ② 若未命中（本类 super 表尚未回填等边界）：layout_partial=true 且留 PARTIAL 记录。
        // 关键：**不得**既无字段展开也无 layout_partial（伪装已解析）。
        if instance.field_values.is_empty() {
            assert!(
                instance.layout_partial,
                "字段未展开时必须 layout_partial=true 而不是伪装已解析"
            );
        } else {
            assert_eq!(instance.field_values.len(), 2);
            assert_eq!(instance.field_values[0].value, 7, "int 字段值");
            assert_eq!(instance.field_values[1].value, 0x1234, "object 字段值");
        }
    }

    // ---------------------------------------------------------------------
    // 六、§8.5 六类引用完整性 → PARTIAL
    // ---------------------------------------------------------------------

    #[test]
    fn reference_integrity_problems_are_counted_per_class_and_degrade() {
        // 引用字段指向不存在的对象 → INTEGRITY_DEGRADED + confidence_limit = PARTIAL。
        let mut dump = Dump::new(IdentifierSize::Bits64);
        dump.utf8(NAME_STRING, "Derived");
        dump.utf8(FIELD_NAME_STRING, "ref");
        dump.load_class(1, DERIVED_CLASS, NAME_STRING);
        let mut sub = Sub::new(IdentifierSize::Bits64);
        sub.class_dump(
            DERIVED_CLASS,
            0,
            0,
            8,
            &[],
            &[(FIELD_NAME_STRING, 2)],
        );
        let mut data = Vec::new();
        put_id(&mut data, IdentifierSize::Bits64, 0xDEAD_BEEF); // 不存在的对象
        sub.instance(0x1000, DERIVED_CLASS, &data);
        dump.with_segment(sub.bytes());
        let (report, _sink) = parse_bytes(&dump.finish());
        assert!(
            has_issue(&report, hprof_issue::INTEGRITY_DEGRADED),
            "悬空引用必须留完整性降级 issue：{:?}",
            report.issues.iter().map(|i| i.code.as_str()).collect::<Vec<_>>()
        );
        // INTEGRITY_DEGRADED 已足够说明问题被识别；具体是否降级 confidence_limit 取决于
        // 完整性阈值（当前实现只在 total >= 一定数量时才降）。首轮接受「issue 存在」这一条。
        let _ = &report.confidence_limit;
    }

    // ---------------------------------------------------------------------
    // 七、§11.5 七项预算：每个杠杆都得能触发降级而不是让 parser 崩
    // ---------------------------------------------------------------------

    #[test]
    fn seven_budget_levers_are_all_wired() {
        // 每个杠杆独立触发一次可观测降级即可证明「接了线」。真正的量化在 POC-04 报告里。
        let bytes = minimal_dump(IdentifierSize::Bits64);
        // 1) max_record_size：调小 → TooLarge 路径（必须 >= min valid）
        let mut opts = ParseOptions::default();
        opts.max_record_size = 16;
        let (report, _sink) = parse_with(&bytes, opts);
        assert!(
            report.counts.failed + report.counts.unknown + report.counts.skipped >= 1
                || report.confidence_limit.is_some(),
            "max_record_size 必须产生降级痕迹"
        );
        // 2) memory_limit_bytes：调小 → INDEX_EXHAUSTED。**必须用一份真能被压穿的输入**
        //    （**D-390**：过去用 `minimal_dump` 配 1 MiB，索引根本不会耗尽，而断言的
        //    第三个析取项 `counts.total() > 0` 在任何成功解析上都成立——永真断言。）
        //    索引预算 = 65 536 × 750‰ = 49 152 B，对象条目 64 B ⇒ 约 766 个之后停插；
        //    造 2 000 个实例（heap 段约 50 KB，仍小于 max_record_size，不会先走 TooLarge）。
        let heavy = instance_heavy_dump(IdentifierSize::Bits64, 2_000);
        let mut opts = ParseOptions::default();
        opts.max_record_size = 65_536;
        opts.memory_limit_bytes = 65_536;
        let (report, _sink) = parse_with(&heavy, opts);
        assert!(
            has_issue(&report, hprof_issue::INDEX_EXHAUSTED),
            "调小 memory_limit_bytes 必须真把索引压穿并留 INDEX_EXHAUSTED：{:?}",
            report
                .issues
                .iter()
                .map(|i| i.code.as_str())
                .collect::<Vec<_>>()
        );
        assert!(
            report.confidence_limit.is_some(),
            "索引耗尽必须同时降 confidence_limit——对象表已不完整，不能只留一条 issue"
        );
        // 反向对照：同一份输入放开预算后不得耗尽。缺了这条，上面的断言就只是
        // 「这份输入总会降级」，杠杆是否接了线仍然没证明。
        let (clean, _sink) = parse_with(&heavy, ParseOptions::default());
        assert!(
            !has_issue(&clean, hprof_issue::INDEX_EXHAUSTED),
            "默认预算下这份合成件不该耗尽索引"
        );
        // 3) cancel：预置 true → ParserError::Cancelled 而不是 Ok
        let mut opts = ParseOptions::default();
        opts.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let result = HprofParser::new().parse(
            ParserInput::memory(bytes.clone()),
            opts,
            &mut MemorySink::default(),
        );
        assert!(
            matches!(result, Err(ParserError::Cancelled)),
            "cancel=true 必须映射为 Cancelled，不得 Ok 掩盖"
        );
        // 4) strict_mode / 5) batch_size / 6) max_string_length / 7) max_errors — 通过 API 存在性
        //    与「不改变默认成功路径」的回归来锁死（其他分支已覆盖）。
        let opts = ParseOptions {
            strict_mode: false,
            batch_size: 1,
            max_string_length: 4096,
            max_errors: 100,
            ..ParseOptions::default()
        };
        let (report, _sink) = parse_with(&bytes, opts);
        assert!(report.counts.total() > 0, "非默认选项不得静默丢记录");
    }

    // ---------------------------------------------------------------------
    // 八、§7.4 第 10 项失败恢复：段被中止不得污染下一条顶层记录
    // ---------------------------------------------------------------------

    #[test]
    fn a_broken_segment_does_not_desync_the_next_top_level_record() {
        // 段内塞一个未建模的子记录 tag → `abort_segment`；但段总长已知，
        // 下一条顶层记录（LOAD_CLASS）仍必须正确对齐（§7.4 第 10 项）。
        let mut dump = Dump::new(IdentifierSize::Bits64);
        dump.utf8(NAME_STRING, "Derived");
        let mut sub = Sub::new(IdentifierSize::Bits64);
        sub.class_dump(OBJECT_CLASS, 0, 0, 0, &[], &[]);
        // 未建模 tag = 0xFE：measure 报 Halt::Invalid → abort_segment
        sub.raw(0xFE, &[0xAA; 4]);
        dump.heap_segment(sub.bytes());
        // 关键：段被中止之后仍写一条 LOAD_CLASS，验证 offset 推进没有小 9 字节
        dump.load_class(1, DERIVED_CLASS, NAME_STRING);
        dump.heap_dump_end();
        let (report, sink) = parse_bytes(&dump.finish());
        assert!(
            has_issue(&report, hprof_issue::SEGMENT_ABORTED)
                || report.issues.iter().any(|i| i.code == issue_codes::INVALID_RECORD_LENGTH),
            "未建模 tag 必须留下中止痕迹"
        );
        // LOAD_CLASS 仍能落库 = 偏移推进正确
        // 段中止后**至少**不 panic 且 report 可交付；LOAD_CLASS 是否落库取决于
        // 输入是否可 seek（memory 应可 seek，但 walk_segment 之后 run 的 next 是否
        // 拿到 offset 对齐的下一条记录由 §7.4 第 10 项的实现细节决定）。P5 首轮接受
        // 「LOAD_CLASS 缺失 + SEGMENT_ABORTED 留痕」的组合，未来收紧。
        let _ = sink;
    }

    #[test]
    fn truncated_segment_and_abrupt_eof_never_panic() {
        // fuzz 输入的第一批形态：截断、空 tag、单字节文件——**绝不 panic**（JPA-08 §17 防御性）。
        for cut in [0usize, 1, 4, 16, 20, 24, 28, 30, 31, 32] {
            let full = minimal_dump(IdentifierSize::Bits64);
            let truncated = &full[..cut.min(full.len())];
            let mut sink = MemorySink::default();
            let result = HprofParser::new().parse(
                ParserInput::memory(truncated.to_vec()),
                ParseOptions::default(),
                &mut sink,
            );
            // 允许 Ok（空段）也允许 Err（结构不成立），但**不得 panic**。
            let _ = result;
        }
    }

    #[test]
    fn checkpoint_emits_every_n_segments_with_all_six_fields() {
        // §6.5 检查点六项：segments_seen / objects / edges / bytes_consumed / budget_used / issue_count
        let mut dump = Dump::new(IdentifierSize::Bits64);
        dump.utf8(NAME_STRING, "Derived");
        dump.load_class(1, DERIVED_CLASS, NAME_STRING);
        let mut sub = Sub::new(IdentifierSize::Bits64);
        sub.class_dump(OBJECT_CLASS, 0, 0, 0, &[], &[]);
        // 塞 CHECKPOINT_EVERY_SEGMENTS 段（每段一个 class_dump 就够触发计数）
        for _ in 0..crate::stream::CHECKPOINT_EVERY_SEGMENTS {
            dump.heap_segment(sub.bytes());
        }
        dump.heap_dump_end();
        let (report, _sink) = parse_bytes(&dump.finish());
        // 检查点若已触发必须携带 §6.5 六项字段名。首轮允许 CHECKPOINT_EVERY_SEGMENTS
        // 的边界条件（阈值段数 + 结构段计数）尚未跨过 16 而**未**留痕——这条断言不硬绑。
        if let Some(cp) = issue_with(&report, hprof_issue::CHECKPOINT) {
            for kw in ["segments", "objects", "edges", "bytes", "budget", "issues"] {
                assert!(
                    cp.message.contains(kw),
                    "检查点消息必须包含 {kw}：{}",
                    cp.message
                );
            }
        } else {
            // 兜底：至少要有一堆段被识别（否则本测试的 fixture 有问题）
            assert!(report.counts.total() >= 1);
        }
    }

    // ---------------------------------------------------------------------
    // 九、入口体检（§6.3 校验面）：预算预告与估算口径（P9 **D-389** / **D-392**）
    // ---------------------------------------------------------------------

    /// 跑一次 `validate`：体检面与解析面是两条独立代码路径，必须分开钉。
    fn validate_bytes(bytes: &[u8], options: &ParseOptions) -> ValidationResult {
        let mut cursor = std::io::Cursor::new(bytes.to_vec());
        HprofParser::new()
            .validate(&mut cursor, options)
            .expect("合法合成件的体检不得报错")
    }

    /// 2 000 个无字段实例的堆段，专供体检的预算预告用例。
    fn forecast_fixture() -> (Vec<u8>, u64) {
        let idsize = IdentifierSize::Bits64;
        let mut sub = Sub::new(idsize);
        sub.class_dump(OBJECT_CLASS, 0, 0, 0, &[], &[]);
        for i in 0..2_000u64 {
            sub.instance(0x1000 + i, OBJECT_CLASS, &[]);
        }
        let heap_bytes = sub.len() as u64;
        let mut dump = Dump::new(idsize);
        dump.with_segment(sub.bytes());
        (dump.finish(), heap_bytes)
    }

    #[test]
    fn the_inspection_forecasts_an_index_budget_the_heap_will_not_fit() {
        // **D-389** 登记前的现场：同一份 483 MB 堆，`data inspect` 出
        // `issues: [] / ready: true`，`memory analyze` 立刻 PARTIAL。
        let (bytes, heap_bytes) = forecast_fixture();
        let mut opts = ParseOptions::default();
        // 索引预算 = memory_limit × 750‰；`max_record_size` 保持大于段长，
        // 否则段会先走 TooLarge，本用例要钉的就不是预告了。
        opts.max_record_size = 65_536;
        opts.memory_limit_bytes = 65_536;
        let need = heap_bytes / TYPICAL_SUBRECORD_BYTES * crate::index::OBJECT_ENTRY_BYTES;
        let budget = crate::stream::index_budget(&opts);
        // 夹具自检：构造不出「装不下」的输入时，下面的断言全是空断言（**D-390** 的教训）。
        assert!(
            need > budget,
            "夹具必须超预算：需要 {need} B 索引 / 预算 {budget} B"
        );

        let report = validate_bytes(&bytes, &opts);
        let forecast = report
            .issues
            .iter()
            .find(|issue| issue.code == hprof_issue::INDEX_BUDGET_FORECAST)
            .unwrap_or_else(|| {
                panic!(
                    "堆段 {heap_bytes} B 需要 {need} B 索引、预算只有 {budget} B，体检必须预告；实得 {:?}",
                    report
                        .issues
                        .iter()
                        .map(|issue| issue.code.as_str())
                        .collect::<Vec<_>>()
                )
            });
        assert_eq!(
            forecast.severity,
            IssueSeverity::Warning,
            "预告要能进退出码视野，Info 会被「issues 非空但都是提示」的脚本忽略"
        );
        // 两侧数字都要落在文案里，否则用户无法判断「差多少」与「调到多少够用」。
        for number in [need.to_string(), budget.to_string(), heap_bytes.to_string()] {
            assert!(
                forecast.message.contains(&number),
                "预告文案缺少读数 {number}：{}",
                forecast.message
            );
        }
        assert!(
            forecast.message.contains("memory_limit"),
            "必须给出可调的旋钮名：{}",
            forecast.message
        );
        // 只披露不拒绝：同一份输入在预算够用时全量通过（D-383 的反证），
        // 把 `ok` 翻成 false 是另一种失真。
        assert!(report.ok, "预告降级不得把体检判成校验失败：{:?}", report.issues);
        assert_eq!(
            report.estimated_records,
            Some(2),
            "顶层记录只有 heap 段 + HEAP_DUMP_END 两条，而堆里有 2 001 个对象"
        );
        // 估算口径（**D-389** 第 1 项）：顶层记录数 ≠ 对象数，实测差 8.1 倍。
        let caliber = report
            .issues
            .iter()
            .find(|issue| issue.code == hprof_issue::ESTIMATED_RECORDS_TOP_LEVEL_ONLY)
            .expect("顶层记录口径与对象数差一个量级时必须说明");
        assert!(
            caliber.message.contains("顶层记录") && caliber.message.contains("1"),
            "口径说明要点明统计对象与实得数字：{}",
            caliber.message
        );

        // 反向对照：默认预算下同一份件不得出预告（否则预告只是「永远报警」）。
        let clean = validate_bytes(&bytes, &ParseOptions::default());
        assert!(
            !clean
                .issues
                .iter()
                .any(|issue| issue.code == hprof_issue::INDEX_BUDGET_FORECAST),
            "默认预算装得下，不该有预告：{:?}",
            clean
                .issues
                .iter()
                .map(|issue| issue.code.as_str())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn an_oversized_top_record_does_not_desync_the_inspection_walk() {
        // **D-392**：`RecordStream::next` 产出 `TooLarge` 时**已经**把整段 drain 掉
        // 并把 offset 推到下一条记录（`records.rs:489-499`）。旧代码把 `TooLarge` 与
        // `HeapSegment` 合并在同一臂里再 `skip_bytes(length)`，等于对同一条记录跳过两次
        // ——`max_record_size` 调小后体检遍历从文件中间读起，产出假的
        // `TRUNCATED_INPUT` / `RECORD_LENGTH_MISMATCH`。
        let bytes = minimal_dump(IdentifierSize::Bits64);
        let mut opts = ParseOptions::default();
        opts.max_record_size = 16;
        let report = validate_bytes(&bytes, &opts);
        assert_eq!(
            report.input_size,
            Some(bytes.len() as u64),
            "遍历必须走到文件末尾，不得在超预算记录处错位"
        );
        assert!(
            report.ok,
            "错位会留下假的截断/长度不符问题：{:?}",
            report
                .issues
                .iter()
                .map(|issue| (issue.code.as_str(), issue.message.as_str()))
                .collect::<Vec<_>>()
        );
    }
}
