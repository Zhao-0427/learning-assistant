# ADR 0007：v3 三层分层资料获取与批量入库架构

- **日期**：2026-12-20
- **状态**：已采纳并完成源码实现与隔离验收（正式便携安装更新待单独发布授权）

## 背景与问题

在多来源课程资料接入场景中，需要解决以下核心问题：

1. **Google Slides / Docs / Drive 公开课件无法自动下载**：v2 禁止跨 URL 重定向，v3 沿用 `redirect(Policy::none())`；实测 Google Slides `/export/pdf`（307 → `doc-*.googleusercontent.com`）与 Drive `/uc?export=download`（303 → `drive.usercontent.google.com`）只需 1 跳重定向即可返回 `200 OK` PDF。
2. **逐条操作摩擦过大且缺少纯文本类型**：单次 `preflight` 仅限 1 项、`material_attach` 仅限 1 条候选、缺少面向 GitHub Raw 源码的 `http_text`，`local_import` 存在纯本地来源登记死锁与磁盘路径覆盖 `source_uri` 的漂移问题。
3. **外部工具与 YouTube 字幕采集脆性**：重解析点一刀切拒绝 Scoop `apps\yt-dlp\current` 联接；`yt-dlp` 缺省宽泛通配易触发 429、硬禁播放列表且吞掉 `stderr`。
5. **强登录态动态站点（如 Coursera、Gradescope）边界**：纯程序实现登录态复用与动态 SPA 抓取复杂度极高、站点改版即失效。

## 候选方案对比

| 方案 | 优点 | 缺点与风险 | 结论 |
| --- | --- | --- | --- |
| **A. 全部塞进 Rust 爬虫 + 内嵌无头浏览器** | 单二进制自包含 | 需维护登录态/Cookie/站点专用解析器、依赖极重、违背 v3 轻量单二进制原则且易因改版失效 | 放弃 |
| **B. 引入独立第三方 AI 浏览器框架（如 Browser-Use / Stagehand）** | 封装了一层代理循环 | 在现有大模型与浏览器之间多套一层代理与额外依赖，增加维护和 token 消耗 | 放弃 |
| **C. 三层分层获取（L1 Rust 原生 + L2 `yt-dlp` 托管 + L3 本机 `gdrive` / 持久化浏览器）→ 统一批量 `local_import` 纳管** | 各层各司其职、零新增 Cargo 依赖、零数据库 Schema 迁移、12 个 MCP 工具不变、不碰脆弱站点爬虫 | 需要明确分层规范并加固重定向/跨进程锁/外部路径边界 | **采纳** |

## 决策与关键边界

1. **三层分工与统一收口**：
   - **L1（v3 Rust 原生）**：覆盖公开 HTML、`http_pdf`、新增 `http_text` 及公开 Google Slides/Docs/Drive 自动导出；采用**禁显式代理（`no_proxy`）+ 手写最多 5 跳逐跳 DNS/IP SSRF 校验重定向**；Google 导出链全类型拦截 `accounts.google.com` 登录页与病毒扫描确认页，返回结构化回退错误码（`auth_required_use_gdrive_or_browser` / `virus_scan_large_file_use_gdrive_or_browser`）。
   - **L2（`yt-dlp` Win32 JobObject 托管）**：入口严格收窄至受信 YouTube HTTPS 主机白名单 + DNS 复核；新增只读 `docs expand-playlist`；字幕采用“人工优先、自动兜底”单轨优先级与批量串行间隔防 429，隔离捕获 `stderr` 诊断日志与 429 识别，WebVTT 清洗保留时间轴后的纯数字正文。
   - **L3（AI 辅助外部获取 → `local_import`）**：受限/超大 Drive 优先复用本机 `gdrive readonly export/download`；Coursera/Gradescope 等登录态动态页由模型驱动本机持久化浏览器（优先 Orca 内置浏览器，非 Orca 客户端回退 Playwright MCP），遇登录/2FA/人机验证由用户在可见页面人工完成（绝不绕过），导出至实例外目录后统一经 `local_import` 预览入库。
2. **批量化与零 Schema 迁移（保持 Schema 5 & 12 MCP 工具）**：
   - `preflight`/`acquisition` 支持 1–50 项批量计划（单件 ≤20 MiB、单批 ≤256 MiB、1–1800s，每项上限 ≤120s），共享字节计数器按读取实时扣减（含跳转体与失败项），支持局部失败后由原作业 `retry` 仅重跑未完成项；
   - 通过 `<root>/locks/acq-job-<id>.lock` 操作系统级跨进程排他锁替代进程内集合，根治多进程并发 `stale` 误判与抢跑；
   - `prepare(kind="material_attach")` 复用既有 `preview_kind='material_attach'` 支持 1–100 项一次完整预览与单事务提交，同来源同哈希且与最新 `allowed` 版本一致时复用 `rev`；
   - `material_sources` 支持公网无片段 URL 与 `local://<path>` 逻辑来源；网络项强制校验 `target` 与登记来源一致，`local_import` 保留逻辑来源不漂移。
3. **路径安全精准分层与 v2 只读导入**：
   - 实例内部受管路径继续严格执行 `db::reject_reparse`；
   - 只读外部工具（`LA_YTDLP_BIN`/`LA_PDFIUM_DLL`）与 `local_import` 源文件先验本地盘符与云占位属性、允许穿透 Scoop `current` 等本地 junction，但严禁指向当前实例受管目录；
   - 新增只读 CLI `docs export-legacy-manifest` 解析 v2 `materials.json`（含 `files` 冲突改名映射）与 SHA-256 核验，`--out` 拒重解析点与目录穿越，零外网请求打通历史原件复用。

## 影响与后续

- 同步更新 `v3/src/`、`v3/docs/slice5.md`、`docs/specs/2026-12-18-v3-rust-architecture-spec.md`、`skills/learning-assistant/SKILL.md` 及内置 `guide`。
- `yt-dlp` 内部对 YouTube CDN 的二次网络请求仍由外部工具自行处理，通过入口收窄至受信 YouTube HTTPS 主机控制风险。
- 正式便携安装目录 `.runtime/demo` 与正式数据根 `.runtime/demo` 的切换与资料落地遵循单独发布与预览确认授权。
