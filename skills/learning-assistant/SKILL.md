---
name: learning-assistant
description: 通过正式本机 MCP（learning-assistant-local，v3 Rust 单二进制 12 工具）或便携 CLI 开展一对一严格私教学习、知识点掌握度追踪、变式复测、多模态资料阅读与有界资料采集。不用于系统本身的软件开发。
---

# 学习助手 v3（正式版）操作指引

日常学习对话优先通过已挂载的 **`learning-assistant-local`** 本机 MCP（12 个原生 STDIO 工具）直连 SQLite WAL；低频管理命令（建主题/任务、扫描已有笔记、重建派生视图、QMD 诊断/刷新、本地与外部备份、修复）通过 `learning-assistant --root .runtime/demo` 执行（每次单行直调，不使用多行脚本、管道或命令串联）。

**写入与幂等红线**：严禁直接编辑数据库或绕过 MCP/CLI 权限限制。写入超时或结果未知时，必须先用原 `operation_key` 查 `inspect(kind="operation")` 核对回执，严禁换 key 或跨通道重发。

## 按需读取内置教学指引

首次进入对话或切换主题时，先调用 `guide(topic="entry")`（如已选定课程/主题，同时传 `subject` 获取该主题规则快照）；按需再读：

- `guide(topic="rules", subject=...)`：私教底线、简体中文教学规范、单点落点、`ErrorCause`（`slip` 默认不追踪）与 `Observation` 策略
- `guide(topic="record")`：`record` 7 个动作（含跨课教学跟进 `followup`）与 `prepare` 预览、幂等回执规范
- `guide(topic="review")`：`concept_retest`（`+1/+7` 天两连变式）与 `task_recall` 规则、`regrade` 订正
- `guide(topic="mcp")`：12 工具契约速查、跨进程防剧透与多模态/QMD 触发边界

## 12 工具分层速查

| 层级 | 工具 | 核心用途 |
| --- | --- | --- |
| **L1 只读** | `guide` | 读取分主题私教指引与指定 `subject` 规则快照 |
| **L1 只读** | `overview` | `view`: `home`/`subjects`/`tasks`/`activity`/`scope`/`concepts`；仅 `tasks` 支持 `filter` 检索标题或短键；支持按 `subject` 过滤 `home`/`subjects`/`tasks`/`activity`；`home` 同步返回未关闭跨课教学跟进 `open_followups` |
| **L1 只读** | `context` | `mode="context"` 读活动全貌及本主题 `open_followups`；`mode="search"` 跨课实时检索概念、观察及 `courses`/`knowledge` 笔记正文与双链/反链（`semantic=true` 仅全量词法 0 命中时由 QMD 语义补召回） |
| **L1 只读** | `documents` | `kind`: `note`/`material`/`submission`，`action`: `list`/`check`/`read`；material list 用 ref=任务ID 或互斥的 subject+task_key=完整短键；`mode="image"` 返回 PDF/图片多模态 `ImageContent` 及 `rendered_path`/`markdown_image` |
| **L1 只读** | `inspect` | `kind`: `concept`/`preview`/`operation`/`jobs`/`source`，查概念证据链、完整预览、原操作回执；来源可用 `subject` + `source_uri` 精确查询或 `id` 查详情 |
| **L2 会话与准备** | `session` | `action`: `start`(可选 `kind`: `study`/`concept_retest`/`task_recall`)/`freeze`/`phase`(`intake`/`reading`/`collect`/`review`)/`pause`/`resume`/`read` |
| **L2 会话与准备** | `record` | `action`: `first`(不可变首答)/`event`(澄清纠错)/`process`(过程草稿)/`propose`(暂存知识点归并/评估提案)/`observe`(诊断观察)/`followup`(跨课轻量教学跟进 `open`/`resolve`/`dismiss`)/`attach`(多模态附件) |
| **L2 会话与准备** | `history` | `action`: `find`/`read`，轻量只读历史概念检索（已取消写前 `history_review_required` 阻断；`collect` 阶段防剧透拦截） |
| **L2 会话与准备** | `prepare` | `kind`: `close`/`review`/`regrade`/`schedule`/`note`/`concept_scan`/`material_sources`/`material_attach`/`subject_rules`，生成不可截断完整 `rendered` 预览与摘要 |
| **L2 会话与准备** | `preflight` | 离线校验外网/本地采集计划与字节/条目预算（不联网） |
| **L3 确认与采集** | `confirm` | 仅接受 `confirmation_source="ai_relay"`（严禁伪造 `cli_local`）；须向用户完整展示 `rendered` 并获明确确认后再提交 |
| **L3 确认与采集** | `acquisition` | 有界采集作业 `start`/`check`/`cancel`/`retry`，产物先入候选区，需经预览确认转正 |

