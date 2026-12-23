# Learning Assistant (v3)

一个面向公开课自学与错题复盘的**本地知识管理与学习记录工具**（v3 Rust 单二进制核心）。  
用于结构化沉淀学习进度、错题/首答记录、课程资料索引与周期性复习，同时支持命令行（CLI）与原生 **STDIO MCP** 协议接入本地 AI 学习助手。

> **说明**：本项目源自个人 CS 公开课自学实践，开发过程中深度结合 AI 编程工具协作完成模块落地，本人负责需求拆解、架构边界收敛、数据安全约束与回归验收。本仓库为公开展示版，不包含任何个人真实学习记录或课程附件。

---

## 核心设计亮点

1. **从常驻 HTTP 服务收敛为无监听端口单二进制**
   - 早期原型（v2）基于 Python / FastAPI 提供本地 HTTP 服务，存在常驻进程维护偏重、本地端口长期暴露等问题；
   - v3 重构为**单一 Rust 可执行文件**，通过 CLI 与原生 **STDIO MCP**（标准输入输出通信）按需拉起、直连本地 SQLite（WAL 模式），无需开启任何本地监听端口，缩小本地暴露面。
2. **显式数据目录隔离（防误操作）**
   - CLI 与 MCP 均**强制要求显式传入 `--root <data-dir>`**（缺省即拒绝执行，无隐式默认正式目录），避免调试、测试或临时运行污染正式学习数据。
3. **写前预览确认与防错写边界**
   - 关键学习状态与记录变更采用**写前完整预览 → 明确确认**流程（`v3/src/preview.rs`），保留原始首答记录防止意外覆盖，并通过幂等操作键（`operation_key`）防止异常重试造成重复写入；
   - 内置备份与校验能力（`v3/src/backup.rs`），支持数据一致性检查。
4. **安全边界说明**
   - 本工具定位为本机单用户离线数据核心，遵循同系统账户下的本地文件访问边界，默认不监听网络端口。

---

## 项目结构

```text
learning-assistant/
├── v3/
│   ├── Cargo.toml / Cargo.lock      # Rust 2024 单二进制工程配置
│   ├── src/
│   │   ├── cli.rs                   # 命令行入口（强制 --root 校验）
│   │   ├── mcp.rs                   # 原生 STDIO MCP 服务端（12 工具）
│   │   ├── db.rs / objects.rs       # SQLite WAL 持久化与内容对象存储
│   │   ├── preview.rs / contract.rs # 写前预览确认与幂等契约
│   │   ├── mastery.rs / review.rs   # 知识点掌握度与周期复习逻辑
│   │   ├── documents.rs / acquisition.rs # 资料解析与分层采集
│   │   └── backup.rs / evidence.rs  # 本地备份校验与证据留存
│   ├── sql/                         # 数据库 Schema 定义
│   └── tests/                       # 单元与端到端隔离回归测试（合成夹具）
├── skills/learning-assistant/       # 配套 Agent 使用规范（SKILL.md）
├── docs/
│   ├── adr/                         # 架构决策记录（ADR 0006–0008）
│   └── specs/                       # v3 Rust 架构规格说明
└── LICENSE                          # MIT License
```

---

## 快速开始

### 环境要求
- Rust 工具链（支持 Rust 2024 edition）与 C/C++ 链接工具（本仓库已在 Windows MSVC 环境验证；部分端到端回归测试会调用 PowerShell / Node.js）。

### 构建与初始化隔离演示目录

```powershell
# 首次构建（联网拉取 Cargo.lock 锁定依赖）
cargo fetch --locked --manifest-path v3/Cargo.toml
cargo build --manifest-path v3/Cargo.toml

# 如本地已有 Cargo 缓存，可全程离线构建
cargo build --offline --manifest-path v3/Cargo.toml

# 查看帮助并初始化独立的本地演示数据目录（不会影响其他路径）
./v3/target/debug/learning-assistant --root .runtime/demo --help
./v3/target/debug/learning-assistant --root .runtime/demo init

# 以无端口 STDIO 模式启动 MCP 服务
./v3/target/debug/learning-assistant --root .runtime/demo mcp
```

### 运行测试

```powershell
# 运行核心单元测试与隔离集成测试（默认跳过需外部 PDFium 动态库的 2 项测试）
cargo test --manifest-path v3/Cargo.toml

# 离线模式（需本地已有依赖缓存）
cargo test --offline --manifest-path v3/Cargo.toml
```

> 当前公开版离线回归基线：**81 passed, 0 failed, 2 ignored**（2 项 PDF 渲染测试依赖外部 PDFium 动态库，默认显式忽略）。如需运行这两项测试，可先通过环境变量注入兼容的 PDFium 共享库路径：
> ```powershell
> $env:LA_TEST_PDFIUM_DLL = '<path-to-pdfium-library>'
> cargo test --manifest-path v3/Cargo.toml --test slice0_tech_probes pdfium_native_text_and_png -- --ignored
> cargo test --manifest-path v3/Cargo.toml --test slice5_materials_multimodal complete_isolated_multimodal_workflow -- --ignored
> ```

---

## 架构与设计文档

- [v3 Rust 架构规格说明](docs/specs/2026-12-18-v3-rust-architecture-spec.md)
- [ADR 0006：面向概念的 v3 Rust 核心架构](docs/adr/0006-v3-rust-concept-centric-architecture.md)
- [ADR 0007：分层资料采集机制](docs/adr/0007-v3-tiered-material-acquisition.md)
- [ADR 0008：辅导笔记检索与追问机制](docs/adr/0008-v3-tutor-note-retrieval-and-followups.md)

## License

本项目采用 [MIT License](LICENSE) 开源。
