---
status: accepted
date: 2026-12-18
---

# 0006：v3 采用以知识点为轴心的强 Schema SQLite 与 Rust 单二进制架构

为根治旧版（Schema v2，`faddf83`）因记录锚定在活动（`activity`）粒度、双轨状态割裂（`issue.status` 与 `error_track.status` 脱钩）及 EAV 宽表膨胀导致的漏报、连坐与高运维负担，v3 将在独立数据目录以 **Rust 单二进制直连 SQLite WAL** 全新重写核心内核：用正规化强 Schema 关系表建立一等实体 **知识点（`Concept`）** 与 **知识点落点评估（`ConceptAssessment`）**，通过唯一纯函数实时推导掌握状态并驱动对话查询与人机分离派生视图，消灭常驻学习 HTTP 守护进程与双 Python 虚拟环境，同时保留经 `faddf83` 实证成功的 QMD 2.9.0 跨课语义薄适配、按需模型托管与 Obsidian 官方 `.base` 人机分离复盘体验。

## 考虑过的备选方案

1. **在现有 17,276 行 Python 代码库上渐进改造**：放弃。阶段十一静态盘点（`docs/specs/2026-12-18-legacy-compat-inventory.md`）证实复杂度并非来自可删除的历史垃圾，而是内生于无 Schema `entities(data JSON)` EAV 宽表、过载 `metadata` KV 表、607 行手写乐观锁引擎及 674 项紧耦合旧模型的测试；在此之上硬加概念账本极易叠出第三层矛盾状态。且产品边界已明确不强求自动接管旧数据库重建历史记忆。
2. **Python 新内核重写 + 剥离复用旧底层模块**：放弃。虽然可直接复用部分资料抓取与 `qmd_model_manager.py`，但仍须大量剥离它们对旧 `Store`/`metadata` 的耦合，且长期保留双虚拟环境（Layout v3）、PowerShell 包装链、Windows `tempfile` 权限适配与动态类型状态漂移风险。
3. **沿用旧版“常驻本地 HTTP 服务 + Windows 计划任务”拓扑**：放弃。现阶段无网页前端需求，单机“对话 MCP STDIO + CLI 管理 + 本地 Markdown 查看”场景下，Rust 单二进制通过 SQLite WAL + 文件锁序即可安全支持多进程并发，消灭 8766 守护进程与复杂的停服切版流程；未来确需 Web UI 时，同一二进制可按需增加 `serve` 子命令复用同一套内核用例。
4. **首版引入 FSRS（`fsrs-rs` / `py-fsrs`）替代严格独立变式过关调度**：暂不采用。沿用 ADR 0005 结论，FSRS 的四档单次回忆评分无法直接映射“提示次数 / 是否见过 / 部分作答 / 纠错”等严格私教条件；首版保持清晰可预测的独立变式通关标准与可配置间隔（默认 `+1 天 / +7 天` 连续两次通过），并将策略版本化以保留未来扩展口。

## 关键后果与约束

- **状态与粒度的数据库级铁律**：原始作答、多模态原件清单、纠错事件与评分修订采用 SQLite `STRICT` + 触发器强制 append-only；任何时候均可通过追加 `grading_revisions` 实现改判或 `voided` 撤回，撤回后立即退出掌握度纯函数计算与题目指纹去重池。
- **人机分离与跨软件零绑定**：用户手写 `knowledge/` 原子笔记与历史 `courses/` 记录绝不被自动篡改；系统在专属可见派生目录 `_knowledge_views/` 生成只读概念状态卡（涵盖尚无原子笔记的概念锚点）、纯标准 Markdown 总览 `_Dashboard.md` 及 Obsidian 官方 `.base` 看板。
- **外部依赖的克制复用**：QMD 2.9.0（沿用 `qmd_bridge.mjs` 协议）、`llama-server`（无常驻服务下由独立按需 `model-host` 子进程配合命名管道 + Win32 JobObject + 7 分钟空闲回收托管）、`yt-dlp` 与固定版本的同目录 `pdfium.dll` 作为可控外部组件接入，核心学习闭环在外部语义组件关闭时仍 100% 可用。