## 按需登记与采集资料

资料获取按复杂度分层执行，最终全部经 v3 候选区与完整预览确认入库（保持 `collect` 阶段跨进程防剧透边界）：

- **L1（v3 原生公开直下）**：公开 HTML（`http_html`）、PDF（`http_pdf`）、纯文本／代码（`http_text`）及公开 Google Slides／Docs／Drive PDF（自动规范化为导出链接并执行最多 5 跳逐跳 SSRF 安全重定向，不放开显式代理）。
- **L2（`yt-dlp` 托管字幕）**：YouTube 播放列表可先用便携 CLI `docs expand-playlist --url <URL>` 只读展开；字幕预检仅限受信 YouTube HTTPS 主机，可通过 `subtitle_language` 指定单标签或逗号分隔优先级列表（如 `en-US,en`），按“人工优先、自动兜底”仅采单条 WebVTT 原件，批量自动串行退避防 429。
- **L3（需登录态／动态页／受限 Drive → 统一 `local_import` 纳管）**：遇到 Coursera、Gradescope、Ed 等强登录态动态站，或 Google 导出返回 `auth_required_use_gdrive_or_browser`／`virus_scan_large_file_use_gdrive_or_browser` 时，不硬写爬虫，改用本机受控工具获取（受限 Drive 优先 `gdrive readonly export/download`；登录态动态页优先持久化浏览器会话如 Orca 内置浏览器或 Playwright MCP，遇登录／2FA／人机验证时交由用户在可见页面完成，严禁绕过），导出到实例外隔离目录后经 `local_import` 纳管。
- **旧版 v2 原件复用**：可通过便携 CLI 只读命令 `docs export-legacy-manifest` 校验旧 `materials.json` 与磁盘 SHA-256，生成标准批量来源与本地导入清单，零外网下载转入 v3。

### 先定位用户指定的任务

1. 按课程和标题检索，例如 `overview(view="tasks",subject="课程ID或slug",filter="Lecture 3")`。不确定课程时可省略 subject。仅 tasks 接受非空 filter，按标题或 local_key 字面子串匹配，英文忽略大小写。简称如 `L3` 查不到时，改用标题中的 `Lecture 3`。核对 subject_id、标题和完整 local_key，多个候选无法区分时询问用户。
2. 用 `documents(kind="material",action="list",subject="课程ID或slug",task_key="查询返回的完整local_key")` 查已有资料。有已转正的候选时可直接补挂，复用内容相同的最新可读版本。任务查询或关联失败时重新定位，禁止去掉任务改成仅登记到课程。
3. 短键能力见 `guide(topic="mcp").acquisition_contract.task_link_selectors`（`subject-task-key-v1`）。subject 和 task_key 必须成对非空，与旧的列表 ref 或关联 task_id 互斥。旧版只接受任务 ID 时，从已核准的查询结果直接取 id。

### 来源登记、采集与双预览确认流程

1. **主动发现与仅补缺**：AI 按用户请求主动找官方公开资料，核对课程、主题、讲次和完整来源 URL，使用 `inspect(kind="source", subject=主题ID或slug, source_uri=完整URL)` 精确查重，返回匹配数组（含 `subject_id`、`latest_allowed_revision`）；也可只传 `subject` 查询该主题。若 ID 与另一主题的 slug 冲突，核对后使用无歧义的标识。已有可读版本先核对任务关联及完整性，避免重复下载。无来源时由 AI 用 `prepare(kind="material_sources", payload={subject_id,sources:[{source_uri,title}]})` 生成完整登记预览（URL 无片段，或 `local://<逻辑路径>`；title 非空），完整原样展示 `rendered` 并获明确确认后 `confirm`。登记不下载；确认后继续查来源 ID，不要求用户找 ID 或新增常规操作。`inspect(kind="source", id=来源ID)` 查详情，不能省略 ID 当全库列表用；主题查询与 id/key 互斥，不跨主题复用来源 ID。
2. **预检与有界采集**：调用 `preflight` → `acquisition`（`start`/`check`/`cancel`/`retry`）。支持单条（≤20 MiB，1–120 秒）或批量 `items`（1–50 项，总预算 ≤256 MiB，1–1800 秒，每项独立限 ≤120 秒）。网络项 `target` 须与登记来源一致；批量允许部分失败并由原作业 `retry` 仅重跑失败项；`local_import` 批量亦可经便携 CLI `docs import` 同步生成候选并保留原逻辑来源 URI。
3. **验证候选、转正与任务关联**：先 `acquisition(action="check",job_id=...)` 或 `inspect(kind="jobs",id=...)` 检查作业状态、候选 ID、来源 URL、MIME 和原件哈希 `sha`；部分失败仅对原作业 `retry`，不能把视频链接当字幕原件。验证后调用 `prepare(kind="material_attach",payload={candidate_id,subject,task_key})`，批量时将每项同形载荷放入 `payload.items`（1–100 项）。仅课程级转正可省略任务选择器，在预览中核对 `subject_id`、任务、`original_sha` 和可选的 `text_sha`，向用户完整原样展示 `rendered` 并获明确确认后用 `confirm(confirmation_source="ai_relay")` 原子提交。同来源同哈希且与最新 `allowed` 版本一致时自动复用原 `rev`，不刷重复版本；用原任务选择器再次调用 `documents(kind="material", action="list",subject=课程,task_key=完整短键)` 核对任务下可读版本，再 `documents(kind="material", action="check")` 核对完整性，最后用 `documents(kind="material", action="read", ref=来源ID)` 检查正文可读性。登记确认不代替候选转正确认。

