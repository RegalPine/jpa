# JPA 离线升级说明

> 适用对象：拿到离线发布包（`.dmg` 或解包后的 `.app` + 命令行）要在**无外网**环境里
> 完成升级的人。规范依据：JPA-07-010 §12.4（离线包八项）、§13.1~§13.3（升级与回滚
> 原则）、§13.5（恢复验证七项）。回滚部分请看同目录的 `ROLLBACK.md`，**不要**把这份
> 文档当成回滚指南——§13.1 明确要求二进制回滚与数据库回滚分开处理。

## 0. 这个包的签名状态（先说结论）

本轮发布产物**没有 Developer ID 签名，也没有公证**——准确说是**没有发布者身份**：
`codesign -dv` 看不到 `TeamIdentifier=` / `Authority=`。这不是遗漏，而是构建环境没有
证书与网络（入口文档 **C9** / 风险主行 **R-85**）。因此：

- 清单里的签名面固定写 `UNSUPPORTED`，并写出替代校验手段；
- 校验退化为**结构清单 + 逐文件 SHA-256**，由包自带的命令行在本地完成；
- 首次打开 `.app` 时 macOS 会拦，需要你在「系统设置 → 隐私与安全性」里手动允许，
  或用 `xattr -dr com.apple.quarantine` 清除隔离属性后再启动。这一条是**实测**而不是推测：
  `spctl -a -vv -t exec JPA.app` 返回 `code has no resources but signature indicates they
  must be present`，即系统不信任该产物；
- **制品上会出现 `Signature=adhoc`，请不要误读成「已经签名」**：在 Apple Silicon 上
  链接器必须给每个可执行文件写一个强制性 adhoc 签名（`flags=0x20002(adhoc,linker-signed)`），
  它是运行前提，不是发布者身份，也不构成 notarization。我们**没有手工执行 `codesign`**
  去伪造更高级别的签名——那只会让清单里的 `UNSUPPORTED` 变成虚报。

## 1. 升级前必须做的事

1. **确认当前版本**：`jpa version`（或 `jpa --json version` 取 `data.product_version`）。
   低于本包 `min_product_version` 的安装不要直接升，先升到该下限。
2. **备份**：本包的迁移是**单向**的（`migration.forward_only = true`），升级后旧版本
   不保证能读升级后的库（§13.1）。备份命令：

   ```bash
   jpa --data-dir "<绝对路径>/数据目录" doctor          # 先看 17 项自检有没有硬失败
   ```

   然后按 07-010 §13.2 做升级前数据库备份。备份面覆盖 JPA-07-005 §16.1 的七类对象，
   **其中不含任务历史库 `tasks.sqlite3`**——它是另一个文件，本轮如实登记为边界
   （入口文档 **D-344**）：回滚后任务历史会比数据集新，这不代表备份失败。
3. **不要在诊断任务运行中升级**（§11.3）：默认不强制终止正在执行的任务，无法安全
   迁移的任务应等待、取消或保留状态后再升。

## 2. 校验包（安装前的硬门）

```bash
# 在解包后的发布包根目录（含 manifest.json）执行：
jpa release checklist <包目录>     # §12.4 八项逐项覆盖表
jpa release verify    <包目录>     # 逐文件重算 SHA-256 并与清单比对
```

两条命令的退出码含义（07-010 §12.3 的六项前置校验都在这里落）：

| 退出码 | 含义 | 该怎么办 |
| --- | --- | --- |
| 0 | 八项齐、平台匹配、逐文件摘要一致 | 可以进入安装步骤 |
| 2 | 参数用法错（例如把包目录写成了文件） | 改正命令 |
| 4 | 包目录里没有 `manifest.json` | 包不完整，重新取包 |
| 11 | 清单不是合法 JSON | 包已损坏，不要安装 |
| 12 | 有文件缺失 / 长度不符 / **摘要不符** | 包不是它所声明的那个包，**停止安装** |

**摘要不符时必须停手**：内容被改而长度不变是最常见的一种，只看文件大小抓不到。

## 3. 安装

本产品的命令行**没有** `install` 子命令，这是规范要求而不是功能缺失：§12.1 把更新面的
职责划在「检查版本 / 取发布信息 / 验清单 / 给说明」，§12.3 明写「不得仅凭下载成功就
执行安装」。安装动作由人执行：

```bash
# 形态 A：.dmg
hdiutil attach -nobrowse -mountpoint /Volumes/JPA jpa-<版本>-<triple>.dmg
cp -R /Volumes/JPA/JPA.app /Applications/
hdiutil detach /Volumes/JPA

# 形态 B：便携目录（CLI + Desktop 同包）
cp -R JPA.app /opt/jpa/
/opt/jpa/JPA.app/Contents/MacOS/jpa --data-dir /opt/jpa/data version
```

数据库结构升级**不需要**手工执行 SQL：应用启动打开存储时，迁移框架按
`0 → 1 → 2 → 3` 的既有链路把库带到当前 schema（幂等，重复打开不会重复建表）。

## 4. 升级后验证（§13.5 七项）

逐项都给了可执行的出口，不要靠「看起来正常」判定：

| 项 | 验收动作 | 通过判据 |
| --- | --- | --- |
| 1 应用能重新启动 | `jpa --data-dir <绝对路径> doctor` | 退出码 0，17 项无 FAIL |
| 2 数据库能打开 | 同上（doctor 的存储项）+ `jpa version` | `database_schema_version` = 本包迁移目标 |
| 3 原始 Artifact 仍可访问 | `jpa data inspect <升级前的 asset_id>` | 能读到字节且 `verify` 判 VALID |
| 4 任务历史仍可读取 | `jpa task list` | 能列出历史且不报错 |
| 5 报告仍可读取 | `jpa report snapshot` | 产出非空报告 |
| 6 配置可恢复 | `jpa config get log_level` | 与升级前设定一致（不是内置默认） |
| 7 审计记录完整 | 逐行读 `<数据目录>/audit.jsonl` | 每行合法 JSON，且只增不截断 |

第 3 项有一条已修过的真缺口（**D-344**）：早期版本的备份恢复面没有把 `raw_artifact`
与 `report` 两张登记表并回，也忘记给拷回的原始文件重置只读位——于是「文件在盘上但
登记丢了」，第 3 项永远拿不到 VALID。当前版本已修，验收时仍要按上表实测一次。

## 5. 升级说明里必须披露的限制

- **P9 新增的是 6 张表**（`skill_definition`、`skill_version`、`capability_definition`、
  `capability_execution`、`skill_execution`、`deployment_unit`），不改既有表的既有列语义；
- 诊断类 Skill 的结论仍带**限制披露**原样透传（**O6**），升级不会把 A1 未达标这件事
  抹平；
- Windows / Linux 臂与签名面本轮是 **CONDITIONAL / Unsupported**（**C8**/**C9**，缺臂登记
  在 **R-84**/**R-85**），不要把本说明当成跨平台已验证的承诺。
