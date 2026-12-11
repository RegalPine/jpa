# Fuzz 种子语料（P3 计划 §10 三目标 + P4 计划 §6.3 第 4 目标 parse_profile + P5 计划 §7.3 第 5 目标 parse_hprof + P6 计划 §Stage 3 第 6 目标 parse_otel + P7 计划 §Stage 3 第 7 目标 parse_bridge_frame）

本目录由 fuzz/seed-corpus.sh 生成，重跑即重建（不累积历史种子）。
每轮探索产生的中间语料在 fuzz/sessions/，崩溃现场在 fuzz/artifacts/，两者都不入库。
注意第一句只在「按下面的跑法带上会话目录」时成立：`cargo fuzz run <target>` 不带位置
参数时，cargo-fuzz 会把探索语料直接回填进 fuzz/corpus/<target>/——本目录随即被污染
（P7 Stage 3 手工烟雾跑过一次，3541 个文件 vs 26 个种子）。

口径：
- 所有种子 <= 64 KiB。真实夹具是 255 KB~4.3 MB，原样拷进来会被 libFuzzer 按
  "大于 -max_len" 丢弃，语料等于空；因此统一取头部切片并保留被破坏的字段。
- 来源只有三类，逐条落在下面的「来源与变换」列里：
  1) tests/fixtures 下的 GD-* 真实采集样本；
  2) poc/poc-03-jfr/corpora 下 P2 已入库的损坏/截断负例（C-01~C-18）；
  3) poc/poc-05-profile/fixtures/handcrafted 下 POC-05 为 inline / native /
     截断 / 畸形四类语义面构造的 collapsed 变体（hc-01~hc-05）。
  另有少数边界形态（权重 inf / nan / 溢出、非法 UTF-8 续字节、JDK 8 内联
  held by thread）在任何夹具里都不存在，只能按脚本注释写明的规则构造。
  它们不是「伪样本」，而是被拒绝面的最小代表：每条都在下面的来源列里写清
  了原文件与变换，POC-05 报告同样逐条披露了哪些是构造件。
- P7 的 parse_bridge_frame 是一个特例：Bridge 真件本轮不存在（JmxBridge.java
  到 Stage 4 才落），因此该目标的所有种子都是按 `JPA-03-002 §15.5` /
  `JPA-03-004 §5.5` 字段清单构造的，与上面第 3 类同源做法；Stage 4 交出真帧
  后必须回填真件种子并删掉这段说明。
- P8 的 detect_anomaly 是第二个特例，也是第一个「测不到 parser」的目标：它的真值来源
  是 poc/poc-17-diagnosis/fixtures 的 gc.log（01/02 两条由 Pause 时长派生），其余按
  本 crate 的 serde 实测输出构造。**构造种子的键名与大写标签不是猜的**——由
  `crates/analysis-anomaly/tests/fuzz_seeds.rs` 逐条断言「四个可解型之一接得住」，并把
  故意坏的负例逐条列白名单。缺了这道断言，拼错一个键名的种子照样过门禁
  `20-fuzz-smoke`（它只看「目录存在 + 跑完不崩」），而 libFuzzer 从中学不到任何
  有效前缀——那是 PD-10 族在 fuzz 侧的同形失守。
- P9 的 tool_call_input（裁定 **C7**）是第三个「测不到 parser」的目标，也是唯一真新开一面
  的：不可信字节是 **Agent 提交的调用参数与 Skill manifest**。它同样分成两族：契约形状族
  （上面 `TCI_*` 三段取自 `crates/contracts/src/tool.rs` 的字段清单，由
  `crates/contracts/tests/fuzz_seeds.rs` 逐条验证）与真件族（14/15 两条直接 cat POC-16
  冻结集的 manifest 双臂，所以条件 7 测的是**已交付的那份文件**而不是人造样本）。
- 单位是字节；sha256 取前 16 位，用于确认「你跑出来的种子和报告里写的是同一份」。

跑法（每个目标 >= 120 s；基线见 docs/reports/fuzz/P3-Fuzz-基线.md 与 P4-Fuzz-基线.md）：
  session=fuzz/sessions/$(date +%Y%m%d-%H%M%S)
  cp -R fuzz/corpus/<target> "$session/<target>"
  cargo +nightly fuzz run <target> "$session/<target>" -- \
    -max_len=65536 -timeout=60 -rss_limit_mb=4096
  # 位置参数就是种子输入目录；省略它即写回本目录。scripts/quality-gate.sh 的
  # run_fuzz_smoke() 走的正是上面这条带会话目录的形式，故门禁不会污染入库种子。
  # 万一污染了：重跑 `bash fuzz/seed-corpus.sh` 即可回到确定性状态（rm -rf 后重建）。


## parse_jfr（18）