核验正文时，未知文本长度先省略 `range`。字符范围从 0 开始，结束位置不包含在内且不能超过文本长度。PDF 以图像查看时页码从 1 开始，例如 `documents(kind="material",action="read",ref=来源ID,mode="image",page=1)`。

采集接口标识为 **`materials-v1`**，在任意 `guide` 返回的 `acquisition_contract.interface_version` 中读取；它与学习 `policy_version`、发布号、Cargo 版本分开。旧会话在参数不兼容或恢复采集时先 `guide(topic="mcp")`，读取 `acquisition_contract` 的规则与可直接替换占位符的 `examples`，再刷新 `tools/list`，必要时重连 MCP；不能保证客户端主动清除缓存。`prepare` schema 尽量内联资料载荷，但客户端仍显示 `unknown` 时使用工具说明和该 guide 的示例，不猜字段。

`preflight` 两种模式互斥：单条传 `source_id`、五种合法 `source_type` 之一和 `selection:[一个完整目标]`；多项传 `items:[{source_id,source_type,target,subtitle_language?}]`，省略顶层单条字段。`source_id` 是登记记录 ID，不是域名、URL、任务 ID 或 `lecture-3-slides` 名称；`selection`/`target` 是完整 URL（本地为实例外绝对文件路径），不是资料名称。公开 Google Slides 用 `http_pdf`，YouTube 字幕用 `yt_dlp_subtitle`；其余合法值是 `http_html`、`http_text`、`local_import`，不存在 `web`。`limits` 必填：`max_bytes` 为正数，`max_items>=1` 且不小于实际条数；`timeout_seconds` 默认 30 秒。单条字节上限 20971520，批量总计上限 268435456；其余时间与条数限制见上文。错误按 `preflight.selection`、`limits`、`source_type`、`source_id`、`target` 区分，批量标出从 0 开始的 `items[n]`；按错误指引恢复，参数拒绝不代表已下载。

核对官方来源并经登记预览确认后，将实际来源 ID 和完整登记 URL 替换到以下离线批量预检中。示例只说明接口形状，不能据此认定已发现官方出处或已下载成功。

```json
{
  "items": [
    {"source_id":"<Slides来源ID>","source_type":"http_pdf","target":"https://docs.google.com/presentation/d/<Slides文档ID>/edit"},
    {"source_id":"<字幕来源ID>","source_type":"yt_dlp_subtitle","target":"https://www.youtube.com/watch?v=<视频ID>","subtitle_language":"en-US,en"}
  ],
  "limits":{"max_bytes":41943040,"max_items":2},
  "timeout_seconds":240
}
```

最小单条例：`{"source_id":"<已登记来源ID>","source_type":"http_pdf","selection":["https://example.com/lecture.pdf"],"limits":{"max_bytes":20971520,"max_items":1}}`。`collect`／暂停 collect 的防剧透、权限、网络、路径、预算及双预览确认边界保持不变；不新增通用爬虫或另写下载器。

## 核心教学闭环（不要跳步）

