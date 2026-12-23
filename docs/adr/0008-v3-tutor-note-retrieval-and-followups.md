# ADR 0008：v3 私人老师视角下的笔记实时检索、跨课轻跟进与 Schema v6 隔离升级

- **状态**：已采用（源码实现中，正式部署另行授权）
- **日期**：2026-12-21
- **关联文档**：ADR 0003：能力图退役、[ADR 0006：v3 Rust 概念粒度单二进制架构](0006-v3-rust-concept-centric-architecture.md)、[v3 详细架构与接口规格](../specs/2026-12-18-v3-rust-architecture-spec.md)

## 背景

连续讲次教学需要解决两类衔接问题：

1. **AI 对 Obsidian 笔记与双链“半失明”**：学习者的课程记录（`courses/**/*.md`）与每 1–2 周整理的原子笔记（`knowledge/**/*.md`）已通过 Obsidian 双链自然记录了“哪节课学了什么、当时怎么理解”，但 `v3` 中的 `lexical` FTS5 从未写入，`qmd::projection` 未覆盖笔记，`context(mode="search")` 无法检索笔记正文与双链/反链，派生概念卡 `## 主题与任务出处` 也只统计 `effective_assessments`。
2. **缺少独立于正式错题账的跨课轻跟进**：讲次讨论中经常暴露“受助后勉强跟上、下次写作业或下讲需顺手回查”的盲区。若直接写入 `concepts` / `assessments` 会污染 `MasteryState` 与 `+1/+7` 复测队列；若不落库或仅塞入无状态的 `observations`，下一次开课无法自动浮出并闭环。

## 被否决的替代方案

- **每讲强制提取知识点并建 `activity_concepts` 覆盖矩阵（类 KLI / LMS 能力图）**：违背 ADR 0003 与私人老师定位，制造大量未考核占位概念，增加收尾确认摩擦，且模型仍需读回笔记原文才能了解上下文。
- **在普通讲次强建 1–2 个粗粒度占位概念**：对学习者无独立价值，且在 1–2 周后整理原子笔记时容易与正式笔记命名冲突。
- **把 Obsidian 笔记静态同步入 SQLite `lexical` FTS5 表**：违背 [ADR 0006](0006-v3-rust-concept-centric-architecture.md)“人机分离、允许 Obsidian 直接编辑”的原则，容易与磁盘原件脱节产生陈旧命中。

## 决定

1. **保持 `concepts` 表纯粹**：仅在正式考核/复测或经 `concept_scan` 登记原子笔记时入库，不建空占位概念，不新增 `activity_concepts`。
2. **笔记实时安全遍历 + 双链/反链检索（`v3/src/notes_index.rs`）**：
   - `context(mode="search")`、`history(action="find")` 与 CLI `search` 实时安全遍历 `courses/**/*.md` 与 `knowledge/**/*.md`（跳过 `_knowledge_views`、`.qmd` 及隐藏/临时文件，执行 `reject_reparse` 与 4 MiB 上限），解析 Obsidian `[[...]]` 双链与相对 Markdown 链接并计算反链，保证 Obsidian 外部编辑立即可见，且在 `collect`（含暂停待恢复 `collect`）阶段继续严格受跨进程防剧透守卫拦截。
3. **扩展 QMD 语料投影与派生卡出处**：
   - `qmd::projection` 同步投影安全校验后的 `courses/**/*.md` 与 `knowledge/**/*.md`，在全量词法（含 `notes`）0 命中时由 QMD 提供跨课语义补召回；外部编辑导致哈希变化时经 `Manifest` 比对自动标 `degraded`，绝不返回错位行号。
   - `_knowledge_views/concepts/<sha>.md` 的 `## 主题与任务出处` 聚合正式评估、反向链接到该概念的课程笔记以及关联 `observations`。
4. **轻量跨课教学跟进（`teaching_followups`，Schema v5 → v6）**：
   - 在 12 工具约束内为 `record` 新增 `action="followup"`（`op`: `open`/`resolve`/`dismiss`，支持 `operation_key` 幂等重放），独立于 `MasteryState` 与 `review_items`；
   - `overview(view="home")` 与 `context(mode="context")` 自动浮出未关闭跟进 `open_followups`；
   - `prepare(kind="close")` 顶部摘要在讲次无新增概念/评估时给出清晰说明，并展示本活动只读教学跟进摘要。
5. **严格的隔离升级路径（禁止原地改库）**：
   - `db::connect` 继续严格拒绝 schema 版本不匹配的数据库；
   - 新增 `backup restore --from <备份> --to <全新空目录> --upgrade`，在全新目录内对经 SHA-256 与完整性校验的 v5 备份单事务升级到 v6，并完成 `integrity_check`、`foreign_key_check`、`repair`、`rebuild_views` 与 `doctor` 验真；源 v5 备份及正式库零修改。

## 影响与约束

- MCP 工具总数保持 **12 工具**；原有 `ai_relay` 完整预览确认、不可变首答、`collect` 防剧透与 `+1/+7` 复测语义完全不变。
- 现有 v5 正式实例升级必须先做备份验证，再在显式发布授权下经 `backup restore --upgrade` 输出至新目录验收后切换，绝不自动原地升级。