种子                                   字节  sha256/16         来源与变换
00-empty.jfr                                  0  e3b0c44298fc1c14  P2 C-01-empty.jfr：0 字节，最短输入
01-short-1.jfr                                1  f67ab10ad4e4c531  P2 C-02：1 字节，连 magic 都凑不齐
02-short-30.jfr                              30  c15347f6b2976e49  P2 C-03：30 字节，magic 完整但头不完整
03-header-only.jfr                           68  a530f4f4ad57fbbd  P2 C-04：68 字节，只有 chunk 头无正文
04-gd001-head-64k.jfr                     65536  dd5d676fb1b2258b  GD-001 recording.jfr 前 65536 字节（真实头+常量池起始，尾部按截断处理）
05-gds02-head-64k.jfr                     65536  63c1d75c288eae04  GD-S02 CPU 场景 recording.jfr 前 65536 字节（ExecutionSample 密集的常量池）
06-gds05-head-64k.jfr                     65536  99ea495c3fc29733  GD-S05 分配场景 recording.jfr 前 65536 字节（对象/类常量条目多）
07-bad-magic.jfr                          65536  76b4f766b1c97d7a  P2 C-05：magic 改写后截 64 KiB，走格式判定拒绝分支
08-version-99.jfr                         65536  27fd8de397cc22b4  P2 C-06：主/次版本改成 99.99 后截 64 KiB
09-chunksize-zero.jfr                     65536  bfe86fb88e8dcc62  P2 C-07：chunk_size=0 后截 64 KiB（零步进死循环风险）
10-chunksize-huge.jfr                     65536  5a9ffd7a62d3e397  P2 C-08：chunk_size 超大后截 64 KiB（越界/超大分配风险）
11-cp-beyond.jfr                          65536  0e0397e79ac3fd45  P2 C-09：常量池偏移/长度指到 chunk 外后截 64 KiB
12-md-beyond.jfr                          65536  f5874d982177a1b0  P2 C-10：metadata 偏移/长度指到 chunk 外后截 64 KiB
14-zero-size-record.jfr                   65536  797461d79c95b8c0  P2 C-14：某条 record 长度置 0 后截 64 KiB（翻转点在偏移 69，切片里保留）
13-flip-20000.jfr                         65536  113d9a02db5a3981  GD-001 前 65536 字节，并将偏移 20000 一字节改为 0xFF（正文中部事件头被打乱）
15-tail-garbage.jfr                       65536  4a0d3d49dd465146  GD-001 前 65530 字节 + 6 字节 0xFF（尾部半条 record 带垃圾）
16-two-chunks-2x32k.jfr                   65536  cd945414744bd78d  GD-001 前 32768 字节重复两次（多 chunk 循环 + 第二个 chunk 本身被截断）
17-all-zero-4k.jfr                         4096  ad7facb2586fc6e9  4096 个 0 字节：magic 不合法且所有长度字段为 0 的组合分支

## parse_gc_log（18）

种子                                   字节  sha256/16         来源与变换
00-empty.log                                  0  e3b0c44298fc1c14  0 字节：空日志必须出 0 事件而不是崩
01-gds01-full.log                          9989  2db9a0ae924919f2  GD-S01 gc.log 全文（9989 字节，JDK21 Unified G1）
02-gds06-full.log                         10226  890db30a2dfc7005  GD-S06 gc.log 全文（锁竞争场景，Unified）
03-gds09-full.log                         10245  bde2d7e5c3ab3eba  GD-S09 gc.log 全文（类加载场景，Unified）
04-gd002-full.log                         38403  6b4b532181c2a7f1  GD-002 gc.log 全文（38403 字节，Unified 含 pause 装饰器）
05-gdv1-jdk8-parallel.log                 51708  447ef7736697c3f9  GD-V1 全文（51708 字节，JDK8 Legacy Parallel，无装饰器）
06-gdv6-serial-64k.log                    65536  9da1793097050b93  GD-V6 Serial 前 65536 字节
07-gdv3-parallel-64k.log                  65536  69f7b9bb8fbfb7fa  GD-V3 JDK21 Parallel 前 65536 字节（措辞与 G1 不同）
08-gdv4-zgc-64k.log                       65536  8dcfbe4dea9166e5  GD-V4 ZGC 前 65536 字节（Pause Mark Start/Resume 一类自定义阶段措辞）
09-gdv5-shenandoah-64k.log                65536  8309b0721f7d6354  GD-V5 Shenandoah 前 65536 字节
10-gdv2-jdk8-g1-64k.log                   65536  8fa4b4f751568016  GD-V2 JDK8 Legacy G1 前 65536 字节
11-gds03-phases-64k.log                   65536  a4da5c70b44e815a  GD-S03 前 65536 字节（[gc,phases] 分层行密集）
12-mixed-legacy-unified.log                8192  360934257645a640  GD-V1 前 4096 字节 + GD-S01 前 4096 字节：两代格式混排，考验版本判定不被前后矛盾带崩
13-truncated-mid-line.log                  4096  e9c950e96a6705f4  GD-S03 前 4096 字节且不落在换行上：最后一行半截
14-one-huge-line.log                      33037  5bedd33fc49bfe91  一条约 33 KB 的单行（无换行的超长行，考验行缓冲与 max_record_size）
15-non-utf8-bytes.log                      4096  0b58643a67e7b920  GD-001 JFR 头 4096 字节当 GC Log 喂：非法 UTF-8 + 二进制控制字符
16-crlf.log                                4135  33c7ce8385919078  GD-S07 前 4096 字节并把行尾改成 CRLF：Windows 换行（用 awk 而不是 sed，BSD sed 不展开 \r）
17-nul-bytes.log                           4102  90a50400e86b2c29  GD-S01 前 2048 字节 + 裸 NUL + GD-S01 末 2048 字节：中间夹控制字符且首尾都不落行界

