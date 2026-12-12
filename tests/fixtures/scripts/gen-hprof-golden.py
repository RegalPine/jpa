#!/usr/bin/env python3
#
# gen-hprof-golden.py —— 由采集事实生成 HPROF 的期望结果表与样本元数据
#
# 为什么必须有这个生成器而不是人手写 YAML：
#   P4 §5.3 的第五类教训是「登记表写的数字与文件实测不一致」。这里的每一个数字
#   都从 `tests/fixtures/hprof/facts.tsv` + `hprof-census.py` 的产物 + 活体
#   `jcmd GC.class_histogram` 回读，人手不可复算。改夹具 → 重跑本脚本 → 数字自洽。
#
# 产出：
#   tests/golden/memory/<GD|POC>-<mode>-<label>-<variant>.yaml   期望结果表
#   tests/fixtures/hprof/GD-P10-*/meta.yaml · GD-P11-*/meta.yaml   样本元数据
#   并打印 INDEX.csv 两行的替换建议（不自动改表——改登记表必须人工过目）。
#
# 用法：tests/fixtures/scripts/gen-hprof-golden.py [--fixtures-dir D] [--golden-dir D]
#
import argparse
import datetime
import glob
import hashlib
import os
import re
import subprocess
import sys

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
FIXTURES_DEFAULT = os.path.dirname(SCRIPT_DIR)          # tests/fixtures

# 度量名必须与 hprof-census.py 的 `name|value` 词表逐字一致（P3 D-36 教训：
# 短名/长名不匹配会让 verify.sh 的 B 类断言全判「未实现度量」而假绿）。
EXPECTED_METRICS = [
    "hprof_object_count",
    "hprof_instance_dump_count",
    "hprof_object_array_dump_count",
    "hprof_primitive_array_dump_count",
    "hprof_class_dump_count",
    "hprof_unique_class_count",
    "hprof_root_count",
    "hprof_reference_edge_count",
    "hprof_reachable_object_count",
    "hprof_unreachable_object_count",
    "hprof_identifier_size",
    "hprof_size_bytes",
    "hprof_malformed_subrecord_count",
]


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for blk in iter(lambda: fh.read(1 << 20), b""):
            h.update(blk)
    return h.hexdigest()


def read_facts(root):
    rows = []
    p = os.path.join(root, "hprof", "facts.tsv")
    with open(p, encoding="utf-8") as fh:
        head = fh.readline().rstrip("\n").split("\t")
        for line in fh:
            vals = line.rstrip("\n").split("\t")
            if len(vals) == len(head):
                rows.append(dict(zip(head, vals)))
    return rows


def read_metrics(path):
    out = {}
    if not os.path.exists(path):
        return out
    with open(path, encoding="utf-8") as fh:
        for line in fh:
            if "|" not in line:
                continue
            k, v = line.rstrip("\n").split("|", 1)
            out[k] = v
    return out


def read_census_histogram(path, limit):
    """census 的 `instances | bytes | class` 三列表。"""
    rows = []
    if not os.path.exists(path):
        return rows
    with open(path, encoding="utf-8") as fh:
        for line in fh:
            if line.count("|") != 2:
                continue
            a, b, c = [x.strip() for x in line.split("|")]
            if not a.isdigit():
                continue
            rows.append({"class": c, "instances": int(a), "bytes": int(b)})
    return rows[:limit]


def read_jcmd_histogram(path, limit):
    """`jcmd GC.class_histogram` 原文 → {class: (instances, bytes)}。

    行形状 `  12:  4681  112344  MemoryWorkload$TreeNode (java.base@21.0.13.1)`；
    括号里是 module，不是类名的一部分，必须剥掉再比。
    """
    out = {}
    if not os.path.exists(path):
        return out
    pat = re.compile(r"^\s*\d+:\s+(\d+)\s+(\d+)\s+(.+?)(?:\s+\([^)]*\))?\s*$")
    with open(path, encoding="utf-8") as fh:
        for line in fh:
            m = pat.match(line)
            if not m:
                continue
            out[m.group(3).replace("/", ".")] = (int(m.group(1)), int(m.group(2)))
    return dict(sorted(out.items(), key=lambda kv: -kv[1][0])[:limit])


