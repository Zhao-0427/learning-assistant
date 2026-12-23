# Slice 5 资料与附件实现约定

## 数据及确认边界

Schema 5 扩展 submission_files 的页数与图片尺寸，并新增 acquisition_candidates / acquisition_errors。所有新增表为 STRICT，引用对象及作业使用外键。候选原件不可修改或删除；资料转正使用 prepare material_attach → 完整 rendered → confirm，确认会验证原件哈希并生成 material_versions。原件和提取正文分别保存在 CAS，采集成功不会自行创建正式版本。

协调器确认的附件规则：仅所属活动为 collect 且 attempt 从未有 grading_revisions 时可追加；业务事务与 SQL 触发器双重检查。进入 review/closed 或有任何评分版本（包括撤回）即拒绝，UPDATE/DELETE 永久禁止。既有实例须使用隔离备份进行后续迁移，本切片不原位升级正式实例。

## 入口

- MCP record(action=attach,payload={attempt_id,path},operation_key)；CLI record attach --input-json FILE。
- MCP documents(kind=material|submission,action=list|check|read,ref,mode=text|image,page_start,page_end,page,max_dim,range)。submission 的 ref 为 attempt_id:ordinal。range 为字符起止位置，页码从 1 开始。所有读取受 collect 防剧透门禁控制。
- CLI docs list/check/read ID --mode text|image --page N --page-end N；docs import --input-json FILE 仅接受 local_import 单条或批量计划，同步产生候选；docs expand-playlist --url URL [--max-items 100] [--timeout-seconds 60] 只读展开受信 YouTube 播放列表；docs export-legacy-manifest 只读核验 v2 materials.json 并输出标准来源与导入清单。
- preflight 接受 http_html、http_pdf、http_text、local_import 和 yt_dlp_subtitle。单条 selection 限一项、20 MiB、1–120 秒。批量 items 限 1–50 项、256 MiB、1–1800 秒。每项网络请求最多 120 秒且受整批截止时间约束。每轮执行按已读字节扣减预算，含跳转响应体和失败项，重试跳过已完成索引并扣除其原件大小。
- 网络目标须与 source_id 的登记地址一致，允许对应 Google 导出地址。拒绝跳转至 Google 账号页，Google 文本和 PDF 导出拒绝登录及病毒扫描确认页。字幕及播放列表限定受信 YouTube HTTPS 主机，保留入口 DNS 复核，按人工优先、自动兜底仅采单条 WebVTT 原件并派生清洗正文（保留时间轴之后的纯数字正文）。
- local_import 仅读取当前实例以外的本地常规文件，且候选与转正保留登记的逻辑来源 URI（不覆盖为磁盘路径）。Windows 逐级复核本地卷、云占位属性及 junction 目标（放行 Scoop current 等只读外部工具与源文件，实例内部路径继续严禁重解析点）。docs export-legacy-manifest 优先按 v2 files 映射核对冲突改名文件，--out 仅可在两个数据目录外无重解析点的路径新建文件。
- MCP acquisition start/check/cancel/retry，最多三次重试；prepare(kind=material_attach) 支持单条 {candidate_id,task_id?} 或批量 {items:[...]}（1–100 项），CLI 对应 prepare material-attach --input-json FILE；确认在单事务内原子提交，同来源同哈希且与最新 allowed 版本一致时复用已有 rev，传 task_id 时幂等关联同一主题的指定任务。任务下已关联的可读版本通过 documents(kind=material,action=list,ref=任务ID) 核对。
- 来源登记通过 MCP prepare(kind=material_sources,payload={subject_id,sources:[{source_uri,title}]}) 或 CLI prepare material-sources --input-json FILE，source_uri 支持公网无片段 URL 与受控逻辑来源 local://<path>；确认后才能按来源 ID 预检。登记仅写来源元数据。

## 技术选择与安全约束

复用现有 CAS、事务和预览回执；documents.rs 负责格式/阅读，acquisition.rs 单独承载下载状态机，避免将外部执行逻辑混入阅读器。使用锁定依赖 image 的解码器、dom_smoothie Readability、reqwest 流式响应及 pdfium-render；未增加依赖。Schema 5 与 12 个 MCP 工具保持不变。

PDFium 0.9.7 使用进程级全局绑定，重复 bind_to_library 会报 PdfiumLibraryBindingsAlreadyInitialized。因此绑定通过 Mutex + OnceLock 初始化一次，重复请求复用同一 Pdfium；绑定后拒绝换 DLL。顺序为显式参数、LA_PDFIUM_DLL、当前可执行目录；LA_TEST_PDFIUM_DLL 仅单元测试编译可用。集成测试使用子进程 LA_PDFIUM_DLL 指向 TempDir 中只读复制的 DLL。缺失 DLL 时 PDF 校验/阅读失败关闭，不降级成未经验证的 PDF。

HTTP 默认拒绝私网、链路本地、回环、未指定、CGNAT 及组播地址；禁显式代理（no_proxy），手写最多 5 跳逐跳重定向循环（每跳重新校验 URL/DNS/公网 IP 并 resolve_to_addrs 绑定当跳解析地址）。生产 MCP/CLI 无回环开关；测试通过 Rust Policy 显式注入。响应按 chunk 实时扣减共享字节预算，DNS/下载整体受共享截止时间限制。取消会丢弃下载 future；重试以 retries 作为执行代号，旧执行不能发布新一轮结果。

yt-dlp 使用 --ignore-config、--proxy ""、固定字幕参数及隔离输出目录，入口限定受信 YouTube HTTPS 主机并做 DNS 复核（其内部对 YouTube CDN 的网络请求仍由外部工具自行处理）；不通过 shell 拼接 URL。Win32 CreateProcessW 以 CREATE_SUSPENDED | CREATE_NO_WINDOW 创建，先加入 KILL_ON_JOB_CLOSE JobObject 再 ResumeThread，避免子进程逃逸窗口，stdout 关闭或写隔离文件、stderr 重定向至隔离日志文件以免污染 MCP stdout，非零退出回传退出码与日志尾部摘要并识别 429 限流。取消、超时、超额及其他错误均依 RAII 关闭 JobObject。后台线程持有 locks/acq-job-<id>.lock 的操作系统级跨进程排他锁；仅 running 且能非阻塞取得该锁时标记 stale，retry 在事务中取得同一把锁后才允许接管。

## 验证证据范围