## parse_thread_dump（19）

种子                                   字节  sha256/16         来源与变换
00-empty.txt                                  0  e3b0c44298fc1c14  0 字节 dump
01-gds06-jcmd.txt                         16625  9791fcd9e546c81c  GD-S06 thread-dump.txt 全文（jcmd Thread.print -l，16625 字节，含 monitor + AQS 竞争）
02-gds06-jstack-l.txt                     16619  9800a3ca81f7f2c8  GD-S06 thread-dump-l.txt 全文（jstack -l 通道，与 jcmd 版本字节数不同）
03-gds07-jcmd.txt                         17721  f8e43ee184fc2807  GD-S07 thread-dump.txt 全文（两个死锁段 + Found 2 deadlocks. 声明位）
04-gds07-jstack-l.txt                     17715  407f4863e290af76  GD-S07 thread-dump-l.txt 全文（jstack -l 死锁版）
05-gds03-jstack-l.txt                     11479  5864135f51564c2b  GD-S03 thread-dump-l.txt 全文（无锁竞争的普通 dump，负例基线）
06-gds07-deadlock-only.txt                 3460  c62f6dc3c0b123b4  GD-S07 从「Found one Java-level deadlock:」到文件末尾：只有死锁段、没有任何线程块
07-truncated-mid-header.txt                8000  748f76b3504a90f5  GD-S06 前 8000 字节且不落行界：线程头被截半
08-header-only.txt                          107  5b9677347f18510b  GD-S06 前 3 行（pid / 时间 / JVM 版本行），无线程
09-bad-lock-hex.txt                       16625  96934a781fef2655  GD-S06 全文但所有锁地址前缀 0x 改成 0z：十六进制解析失败分支
10-holder-name-stripped.txt               17625  d7efb47cc87ec787  GD-S07 把死锁段的 which is held by "name" 改成没有名字：持有者标识缺失
11-ownable-header-only.txt                 1228  e0721f3bd9f79fe1  GD-S06 -l 版截到第一个「Locked ownable synchronizers:」行为止：段头有、条目无
12-header-and-state-only.txt               5927  4497244b7284d621  GD-S06 只保留线程头与 State 行：锁行与栈帧整体缺失
13-deadlock-decl-mismatch.txt             17721  f9ccd8a60a61ce50  GD-S07 把声明位改成 Found 9 deadlocks.：声明数与实际段数矛盾
14-crlf.txt                               18048  0cdaf646116d7a0c  GD-S07 全文改 CRLF 行尾：缩进与段落边界里的 \r
15-non-utf8-bytes.txt                      8192  a1f3bdb8efc47dc7  GD-001 JFR 头 8192 字节当 dump 喂：非法 UTF-8 且无引号线程头
16-inline-held-by-thread.txt              16697  c602f2ae31e80c16  GD-S06 四条 waiting to lock 行末尾拼上 JDK 8 形态的 held by thread 37（夹具里无此形式，按行改写得到）
17-inline-held-by-no-number.txt           16685  f37b55e02d6bdbfd  同 16 但把后面的数字删掉，只留 held by thread：声明了持有者却读不出线程号
18-deadlock-bare-quoted-colon.txt           257  42b9e430265fabce  P5 fuzz 现场 crash-41eac479 最小化：死锁段含两字节 ": 行（grammar.rs 切片回归种子）

## parse_profile（22）