def read_workload(path):
    out = {}
    if not os.path.exists(path):
        return out
    with open(path, encoding="utf-8") as fh:
        for line in fh:
            if not line.startswith("WORKLOAD|"):
                continue
            for tok in line.strip().split("|")[1:]:
                if "=" in tok:
                    k, v = tok.split("=", 1)
                    out[k] = int(v) if v.isdigit() else v
    return out


def read_arrays_split(path):
    """`hprof-census.py --arrays-split` 的 `class | total | reachable | unreachable` 行。"""
    out = {}
    if not os.path.exists(path):
        return out
    with open(path, encoding="utf-8") as fh:
        for line in fh:
            if line.count("|") != 3:
                continue
            cells = [x.strip() for x in line.split("|")]
            if not all(c.isdigit() for c in cells[1:]):
                continue
            out[cells[0]] = {"total": int(cells[1]), "reachable": int(cells[2]),
                             "unreachable": int(cells[3])}
    return out


def norm_census_class(name):
    return name.replace("/", ".")


def compare_live_oracle(census_hist, jcmd_hist, arrays=None):
    """第 ③ 臂：只比 **实例数**。字节数两臂口径不等价（jcmd 按真实 Klass 大小，
    census 按 align8(12|16 + payload) 估计），拿字节数比会得出假失败。"""
    if not jcmd_hist:
        return None
    matched = 0
    mismatch = []
    absent = 0
    for cls, (inst, _b) in sorted(jcmd_hist.items(), key=lambda kv: -kv[1][0]):
        got = None
        for row in census_hist:
            if norm_census_class(row["class"]) == cls:
                got = row["instances"]
                break
        if got is None:
            absent += 1
        elif got == inst:
            matched += 1
        else:
            item = {"class": cls, "jcmd_instances": inst,
                    "census_instances": got}
            # 能把差异归因到具体口径就必须归因，只写「1 处不一致」等于把
            # 可解释的口径差留给下一轮当解析缺陷查（本轮实测教训）。
            key = cls.replace(".", "/")
            if arrays and key in arrays:
                a = arrays[key]
                item["file_total"] = a["total"]
                item["file_root_reachable"] = a["reachable"]
                item["file_root_unreachable"] = a["unreachable"]
            mismatch.append(item)
    res = {"oracle": "jcmd GC.class_histogram (HotSpot 自带, 厂商级实现)",
           "compared_classes": len(jcmd_hist),
           "matched_instances": matched,
           "mismatched_instances": len(mismatch),
           "not_in_census_topn": absent,
           "details": mismatch,
           "byte_columns_comparable": False,
           "byte_caveat": ("jcmd 的 #bytes 用真实 Klass 实例大小，census 用 "
                           "align8(头 + payload) 估计口径；两者不等价，"
                           "本表只断言实例数（裁定 §2 第 ③ 臂的边界）。")}
    if arrays:
        res["arrays_split"] = arrays
    return res