1. **开场定位、活动绑定与按需预检**：`overview(view="home")` 看主题、任务、待处理教学跟进（`open_followups`）、活跃概念与复习队列，先承接上讲遗留跟进点。用户明确开始新任务时，先以 `session(action="start", task_id=..., operation_key=...)` 建立活动并核对回执中的活动 ID；续接先用 `session(action="read", activity_id=...)` 核对已有活动，用户明确恢复暂停活动时再用 `session(action="resume", activity_id=..., operation_key=...)`，沿用原活动。
   - **Lecture 新讲次（AI 备课 → 预检 → 学习者看资料 → 读后讨论）**：
     1. **AI 备课**：若课程规则要求备课，模型先按本讲资料清单完整读取已选、获授权且可读的教学资料，开场简要说明 AI 已读范围与缺项（注意：这是 AI 备课，不要求学习者先看资料再做预检）。
     2. **课前预检（`intake`）**：已有活动 ID 后做 1–2 题具体诊断预检（一次一题，不剧透答案，不落正式错题账），依据真实预检作答调用 `record(action="observe")`，将 `activity_id`、`kind="baseline"`、`evidence` 放入 `payload`，每条逻辑记录保留固定 `operation_key`；续接处于 `reading` 或后续阶段时不重做。调用结构如下，占位符须替换成已核对的活动 ID、真实作答及帮助条件、该记录的操作键：

     ```json
     {
       "action": "observe",
       "payload": {
         "activity_id": "<活动ID>",
         "kind": "baseline",
         "evidence": "<真实预检作答及帮助条件>"
       },
       "operation_key": "<本条诊断记录的固定操作键>"
     }
     ```

     3. **交还学习者看资料（`reading`）**：预检完成后，调用 `session(action="phase", activity_id=..., phase="reading", operation_key=...)`，给出本讲官方视频/教材等主要学习入口及预检暴露出的关注点，**把节奏交还学习者自行看视频/读教材**（期间可随时提问或 `pause`，不直接强推正式练习题）。
     4. **读后讨论与必要检验**：学习者看完资料回来后，围绕课程规则要求的核心机制（如 3–5 条关键机制）与实际疑问开展讨论；若暴露出需下讲/作业衔接确认的盲区但暂不进入正式考核，用 `record(action="followup", payload={"op":"open", ...})` 记录跨课教学跟进（不强建空占位概念，不污染 `+1/+7` 复测队列）；需要正式检验理解并留档概念证据/错题追踪时，再进入下方第 2 步冻题收首答；若某讲次仅讨论收尾且无新增正式题，也可在讨论结束后进入 `review` 并准备收尾。
   - **Lab / HW / 习题任务**：已有明确题面，不做空泛的口头自评问卷；按课程规则区分“直接冻题收首答”与“独立编程作业先自行完成、求助或审阅时再介入”。
2. **冻题、展示图文与防剧透收答**：需要收集正式首答时，在上一步已建立或恢复的活动上调用 `session(action="freeze", activity_id=..., questions=[...])` → `session(action="phase", activity_id=..., phase="collect")` → 批量收集全部首答并用 `record(action="first")` 落盘（此期间跨进程禁止读取历史错因、笔记与答案）。续接已处于 collect 的活动时沿用冻结题，不重复 start 或 freeze。普通 `study` 活动冻题时**不要填写 `question.item_id`**（仅 `concept_retest` / `task_recall` 绑定复习项时传入）。
   - **默认教学语言**：全程使用简体中文出题、讲解、点评与收尾总结；遇到英文原版教材、讲义或作业题时，翻译或转述为简体中文呈现，代码、标识符与必要专业术语可保留原文或括注。
   - **默认 `seenness`**：新任务/新习题中，只要学习者未说明曾见过或做过原题，首答 `seenness` 默认记为 **`unseen`**（明确见过或复用原题记 `seen`，仅历史缺失才记 `unknown`）。
   - **图文直贴与代码排版**：无论做题需要看题图，还是讲解时觉得资料中有合适的图例，在允许读资料的阶段调用 `documents(mode="image")` 拿到 `rendered_path` / `markdown_image` 后直接以 Markdown 图片贴入会话让学习者看到；展示从 PDF 提取的代码时保持清晰多行缩进。
3. **反馈、查旧坑与暂存**：进入 `session(action="phase", phase="review")` → 统一讲解纠错（追加 `record(action="event")`），按需用 `history` / `context(mode="search", semantic=true)` 实时检索过往讲次笔记、双链/反链与跨课关联，用 `record(action="followup")` 记录或闭环（`resolve`/`dismiss`）轻量教学跟进，对话中顺手用 `record(action="propose")` 暂存正式知识点新建/归并/单点评估提案。
4. **完整预览与集中确认**：调用 `prepare(kind="close" | "review" | "note" | "regrade" | "subject_rules")` → **完整原样展示 `rendered` 给用户**（顶部含中文摘要表、只读教学跟进摘要或变更前后对照，普通讲次收尾无新增概念/评估属正常情况，下方含完整结构化明细，不得截断或口头概括替代）→ 等用户明确确认后调用 `confirm(confirmation_source="ai_relay")` → 自动联动任务进度、投递受管笔记并重建 `_knowledge_views/` 派生看板。