种子                                   字节  sha256/16         来源与变换
00-empty.collapsed                            0  e3b0c44298fc1c14  0 字节：空输入必须出 0 条样本而不是崩
01-gdp12-full.collapsed                     860  366eb413975d0030  GD-P12 cpu.collapsed 全文（860 字节，17 条栈，含 50 帧深栈 / 递归 / native / inline / 截断）
02-gdp13-full.collapsed                     152  d1eefdc61b9b79a0  GD-P13 wallclock.collapsed 全文（152 字节，7 条栈，wall-clock 语义面）
03-hc01-inline-native.collapsed             382  95134da224eb95f2  POC-05 hand-crafted hc-01：inline./native./kernel./C++ 模板帧混排（含 std::vector<int, std::allocator<int> > 一类的空格与尖括号）
04-hc02-truncated.collapsed                 134  943194d63e36110c  POC-05 hand-crafted hc-02：[unknown] / [break_stack] / [not_walkable] 三种栈不可走形态
05-hc03-thread-prefix.collapsed             304  8ba6ce98c16708e1  POC-05 hand-crafted hc-03：async-profiler -t 的线程名前缀形态（声明臂的主要靶子）
06-hc04-malformed.collapsed                 206  2018234b9c5fbcb0  POC-05 hand-crafted hc-04：无权重行 / 权重非数字 / 负权重 / 空段 main;;leaf / 裸数字行 / 1e999 / 小数权重 / 重复行
07-hc05-wall.collapsed                      343  207074703f49666b  POC-05 hand-crafted hc-05：wall-clock 全量版（权重跨三个数量级）
08-weight-bounds.collapsed                  122  74cc66d0eaef409f  九行权重取值边界（溢出 / 负 / inf / nan / 双负号 / 前导加号 / 超 u64 / 零 / 极小浮点）——夹具无此形态，按 §18.4 的拒绝面人工构造
09-one-line-1200-frames.collapsed          6097  a2a16f32a48bfda0  一条 1201 帧的单行栈（约 6 KB）：帧链累加与深度记账的帧数上界形态
10-many-deep-lines-64k.collapsed          65536  3eb7a8be05e28770  900 条 13 帧、帧名各约 26 字符的多行深栈取前 65536 字节（最后一行落在半截帧名上）：多行 + 长名 + 尾部截断三件事叠在一起
11-huge-single-line-64k.collapsed         65536  09adacfb2eaf26c2  一条无换行的超长栈取前 65536 字节：行缓冲必须吞得下「整份输入就是一行且不完结」
12-truncated-mid-line.collapsed              40  2ae92e4ff8ca18fc  GD-P12 前 40 字节且不落行界：最后一条栈的帧链与权重列都被截半
13-non-utf8-bytes.collapsed                4096  0b58643a67e7b920  GD-001 JFR 头 4096 字节当 collapsed 喂：非法 UTF-8 + 裸控制字符 + 无分号无权重
14-crlf.collapsed                           877  2a1ed5a5fbfd16a1  GD-P12 全文改 CRLF 行尾：权重列尾部的 \r（用 awk 而不是 sed，BSD sed 不展开 \r）
15-tab-separated-columns.collapsed          570  0fa5988dffe5b93c  GD-P12 前 400 字节 + 一行制表符分隔的栈 + GD-P13 末 300 字节：列间空白不是单格的形态
16-utf8-bom-led.collapsed                   155  e8e1b62f2a19893e  UTF-8 BOM（EF BB BF）紧接 GD-P13 全文：首帧名带前缀三字节
17-multibyte-and-illegal.collapsed           45  59e4009cc5c82c6d  三行帧名：合法 é（C3 A9）/ 孤立续字节 E9（非法 UTF-8）/ FF FE（非法起始字节）——字符边界与 lossy 转换分支
18-no-structure-only-last-line.collapsed     2344  24588f2d54e5af6c  60 行不含分号与权重的普通文本 + 末尾一条合法栈：考验「结构证据不足即不认领」与逐行记账
19-gdp12-repeated-twice.collapsed          1720  5aaf5a078138ecab  GD-P12 全文重复两次（同权重同帧名各两遍）：栈去重与计数累加路径
20-empty-weight-column.collapsed            845  98134a0f116641e7  GD-P12 每行权重列被剥成「帧链 + 单个空格」再补一条正常行：尾列存在但为空
21-blank-segments.collapsed                  46  42c19c484a0aa58a  空帧链（全是分号）/ 段内全是空格 / 裸制表符数字 / 中间段是单空格：段切分的零宽形态

## parse_hprof（20）

种子                                   字节  sha256/16         来源与变换
00-synthetic-id4.hprof                     8338  5497efe5d141237e  POC-04 合成件 id4：identifier_size=4，链/树/多父/环/大数组/多 Root 六构造
01-synthetic-id8.hprof                    12014  6b3714cf72e60d2d  POC-04 合成件 id8：同图 identifier_size=8 臂
02-malformed-incomplete-record.hprof       8338  0b6f6b9255f2cfdf  §7.4-1 不完整记录：record length > 实际字节
03-malformed-truncated.hprof               8331  e6c5dc078feebc0b  §7.4-2 堆段中间截断
04-malformed-unknown-record.hprof          8355  363e274578189036  §7.4-3 未定义顶层 tag
05-malformed-unknown-subrecord.hprof       8338  ef55b5a4a68c6cdc  §7.4-4 未定义 heap 子记录 tag
06-malformed-huge-array.hprof              8338  2db62cf2a1d452ab  §7.4-5 超大数组：声明元素 > 段内剩余
07-malformed-missing-utf8.hprof            8338  71b9ecf3db4bd73b  §7.4-6 引用了不存在的 UTF8
08-malformed-no-class-dump.hprof           6675  0365c9f475a86911  §7.4-7 引用了无 CLASS_DUMP
09-malformed-null-root.hprof               8338  7139c08ff2d94405  §7.4-8 GC Root 指向 objId=0
10-malformed-identifier-size.hprof         8338  e4b2fa1688e2a5c7  §7.4-9 identifier_size ∉ {4,8}
11-malformed-duplicate.hprof              12777  01cfe1dc7ec5fca0  §7.4-10 中断恢复：重复 objId 的 CLASS_DUMP
12-gd-p10-jdk21-head.hprof                65536  619bee3372033798  GD-P10 jdk21-all 头 64 KiB（原 17 MB，只喂 header + 首批 UTF8/LOAD_CLASS）
13-gd-p10-jdk8-head.hprof                 65536  0a945aeca202461e  GD-P10 jdk8-default 头 64 KiB
14-header-only.hprof                         31  d497afcf11a9bce0  只有 30 字节 header 无任何记录：magic + idsize=8 + timestamp + record count=0
15-magic-id4-truncated.hprof                 23  997ca97691a946eb  魔数后 identifier_size=4 但整文件终止（validate 分支）
16-bad-magic-version.hprof                   23  959ac6493e8607fc  魔数版本号 1.0.9（未定义）
17-not-hprof-bytes.hprof                     30  eff0c3f14235e7e2  完全非 HPROF 的 ASCII（detect 拒绝面）
18-idsize-16.hprof                           31  2407fad443a7d243  identifier_size=16（不合法，只能落 Unsupported）
19-huge-length-record.hprof                4106  4a22312cbf31e015  header + 一条 UTF8 声明 length=0xFFFFFFFF + 截断字节（走 §3.4 校验拒绝分支）