# `[I` 单点差异的归因（三条实测证据，见 tests/fixtures/hprof/probe-histogram-{pair,cds}/）。
# 写成常量而不是注释：报告与 POC 结论要直接引用它，散在 prose 里会被下一轮丢掉。
CDS_ATTRIBUTION = {
    "affected_class": "[I",
    "conclusion": ("不是解析缺陷：差异来自 CDS 归档堆。GC.heap_dump 会把 archive "
                   "region 的对象一并写入 HPROF，而 GC.class_histogram 的堆遍历不计"
                   "归档对象，所以两者在 int[] 上必然不等。"),
    "evidence": [
        "同 JVM 同序对照：census(-all 文件) [I 2943 vs jcmd GC.class_histogram -all 2928"
        "（差 15，命令间隔抖动）；census(default 文件) 1915 vs jcmd live 1134（差 781）",
        "逐对象拆分：GD-P10 default 文件的 [I 共 1915 个、id 全部唯一，其中文件根可达"
        "546 / 根不可达 1369 —— 1134 既不等于 1915 也不等于 546，故『可达性口径』解释不了",
        "判据实验：同一负载加 -Xshare:off 重跑，[I 由 1915 降到 202，且 census 根可达 198"
        "== jcmd live 198（精确相等）；对象总数 45264 → 31407",
    ],
    "rule": ("以后凡用 jcmd 直方图做活体对照，两侧必须同 CDS 设置（-Xshare:off）或"
             "把基本类型数组行排除在逐数字断言之外；不得把该差异记成 parser 缺陷。"),
    "artifacts": [
        "tests/fixtures/hprof/probe-histogram-pair/raw/",
        "tests/fixtures/hprof/probe-histogram-cds/raw/",
        "tests/fixtures/scripts/probe-histogram-pair.sh",
        "tests/fixtures/scripts/probe-histogram-cds.sh",
    ],
}


def dir_for(mode):
    return {"h0": "GD-P10-jdk21-macos-aarch64-small",
            "h1": "GD-P11-jdk21-macos-aarch64-medium"}.get(
        mode, "POC-04-scale-" + mode)


def fixture_id(mode):
    return {"h0": "GD-P10", "h1": "GD-P11"}.get(mode, f"POC-04-scale-{mode}")


def _key_safe(k):
    """裸键是否合法：不含 flow/indicator 字符、不以特殊符号开头、无首尾空白。"""
    s = str(k)
    return bool(s) and s == s.strip() and not re.search(r"[:#\[\]{}&*!|>'\",%@`]", s) \
        and s[0] not in "-?" and s.lower() not in ("true", "false", "null", "yes", "no")


def q(v, indent, out):
    out.append(v)


def emit(out, depth, text):
    out.append("  " * depth + text)


def ydump(d, indent=0):
    """极简 YAML 输出（只用标准库；值只支持标量与 list[dict]）。"""
    lines = []
    pad = "  " * indent
    for k, v in d.items():
        # 键也要按 YAML 规则判断引号：数组行名 `[I` 不quote 时，YAML 会把行首的
        # `[` 当 flow sequence 开闭，整份 golden 直接 ParserError。
        # 但**不得无脑全 quote**：verify.sh 的 meta_get 是 awk `^key:` 匹配，
        # 给键加引号会让 A 类读不到 file/sha256 而误报缺失。
        key = k if _key_safe(k) else scalar(k)
        if isinstance(v, dict):
            if not v:
                lines.append(f"{pad}{key}: {{}}")
                continue
            lines.append(f"{pad}{key}:")
            lines.extend(ydump(v, indent + 1))
        elif isinstance(v, list):
            if not v:
                lines.append(f"{pad}{key}: []")
            elif all(isinstance(x, dict) for x in v):
                lines.append(f"{pad}{key}:")
                for item in v:
                    first = True
                    for kk, vv in item.items():
                        prefix = f"{pad}- " if first else f"{pad}  "
                        lines.append(f"{prefix}{kk if _key_safe(kk) else scalar(kk)}: {scalar(vv)}")
                        first = False
            else:
                lines.append(f"{pad}{key}:")
                for x in v:
                    lines.append(f"{pad}- {scalar(x)}")
        else:
            lines.append(f"{pad}{key}: {scalar(v)}")
    return lines


def scalar(v):
    if v is None:
        return "null"
    if isinstance(v, bool):
        return "true" if v else "false"
    if isinstance(v, int):
        return str(v)
    s = str(v)
    if s == "" or re.search(r"[:#\[\]{}&*!|>'\"%@`]", s) or s != s.strip():
        return '"' + s.replace('"', '\\"') + '"'
    return s