## parse_otel（27）

种子                                   字节  sha256/16         来源与变换
00-empty.otlp                                 0  e3b0c44298fc1c14  最短输入：0 字节（与 parse_jfr 00 同形，各目标语料独立）
01-json-empty-object.otlp                     2  44136fa355b3678a  proto3 JSON 允许全键省略：无 resourceSpans 键必须判「不是 Trace 文档」而不是「零条 Span」
02-json-empty-array.otlp                     20  57bc3a530fb2531e  键在但零个文档：归一层 NoSpans，不得伪造一条
03-json-empty-scope.otlp                     39  e6a9c2f03a08c1e1  容器齐、Span 缺席：逐层 Option/长度前缀的边界
04-json-bad-ids.otlp                         91  fb58c24293658a6f  标识长度全非法 + 空名：GD-P27 的最小化版本，逐条拒收而非整份失败
05-json-wrong-types.otlp                     43  1fd025fb0674ae34  数组写成 null / 对象：宽松臂必须按类型判定而不是当字符串走
06-json-out-of-range.otlp                   158  f8c619f5f59f3dc8  kind 越界 + 64 位整数字符串为负 / 超 u64：数字转换的边界（夹具里不存在）
07-gd-p25-head-4k.otlp                     4096  2dd2a362b616b597  GD-P25 前 4096 字节：截在半条 Span 上的短输入
08-gd-p25-head-64k.otlp                   65536  2f7b957415b9d09a  GD-P25 前 65536 字节（原 146866，尾部落在数组中间 → 截断 JSON 的整份回退分支）
09-gd-p28-head-64k.otlp                   65536  fe243e1d3bc503e4  GD-P28 枚举写整数、64 位整数写字符串的臂（与 08 同一批 Span，压枚举双接受）
10-gd-p27-negative.otlp                     288  3f079e0a69a5bbca  GD-P27 负样本全件（288 字节）：非法 base64 / 长度不符 id / kind=99 三例逐条拒收
11-gd-p26-pb-full.otlp                    44812  e443a89856a0f0fe  GD-P26 真件 OTLP/Protobuf 全件（44812 字节 < 64 KiB，不必切片）
12-pb-truncated-half.otlp                 22406  e0fc91f80ff675ab  golden malformed_input_behaviors「截断尾字节」= 前一半（期望 Err(unexpected eof at 0)）
13-pb-truncated-quarter.otlp              11203  2028d3edfb007d1c  四分之一处截断：换一个 length 落点，避免只测同一个头
14-gd-p29-unknown-full.otlp               50578  e846ea8fc1562730  GD-P29 全件（50578 字节，注入 722 个未知字段）：未知字段保留路径
15-pb-length-overflow.otlp                    6  d7976b4606ab7b9c  golden「length 越界」：声明 268435455 > MAX_LEN（期望 Err(length 268435455 exceeds limit 16777216 at 5)）
16-pb-wiretype6.otlp                          2  7eddc22b5fb2e3ed  golden「非法 wire type 6」：期望 Err(malformed varint at 1)
17-pb-zero-tag.otlp                           1  6e340b9cffb37a98  golden「零长度 tag」：字段号 0 非法，期望 Err(malformed varint at 0)
18-pb-varint-11b.otlp                        13  1490fa157a7889d1  varint 超过 10 字节（第 11 个续位）：本仓库没有现成形态，按规则构造
19-pb-length-beyond-end.otlp                 12  5f0d455b89d7e419  声明 length=100000 而正文只有 8 字节：越界读护栏（不预分配 100000）
20-pb-anyvalue-depth-200.otlp              1155  ce2328dc36b22d66  201 层 ArrayValue 自递归（远超 MAX_DEPTH=64）：唯一真能触到深度护栏的形态——通用 field-1 套娃会被消息层当成不透明 body 吞掉，压不到 read_any_value 的递归
21-pb-anyvalue-depth-20.otlp                 94  9809b812d1b22035  20 层 ArrayValue（护栏内侧）：规范内合法深属性必须完整解出。与 20 对照才证明 64 不是随手写的——只测超限会让护栏被调成 1 也照样绿
26-pb-generic-nesting-261.otlp              717  75fd1ef3c340818e  261 层 field-1 套娃（不合 OTLP schema，但 length 前缀自洽）：压 wire reader 的逐层 take/EOF 与消息层「超深字节当不透明 body」分支——它不触深度护栏，触护栏的是 20
22-gd-p20-synthetic.otlp                   4096  981fe39e6211e51b  GD-P20 合成件（hex 风格 id，与真件的 base64 / bytes 三种风格并存）
23-foreign-hprof-head.otlp                 4096  83fdfbabe5f782d8  HPROF 真件头喂给 OTLP：误识别面（§16.4 禁令「宁可判不识别也不误标」）
24-foreign-jfr-head.otlp                   4096  0b58643a67e7b920  JFR 二进制头喂给 OTLP：同上，压「不误标成 JFR」的一侧
25-foreign-threaddump.otlp                 4096  1bdc7e577da2b464  jstack -l 文本喂给 OTLP：文本载体的歧义面（与 parse_thread_dump 的 26/27 反例互为一对）

## parse_bridge_frame（26）

种子                                   字节  sha256/16         来源与变换
00-empty.json                                 0  e3b0c44298fc1c14  0 字节：最短输入，decode_line 必须报 EmptyLine 而不是 panic
01-request-minimal.json                      92  34e09b3bf7cf8b7b  请求行最小合法形态（§15.5）：只有 protocol_version/request_id/operation/payload 四项，target/options 按 serde(default) 缺省
02-response-ok.json                         326  8bfb5b90800a8b63  响应行八字段全在位（§5.5 + §15.5），与 protocol.rs 的往返单测同一行，逐字节一致 ⇒ 门禁语料与单测钉的是同一个形状
03-response-error.json                      179  d28c33f27dc9252f  失败响应同时带码与消息（is_actionable_failure 的正例）
04-heartbeat.json                            71  7772f810221761ca  心跳行（§15.6 第 7 条限运行时长的载体）
05-unknown-fields-300.json                 3138  30f50a4f76d6da07  300 个未知字段 > MAX_UNKNOWN_FIELDS=256：超限必须整帧判错而不是静默丢弃
06-unknown-fields-200.json                 2038  96611ca57c0adc8e  200 个未知字段（护栏内侧）：与 05 成对——只测超限会让上限被调成 1 也照样绿
07-depth-100.json                           272  9de6ad05cc8a3864  嵌套 100 层 > MAX_DEPTH=64：超深栈是递归下降解码器的首要崩溃面
08-depth-40.json                            152  f8c7a289cbba5d46  嵌套 40 层（护栏内侧）：合法深载荷必须完整解出，与 07 成对
09-int-digits-25.json                       126  edbcaa5fce3535a3  数字字面量 25 位 > MAX_INTEGER_DIGITS=20：不拦会被 serde_json 回绕成一个看似真实的负耗时
10-int-digits-19.json                       120  e759ce326a8010e3  数字字面量 19 位（护栏内侧）：与 09 成对
11-truncated-mid-line.json                   31  5b82b6d45ccd228d  半行截断（无换行结尾）：读到一半桥就退了，finish() 必须报截断而不交付半个帧
12-crlf-line.json                            50  8ecfb023aceda010  CRLF 行尾：Windows 侧桥的 stdout（strip_cr 分支）
13-bad-utf8.json                             79  1967178490a1652b  非法 UTF-8 续字节直接入文本：有损转换会把「非法」读成「合法但错」
14-three-lines.json                         139  fb5630d9252c3837  一个 chunk 里三行且中间那行非法：成帧流必须逐行定成败，一行坏不得连坐丢后一行
15-foreign-jfr-head.json                   4096  0b58643a67e7b920  JFR 二进制头当帧喂：误识别面（宁可判不识别也不误标）
16-foreign-otel-head.json                  4096  a21d1cbfb33e0838  OTLP protobuf 二进制当帧喂：同上，与 parse_otel 的 24-foreign-jfr 互为一对
17-empty-object.json                          2  44136fa355b3678a  空对象：三形态判别都命中失败，必须报错而非当默认值
18-null-frame.json                            4  74234e98afe7498f  裸 null
19-array-frame.json                           7  a615eeaee21de517  裸数组：顶层非对象
20-string-frame.json                         15  3fe01def54b1c6cd  裸字符串：顶层非对象
21-number-frame.json                          2  ed79f26d03f412bd  裸数字 -0：最短的合法 JSON 但不是帧
22-bare-int-duration.json                    77  cea6a7a40a565628  duration 写成裸整数：§5.5 未定类型，本实现只接对象，裸整数整帧判错而不是静默丢字段
23-contradictory-partial.json                97  2bbff86e292b91dd  success=false 却带 partial（is_contradictory 正例）+ collected=0 的全缺 partial（is_consistent 反例）
24-lone-surrogate-escape.json                78  4390aba1453619cf  孤立高代理项转义 \\ud800：合法 JSON 文本但不是合法 UTF-8 字符串
25-near-max-len-64k.json                  65081  f691dbca996477af  单行 65 KB 无换行：在 MAX_FRAME_BYTES 内侧但正好压在 -max_len=65536 边界，验证入库种子本身不被 libFuzzer 丢弃

## detect_anomaly（25）