def build_golden(root, refdir, mode, row, committed, top_n):
    fdir = os.path.join(root, "hprof", dir_for(mode), "raw")
    label, variant = row["jdk"], row["dump"]
    stem = f"census-{label}-{variant}"
    metrics = read_metrics(os.path.join(fdir, stem + "-metrics.txt"))
    hist = read_census_histogram(os.path.join(fdir, stem + "-histogram.txt"), top_n * 4)
    jcmd = read_jcmd_histogram(os.path.join(fdir, f"class-histogram-{label}.txt"), top_n * 4)
    workload = read_workload(os.path.join(fdir, f"workload-summary-{label}.txt"))
    dump = os.path.join(fdir, f"heap-{label}-{variant}.hprof")

    ref_tag = f"{mode}-{label}-{variant}"
    ref = read_metrics(os.path.join(refdir, f"POC-09-ref-{ref_tag}.txt"))
    arrays = read_arrays_split(os.path.join(fdir, f"arrays-split-{label}-{variant}.txt"))
    rss = None
    tp = os.path.join(refdir, f"POC-09-ref-{ref_tag}.time.txt")
    if os.path.exists(tp):
        for line in open(tp, encoding="utf-8"):
            if "maximum resident set size" in line:
                rss = int(line.split()[0])
                break

    g = {}
    g["id"] = fixture_id(mode)
    g["scale_tier"] = mode
    g["jdk_label"] = label
    g["dump_variant"] = variant
    g["type"] = "DS-HPROF"
    g["scenario"] = "baseline" if mode in ("h0", "h1") else "scale"
    g["hprof_file"] = os.path.relpath(dump, os.path.dirname(root))
    g["committed"] = bool(committed)
    g["regenerate"] = ("tests/fixtures/scripts/collect-hprof.sh " + mode
                       if not committed else "已入库（本文件随仓库版本化）")
    g["size_bytes"] = int(row["bytes"])
    g["sha256"] = row["sha256"]
    g["identifier_size"] = int(row["identifier_size"])
    # JPA-08-004 §6.1 / POC-04 §7.3：逐档记录四维，不接受只用文件大小。
    g["four_dimensions"] = {
        "object_count": int(row["objects"]),
        "reference_edge_count": int(row["edges"]),
        "file_size_bytes": int(row["bytes"]),
        "gc_root_record_count": int(row["roots"]),
    }
    g["structure"] = {
        "instances": int(metrics.get("hprof_instance_dump_count", 0)),
        "object_arrays": int(metrics.get("hprof_object_array_dump_count", 0)),
        "primitive_arrays": int(metrics.get("hprof_primitive_array_dump_count", 0)),
        "class_dumps": int(metrics.get("hprof_class_dump_count", 0)),
        "unique_classes": int(metrics.get("hprof_unique_class_count", 0)),
        "class_loaders": int(metrics.get("hprof_class_loader_count", 0)),
        "heap_dump_segments": int(metrics.get("hprof_heap_dump_segment_count", 0)),
        "dangling_references": int(metrics.get("hprof_dangling_reference_count", 0)),
        "unknown_records": int(metrics.get("hprof_unknown_record_count", 0)),
        "malformed_records": int(metrics.get("hprof_malformed_record_count", 0)),
        "degraded": int(metrics.get("hprof_degraded", 0)),
    }
    # 注意排除 hprof_root_count 本身：它同样满足 startswith/endswith，
    # 早先切出来的键是空串，YAML 里就是一个 `: 989` 的非法行。
    g["roots_by_type"] = {
        k[len("hprof_root_"):-len("_count")]: int(v)
        for k, v in metrics.items()
        if k.startswith("hprof_root_") and k.endswith("_count")
        and k != "hprof_root_count"
    }
    g["edges_by_origin"] = {
        "instance_field": int(metrics.get("hprof_edge_instance_field_count", 0)),
        "object_array_element": int(metrics.get("hprof_edge_object_array_count", 0)),
        "class_static_field": int(metrics.get("hprof_edge_static_field_count", 0)),
        "class_link": int(metrics.get("hprof_edge_class_link_count", 0)),
    }
    g["shallow_bytes"] = {
        "payload_only": int(metrics.get("hprof_shallow_bytes_payload", 0)),
        "hotspot_including_header": int(metrics.get("hprof_shallow_bytes_hotspot", 0)),
        "by_kind": {
            "instance": int(metrics.get("hprof_shallow_bytes_hotspot_instance", 0)),
            "object_array": int(metrics.get("hprof_shallow_bytes_hotspot_object_array", 0)),
            "primitive_array": int(
                metrics.get("hprof_shallow_bytes_hotspot_primitive_array", 0)),
            "class_dump": int(metrics.get("hprof_shallow_bytes_hotspot_class_dump", 0)),
        },
        "accounting_caveat": ("两口径不等价：payload 只算字段/元素字节，"
                              "hotspot 另加 align8(12|16 + payload)。报告必须标注用了哪一臂。"),
    }
    if workload:
        g["workload_declared"] = dict(workload)
        g["workload_declared_caveat"] = (
            "app_objects/app_edges/unreachable_objects 是 MemoryWorkload 自报的"
            "**应用侧**构造量；解析得到的 object_count 含 JVM 内部对象，"
            "两者之差是运行时噪声，不是解析缺陷。")
    g["top_classes"] = hist[:top_n]
    if variant == "default":
        oracle = compare_live_oracle(hist, jcmd, arrays)
        if oracle:
            g["live_oracle"] = oracle
            if oracle["mismatched_instances"]:
                g["live_oracle_attribution"] = CDS_ATTRIBUTION
    if ref:
        g["arm2_python_reference"] = {
            "tool": "poc/poc-09-objectgraph/reference/dominator_ref.py",
            "object_count": int(ref.get("ref_object_count", 0)),
            "reference_edge_count": int(ref.get("ref_reference_edge_count", 0)),
            "root_record_count": int(ref.get("ref_root_record_count", 0)),
            "reachable_object_count": int(ref.get("ref_reachable_object_count", 0)),
            "unreachable_object_count": int(ref.get("ref_unreachable_object_count", 0)),
            "total_shallow_bytes": int(ref.get("ref_total_shallow_bytes", 0)),
            "retained_bytes_super_root": int(ref.get("ref_total_retained_bytes", 0)),
            "dominator_tree_edges": int(ref.get("ref_dominator_tree_edges", 0)),
            "invariants_ok": int(ref.get("ref_invariants_ok", 0)) == 1,
            "lt_vs_bruteforce": ref.get("ref_lt_vs_bruteforce", "NOT_RUN"),
            "peak_rss_bytes": rss,
            "agrees_with_arm1": (
                int(ref.get("ref_object_count", -1)) == int(row["objects"])
                and int(ref.get("ref_reference_edge_count", -1)) == int(row["edges"])
                and int(ref.get("ref_total_shallow_bytes", -1))
                == int(metrics.get("hprof_shallow_bytes_hotspot", -2))),
        }
    # 真实 dump 没有独立的支配树真值 —— 逐节点期望只在合成件上断言。
    g["per_node_truth"] = {
        "available": False,
        "reason": ("真实 heap_dump 无外部 oracle 给出逐对象 idom/retained；"
                   "本机无 Eclipse MAT / jhat（jhat 自 JDK 9 移除）。"
                   "逐节点期望值见 tests/golden/memory/synthetic-h0-id{4,8}.expected.yaml"
                   "（第 ① 臂按定义算，第 ② 臂 Python LT 逐数字对账通过）。"),
        "cross_arm_check": "arm2_python_reference 的四维 + shallow + retained 一致性",
    }
    exp = [f"{m} == {metrics[m]}" for m in EXPECTED_METRICS if m in metrics]
    exp += [f"hprof_unreachable_object_count >= {workload.get('unreachable_objects', 0)}"] \
        if workload and variant == "all" else []
    g["expected"] = None            # 占位：expected 用列表手工排尾
    body = ydump({k: v for k, v in g.items() if v is not None and k != "expected"})
    lines = [
        "# 由 tests/fixtures/scripts/gen-hprof-golden.py 生成，请勿手改。",
        "# 数字来源：tests/fixtures/hprof/facts.tsv + hprof-census.py + "
        "jcmd GC.class_histogram + dominator_ref.py",
        "# 度量名 = verify.sh 的 compute_metrics(DS-HPROF) 词表，改词表必须同步本表。",
    ]
    lines += body
    lines.append("expected:   # 由 verify.sh DS-HPROF 分支逐条求值；一条不满足即 FAIL")
    for e in exp:
        lines.append(f"  - \"{e}\"")
    return lines, metrics