种子                                   字节  sha256/16         来源与变换
01-series-real-gc-pauses-s03.json          2337  86eb7d1e83f9e339  POC-17 真机采集（Temurin 21.0.13.1 aarch64，S03 retainObjects）的 gc.log 前 48 个 Pause 时长；本目标唯一一类真值序列
02-series-real-gc-pauses-s07.json          5354  59208d16a7099755  同上但取 S07（inflateCallCost）臂的前 128 个 Pause，与 01 配成一对长度/跳度形状不同的真实列；S07 的真值故障不是 GC，这里只取它的时间序列形状（fuzz 语料不做真值对账，不跨 R-77 的标定/留出线）；原打算取 S11（混合故障），但它的 gc.log 只有 1 次 Pause 凑不出序列，已换成 S07
03-series-overflow-to-inf.json              810  652525a6e0f43afb  值写成 1e400：实测 serde_json 直接判错而不是折成 +inf（§5.4 非有限值拒收在读侧的第一道）。正因如此，NaN/Inf 只能从合成位模式臂（21 号种子）抵达统计核——这条事实就是「为什么必须有合成臂」的证据。
04-series-nan-literal.json                  771  b797af2630151f5e  裸 NaN 字面量：不是合法 JSON，必须解失败而不是当成 0.0（条件 1）
05-series-unsorted-points.json              844  70eb2a4c5824dbaa  时间乱序点：§13 窗口计算依赖有序，validate() 必须判错而不是静默排序（解得开但跑不动的一条）
06-series-empty-points.json                 740  9389ec0a2a051d41  空序列 + want=0：§21.1 的分母为 0 必须安全（条件 4）
07-series-foreign-unit-tag.json             776  62994e62e80029d3  本实现没有的单位标签 MICROSECOND：旧库/别的版本写来的行（条件 1），不得回绕成首个 variant
08-series-extra-field.json                  789  8f9c5c48566b5e61  多一个陌生字段：字段改名后旧行的形状（可读不可误，不新建第二套事实）
09-signals-all-absent.json                  518  4fc46876bbc09e31  11 槽全 ABSENT 且五种原因各出现一次：「完全未采」必须让每个域给 not_evaluated 而不是「全部正常」（§21.4）
10-signals-all-zero-measured.json           396  d984f9f4fee2451e  全 0 但都是 MEASURED：0 是合法观测值（健康）与「没采到」的分界，此处只能判「不越阈」而不能判「未采集」
11-signals-extremes.json                    460  85863dd890e891ad  有限极值（最大可表示值 / 次正规 / -0.0 / u32 上界计数）：阈值比较与千分比反推不得溢成 inf 后默默不报（条件 2/3）。故意不写 1e400——serde_json 对溢出字面量直接判错（见 03 号种子），带上它整条种子就进不了信号臂。
12-signals-unknown-presence-tag.json         79  297c07069bdcf431  Presence 的陌生标签 GONE：外部标签枚举遇到未记录值必须报错（条件 1），不得当成 MEASURED(null)
13-policy-all-zero.json                     226  5d592500b962f635  全零策略：每条阈值的除数都可能为 0（条件 3 最短的一条），min_samples=0 又让条件 4 失效
14-policy-u32-max.json                      327  908a1204cb5eff78  整数上界字面量：进千分比反推与乘 1000 时不得回绕成负数（与 parse_bridge_frame 的 19 位数字同族护栏）
15-policy-negative-unsigned.json            227  a5b562e59a6ade9f  无符号字段写负数：必须报错而不是静默回绕成 u32::MAX（那会把一条阈值翻转成「永不越界」）
16-reliability-fully-healthy.json           108  cbcdece7ebbb2f90  四项全好：permits_detection() 为真、blockers() 应为空（形状取自 Reliability 的 serde 实测输出）
17-reliability-all-blocked.json             131  5b59c581cae634bf  四项全坏：blockers() 四条齐发，不得因 want=0 把完整率算成 100%
18-null-document.json                         4  74234e98afe7498f  裸 null：四个可解型全部必须报错而不是造默认对象
19-array-document.json                        7  a615eeaee21de517  裸数组：顶层非对象
20-string-document.json                      15  3fe01def54b1c6cd  裸字符串：与 §16.2 陌生字面值同形（条件 1）
21-f64-bits-extremes.bin                     64  304fa75f76400991  合成序列臂的位模式种子：八个 f64 依次是 NaN / +inf / -inf / 次正规 / -0.0 / 全 1 位 / f64::MAX / 0.0（直接走位模式才进得了非有限值分支）
22-f64-bits-staircase.bin                   256  f8ee73987fb01e07  阶跃序列（变化点正例形状）：前 16 点 1.0、后 16 点 1e6，参考段前 1/4 的 MAD=0 时除零护栏必须接住
23-f64-bits-flat.bin                        256  82d828413c2f58c1  常数序列（尺度恰为 0）：zscore 与 deviation_permille 的除数均为 0，条件 3 最短的一条
24-f64-bits-time-noise.bin                  512  a11cc1b1524deb97  位流噪声：奇数段全 NaN、偶数段 ±1e308 交替，让 collected_at 与 value 同时越界（时间列由 index 派生，故越界只来自 value）
25-f64-bits-random-walk.bin                2048  24e8671465db6d2e  随机游走（可复现：LCG 固定种子 12345）：覆盖 trend / CUSUM 的长序列分支，256 段 × 8 字节

## tool_call_input（24）

种子                                   字节  sha256/16         来源与变换
00-empty.json                                 0  e3b0c44298fc1c14  0 字节：最短输入，四个试解臂都必须报错而不是造默认对象
01-input-minimal.json                       218  f3787d771e8b3531  CapabilityInput 最小合法六段（§6.2 CONTRACT_FIELDS）：参数名与描述符里已声明的 top_n 对齐，条件 1 的「无未声明参数」侧
02-input-undeclared-and-odd-keys.json      4379  7bf1158904548598  五个未声明参数（含空键 / 4096 字节长键 / 裸 NUL / 非 BMP emoji）：条件 1 的「空声明与多声明都必须整单报」+ 排序稳定性
03-input-timeout-u64max.json                236  62f9cc8e45755b01  请求超时写成 u64 上界：条件 2/3 最直接的靶子——min() 写错一个就会被抬到 5 万亿秒
04-input-unknown-priority-tag.json          217  056999357d6d3a56  优先级陌生标签 URGENT + 超时 0：陌生枚举值必须整份报错而不是回绕成首个 variant（与 §16.2 同口径）
05-descriptor-full.json                     607  3a97e61b1a140ef6  ToolDescriptor 十二项齐备（§6.1，取自本 crate 单测夹具同形）：条件 1 的「已声明」侧与条件 2 的契约上限 300
06-descriptor-empty-properties.json         558  93328e9171811622  properties 为空对象：一个写坏的 input_schema 不得退化成全开放入口（条件 1 的主靶）
07-descriptor-properties-as-array.json      574  67db7083061eb68b  properties 写成数组而非对象：declared_parameters() 必须给空表（保守宽）而不是猜出一堆名字
08-descriptor-schema-is-string.json         540  0661e72c990c3c11  input_schema 整体是字符串：非对象 schema 的解析不得 panic（同一份字节还要过 CapabilityInput 臂）
09-descriptor-deep-200.json                7438  a8d10b316a01c6d7  input_schema 嵌套 201 层：递归解码的深度护栏（与 parse_bridge_frame 07 同族，但不合法时必须报错而不是栈溢出）
10-output-completed-evidence.json           522  8c9d8fe5c4f22a0e  COMPLETED 带一条已签发形状的证据：条件 4 的正例（空签发集下它必须被报未签发且码为 DATA_INVALID）
11-output-blank-evidence-id.json            702  b0a01c5cce603688  两条证据：一条正常、一条 id 是空白：条件 4 要求两态分开报名（空白 ID 判 INVALID_INPUT、未签发判 DATA_INVALID）
12-output-error-timeout.json                330  872aed1e303ae8f6  由错误码造形的输出（EXECUTION_TIMEOUT → 状态 TIMED_OUT，自洽）：构造臂与映射表的对照种子
13-output-inconsistent-legacy-row.json      333  744109aef18277d9  故意不自洽的旧库形状（COMPLETED 无负载且带 INVALID_INPUT）：必须是合法输入而不是崩溃——这条种子的存在就是「不把构造器不变量当预言」的反证
14-manifest-frozen-gc.json                  896  fdd1c2611d7bf0bc  POC-16 冻结集 gc-analysis 的 JSON 臂（真件，896 字节）：条件 7 的双臂往返正例
15-manifest-frozen-gc.yaml                  625  d4173b74013cf819  同一 Skill 的 YAML 臂（**C1** 唯一源的另一侧，625 字节）：与 14 解出的结构必须逐字段相等
16-manifest-adversarial.json                503  677b39a5e6d78020  恶意/写坏的 manifest：id 恰好是前缀本身（jpa.）、version 写成 1..0、min_version 是 YAML 关键字 yes、陌生 category/risk、重名输入、空类型名、五种越权权限——条件 7 与 O9 fail-open 闭环的靶子
17-manifest-string-edge-cases.json          599  1b7e56d2b8444c0d  全字段填 YAML 危险标量（null / true / 0x10 / 1e3 / 前导空格 / 尾换行 / 多行串 / 反斜杠）：双臂往返必须不丢不改，否则同一 Skill 会得到两个摘要
18-null-document.json                         4  74234e98afe7498f  裸 null：四个可解型全部必须报错（与 detect_anomaly 18 同形但字节不重复，因为本目标的可解型不同）
19-array-document.json                        7  a615eeaee21de517  裸数组：顶层非对象
20-foreign-jfr-head.json                   4096  0b58643a67e7b920  JFR 二进制头当契约 JSON 喂：非法 UTF-8 + 无结构（三个目标的误识别面互为一对）
21-foreign-gc-log.json                     4096  b8813970d37800ff  GC log 文本当契约 JSON 喂：文本载体但不是 JSON
22-prng-4k.bin                             4096  c5520dfe64f7a910  固定 LCG（种子 20261207）的 4 KiB 伪随机字节：可复现，为四个结构臂提供最大范围的非法输入
23-evidence-ref-alone.json                  177  5b045905a44d7b40  裸 EvidenceRef（从 10 号种子拆出）：目标对同一批字节还试解这个型，不拆就没有一条种子进得了那一臂