def build_meta(root, mode, rows, generated_at):
    fdir = os.path.join(root, "hprof", dir_for(mode))
    prim = next(r for r in rows if r["mode"] == mode
                and r["jdk"] == "jdk21" and r["dump"] == "all")
    pfile = os.path.join(fdir, "raw", f"heap-{prim['jdk']}-{prim['dump']}.hprof")
    metrics = read_metrics(os.path.join(fdir, "raw",
                                        f"census-{prim['jdk']}-{prim['dump']}-metrics.txt"))
    committed = mode == "h0"
    d = {}
    d["id"] = fixture_id(mode)
    d["version"] = 1
    d["type"] = "DS-HPROF"
    d["scenario"] = "baseline"
    d["used_by"] = ["POC-04", "POC-09", "WP-P5-001", "WP-P5-002", "WP-P5-005",
                    "WP-P5-007", "WP-P5-008"]
    d["source"] = "self-generated"
    d["source_program"] = ("workload/MemoryWorkload.java"
                           " + scripts/collect-hprof.sh (jcmd GC.heap_dump)")
    d["source_upstream"] = None
    d["generated_at"] = generated_at
    if prim["jdk"] == "jdk21":
        d["jdk_version"] = "21.0.13.1+2"
        d["jdk_distribution"] = "Temurin"
        d["collector_version"] = "21.0.13.1"
    else:
        d["jdk_version"] = "1.8.0_202"
        d["jdk_distribution"] = "Oracle"
        d["collector_version"] = "1.8.0_202"
    d["jvm_impl"] = "HotSpot"
    d["jvm_bits"] = 64
    d["release"] = 21 if prim["jdk"] == "jdk21" else 8
    d["os_name"] = "macOS"
    d["os_version"] = "26.7.3"
    d["os_arch"] = "aarch64"
    d["cpu_model"] = "Apple M1"
    d["physical_cores"] = 8
    d["container"] = False
    d["collector"] = "jdk.JCommand GC.heap_dump"
    d["collect_command"] = ("  java -Xmx<memory> -Xms64m -cp classes MemoryWorkload "
                            "<mode> <release-file>\n"
                            "  jcmd <pid> GC.heap_dump -all raw/heap-jdk21-all.hprof\n"
                            "  jcmd <pid> GC.heap_dump raw/heap-jdk21-default.hprof\n"
                            "  jcmd <pid> GC.class_histogram > raw/class-histogram-jdk21.txt\n")
    d["jvm_args"] = ["-Xmx" + {"h0": "384m", "h1": "1024m"}.get(mode, "2048m"),
                     "-Xms64m", "-XX:+HeapDumpOnOutOfMemoryError"]
    d["sampling_settings"] = None
    d["duration_s"] = 0
    # file 必须是可直接拼接的干净路径：曾经写成 `raw/heap-jdk21-all.hprof（不入库…）`，
    # 于是 verify.sh 的 A 类在「样本文件缺失」上判红 —— 说明文字要放 location，不能塞 file。
    d["file"] = "raw/heap-jdk21-all.hprof"
    d["size_bytes"] = int(prim["bytes"])
    d["sha256"] = prim["sha256"]
    d["record_count"] = int(metrics.get("hprof_object_count", 0))
    d["format"] = "HPROF binary (JAVA PROFILE 1.0.x, identifier_size=" \
        + prim["identifier_size"] + ")"
    d["structure_features"] = [
        f"对象 {prim['objects']} 个 / 引用边 {prim['edges']} 条 / GC Root 记录 "
        f"{prim['roots']} 条 / GC Root 不可达对象 {prim['unreachable']} 个",
        "单链 ChainNode（深度可控）+ 多叉 TreeNode 树 + ParentNode→SharedLeaf 多父汇聚",
        "CycleNode 自环与双节点环（支配树与路径查询的环负例）",
        "DominatorLevel 多级支配链（Retained Size 可人工核对）",
        "超大 int[]/byte[]/Object[] 三类数组",
        "WeakReference / SoftReference / PhantomReference 三类引用持有者",
        "多 ClassLoader（ByteArrayLoader 实例数见 workload_declared）",
        "-all 变体含 GC Root 不可达对象；default 变体是 full GC 之后的存活集",
    ]
    d["compression"] = "none"
    d["external"] = not committed
    # `location` 是说明文字的家（见上面 `file` 那条注释：说明别塞进 `file`）。原口径只覆盖
    # 「主臂不入库」一种形状，于是 h0 这种**混合态**（主臂 jdk21/-all 入库、其余三臂
    # `variants[].committed = false`）把 `location` 写成了 `null`——三臂的重建路径在 meta.yaml
    # 里无处登记，P9 入口文档 §23.8 D-370 的「夹具缺席」就是这么断出来的。
    # 只补 `location`，**不动 `external`**：按 schema 它只描述主臂（`committed = mode == "h0"`），
    # 写成 true 等于对那块已入库的 17.6 MB 件说谎（README §5 的 external 语义是「不在仓」）。
    uncommitted = [f"raw/heap-{r['jdk']}-{r['dump']}.hprof" for r in rows
                   if r["mode"] == mode
                   and not (committed and r["jdk"] == "jdk21" and r["dump"] == "all")]
    if committed:
        d["location"] = None if not uncommitted else (
            "主臂 raw/heap-jdk21-all.hprof 已随仓库版本化；以下臂不入库（逐臂真值见 "
            "variants[].committed）：" + "、".join(uncommitted)
            + "；重建：tests/fixtures/scripts/collect-hprof.sh " + mode
            + "，重建后按 variants[].sha256 校验")
    else:
        d["location"] = ("磁盘不入库；tests/fixtures/scripts/collect-hprof.sh " + mode
                         + " 重建后按 sha256 校验")
    d["variants"] = []
    for r in rows:
        if r["mode"] != mode:
            continue
        d["variants"].append({
            "file": f"raw/heap-{r['jdk']}-{r['dump']}.hprof",
            "jdk": r["jdk"], "dump": r["dump"], "size_bytes": int(r["bytes"]),
            "sha256": r["sha256"], "identifier_size": int(r["identifier_size"]),
            "objects": int(r["objects"]), "reference_edges": int(r["edges"]),
            "gc_roots": int(r["roots"]),
            "unreachable": (r["unreachable"] if r["unreachable"].isdigit()
                            else r["unreachable"]),
            "committed": committed and r["jdk"] == "jdk21" and r["dump"] == "all",
            "status": r["status"],
        })
    d["quality"] = "VERIFIED"
    d["verified_by"] = "tests/fixtures/scripts/verify.sh (DS-HPROF → hprof-census.py)"
    d["reviewed"] = False
    d["expected"] = [
        f"hprof_object_count == {metrics.get('hprof_object_count', 0)}",
        f"hprof_reference_edge_count == {metrics.get('hprof_reference_edge_count', 0)}",
        f"hprof_root_count == {metrics.get('hprof_root_count', 0)}",
        f"hprof_identifier_size == {prim['identifier_size']}",
        f"hprof_malformed_subrecord_count == "
        f"{metrics.get('hprof_malformed_subrecord_count', 0)}",
        "hprof_object_count >= hprof_reachable_object_count",
    ]
    if committed:
        d["expected"].insert(0, f"record_count == {metrics.get('hprof_object_count', 0)}")
    d["notes"] = (
        "  identifier_size 双臂实测：JDK 21 aarch64 与 JDK 8 x86_64 产出的 dump **都是 8**；\n"
        "  32 位 id 臂由 tests/fixtures/hprof/synthetic/synthetic-h0-id4.hprof（gen-synthetic-hprof.py\n"
        "  --idsize 4）覆盖 —— 真实 dump 在本机上拿不到 idsize=4，这不是缺口而是环境事实，\n"
        "  写报告时不得用合成臂冒充真实臂。\n"
        "  臂序是实测结论：jcmd help GC.heap_dump 原文 \"Request a full GC unless the '-all'\n"
        "  option is specified.\"，且 GC.class_histogram 同样触发 full GC，所以固定序为\n"
        "  all → default → class_histogram；换序会把「GC Root 不可达对象」这一面抹掉。\n"
        "  本样本不用于断言泄漏或历史分配次数（POC-04 §7.6 禁令）。\n")
    return ydump(d)


def main(argv=None):
    ap = argparse.ArgumentParser(description="generate HPROF golden tables + meta.yaml")
    ap.add_argument("--fixtures-dir", default=FIXTURES_DEFAULT)
    ap.add_argument("--golden-dir", default=None)
    ap.add_argument("--ref-dir", default="poc/reports/data")
    ap.add_argument("--top", type=int, default=15)
    ap.add_argument("--modes", default="h0,h1,h2,h3,h4")
    args = ap.parse_args(argv)

    root = os.path.abspath(args.fixtures_dir)
    repo = os.path.dirname(os.path.dirname(root))
    golden = os.path.abspath(args.golden_dir or os.path.join(repo, "tests/golden/memory"))
    refdir = args.ref_dir if os.path.isabs(args.ref_dir) else os.path.join(repo, args.ref_dir)
    os.makedirs(golden, exist_ok=True)

    rows = read_facts(root)
    if not rows:
        print("FAIL: facts.tsv 为空或格式不符", file=sys.stderr)
        return 2
    modes = [m for m in args.modes.split(",") if m]
    generated_at = datetime.datetime.now().astimezone().replace(microsecond=0).isoformat()

    written = []
    for mode in modes:
        mrows = [r for r in rows if r["mode"] == mode and r["status"] == "COLLECTED"]
        if not mrows:
            print(f"SKIP {mode}: facts.tsv 里没有 COLLECTED 行")
            continue
        committed = mode == "h0"
        for r in mrows:
            lines, metrics = build_golden(root, refdir, mode, r, committed, args.top)
            # fixture_id 已含档位，不再重复拼 mode（曾产出
            # POC-04-scale-h2-h2-... 这种双写名字，检索与 diff 都会误判）。
            name = f"{fixture_id(mode)}-{r['jdk']}-{r['dump']}.yaml"
            out = os.path.join(golden, name)
            with open(out, "w", encoding="utf-8") as fh:
                fh.write("\n".join(lines) + "\n")
            written.append(out)
        if mode in ("h0", "h1"):
            mlines = build_meta(root, mode, rows, generated_at)
            out = os.path.join(root, "hprof", dir_for(mode), "meta.yaml")
            with open(out, "w", encoding="utf-8") as fh:
                fh.write("\n".join(mlines) + "\n")
            written.append(out)

    for w in written:
        print("WROTE", os.path.relpath(w, repo))
    print(f"SUMMARY files={len(written)} modes={','.join(modes)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
