---
date: 2026-12-18
status: approved
baseline: main@faddf83
interface_checked: 2026-12-19
adr: docs/adr/0006-v3-rust-concept-centric-architecture.md
---

# 学习助手 v3（Rust 单二进制 + 概念粒度内核）详细架构与接口规格

> 本文档基于《学习助手重构需求简报（修订版）》、最新主线实证基线 `main@faddf83`（含阶段九～十二 QMD 2.9.0、Obsidian `.base` 实机验收及 ADR `0004`/`0005`）与前置探针/架构设计成果编写，**已于 2026-12-18 获用户终审确认，作为第 7 节各切片实施与验收的权威基线**。

> **阅读范围与接口校准（2026-12-19）**：批准日期与 `baseline` 记录原设计依据，不代表当前实现或正式安装版本。第 1～4 节保留设计目标、DDL 草案与机制约束，第 6～7 节保留技术探针和切片验收计划；它们不证明各项已实现、已验收或已正式采用。第 5 节及文内 CLI 示例已按当前 `v3/src/mcp.rs`、`cli.rs` 和领域类型核对；实际调用仍以当前 MCP schema、CLI 帮助及运行时校验为准。实现、隔离验证和正式切换分别留证，维护流程见 项目维护指南。

---

## 1. 设计目标与不可退让底线

1. **精准到单个知识点，零漏报、零连坐**（样例 A）：`Concept` 作为轻量一等实体独立于是否已建原子笔记；同一作答按 `(attempt_id, concept_id)` 分别落点，对的记正面证据、错的仅标该单点。
2. **单一真相，状态处处一致**（样例 B）：彻底取消 `issue.status` 与 `error_track.status` 双轨；每个 `Concept` 的 `MasteryState` 由有效账本经唯一纯函数实时推导，同步驱动对话查询与本地派生视图；`slip`（纯笔误）默认只留档不入待复测；随时可追加 `grading_revisions` 改判或 `voided` 撤回。
3. **知识防碎片可生长 + 多形态统一承接**（样例 C）：跨任务/跨主题（公开课、书籍、刷题、专题）遇到同一核心概念汇入同一个 `Concept`；新理解与笔记增量经完整预览集中确认后归并，绝不每学一个任务机械产出碎笔记。
4. **严守一对一严格私教底线并补齐第 4/5 项体验**：
   - 不剧透答案（批量首答阶段跨进程统一拦截 rubric/答案/提示性旧错）、首答与帮助条件不可篡改、区分独立正确与提示后改对、变式复测独立过关才算真掌握、关键记录变更前完整预览并等待确认；
   - 借助 `Observation` 持久化课前摸底（动态调节脚手架起步深度并逐步撤除，防范过度脚手架）、卡死/认知超载信号（降载切小步）与跨越旧坑里程碑（以具体历史证据给出 *Wise Feedback* 正向反馈）。
5. **保留并升维 `faddf83` 实证资产，大幅削减非教学复杂度**：
   - 单一 Rust 可执行文件 `learning-assistant.exe`（配同目录固定版本 `pdfium.dll`）直连 SQLite WAL，提供 `mcp`（STDIO）与直接 CLI 子命令入口（没有名为 `cli` 的外层子命令，未来需 Web UI 再加 `serve`），消灭双 Python venv、8766 常驻后台服务与 869 行切版脚本；
   - 继承「人机分离派生目录 + 标准总览 MD + Obsidian `.base`」与「QMD 2.9.0 薄适配 + 按需模型托管 + 词法优先降级」全部实证红线；取消旧版写前强阻断 `history_review_required` 四步仪式；将本机 MCP 从 33 个工具瘦身至 **12 个**高内聚工具；

---

## 2. 数据模型与 SQLite v3 强 Schema DDL

使用 SQLite `STRICT` 表 + `FOREIGN KEY` + `CHECK` + append-only 触发器 + FTS5（`trigram`），彻底取消旧版无 Schema `entities(data JSON)` EAV 宽表与过载 `metadata` KV 表。以下 DDL 已在 SQLite 3.50.4 内存样例上完成首答保护、评分封口、别名冲突、空 `graded` 拒绝与 `voided` 撤回验证。

### 2.1 核心约束约定
- ID 为实例内 UUID 文本；时间戳为 UTC 毫秒整型；复习日程 `study_day`/`due_day` 为按冻结时区计算的本地日序号；SHA 均为 64 位小写十六进制；版本号从 `1` 起递增。
- 所有数据库连接强制开启 `PRAGMA foreign_keys=ON; PRAGMA recursive_triggers=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA busy_timeout=250;`。
- 物理对象沿用内容寻址布局 `objects/<sha[:2]>/<sha>`，只登记永久引用字节，禁止覆盖或在线删除。
- **7 核心实体 + 1 诊断观察**：`subjects`、`tasks`、`activities`、`concepts`（+ `aliases`）、`attempts`（+ `questions`/`submission_files`/`answer_events`/`grading_revisions`）、`concept_assessments`、`review_items`（+ `recall_events`）、`observations`。

### 2.2 完整 DDL 草案

以下 SQL 保留批准时的设计草案，不是当前建库／迁移脚本。当前表、约束与触发器见 [schema_v3.sql](../../v3/sql/schema_v3.sql)，连接与兼容性检查见 [db.rs](../../v3/src/db.rs)；产品版本 v3、SQL 文件名和 SQLite `user_version` 是不同概念。当前 `CURRENT_SCHEMA_VERSION` 为 5；活动数据库枚举兼容保留旧阶段值，而 MCP 的 `SessionPhase` 接受 `intake/reading/freeze/collect/review`。调用阶段参数按第 5 节，不从下面的草案枚举推断。

```sql
PRAGMA foreign_keys = ON;
PRAGMA recursive_triggers = ON;
PRAGMA journal_mode = WAL;
PRAGMA synchronous = FULL;

BEGIN IMMEDIATE;

-- 1. 实例元信息与不可变内容寻址对象表
CREATE TABLE instance (
  singleton      INTEGER PRIMARY KEY CHECK (singleton = 1),
  uuid           TEXT NOT NULL UNIQUE,
  epoch          TEXT NOT NULL,
  fact_seq       INTEGER NOT NULL DEFAULT 0 CHECK (fact_seq >= 0),
  timezone       TEXT NOT NULL,
  policy_version INTEGER NOT NULL CHECK (policy_version > 0)
) STRICT;

CREATE TABLE objects (
  sha        TEXT PRIMARY KEY CHECK (length(sha) = 64 AND sha NOT GLOB '*[^0-9a-f]*'),
  bytes      INTEGER NOT NULL CHECK (bytes >= 0),
  created_ms INTEGER NOT NULL
) STRICT;

-- 2. 学习主题、任务、活动与资料范围
CREATE TABLE subjects (
  id        TEXT PRIMARY KEY,
  kind      TEXT NOT NULL CHECK (kind IN ('course', 'book', 'topic')),
  title     TEXT NOT NULL CHECK (length(trim(title)) > 0),
  slug      TEXT NOT NULL UNIQUE,
  rules_sha TEXT NOT NULL REFERENCES objects(sha),
  version   INTEGER NOT NULL CHECK (version > 0)
) STRICT;

CREATE TABLE tasks (
  id         TEXT PRIMARY KEY,
  subject_id TEXT NOT NULL REFERENCES subjects(id),
  local_key  TEXT NOT NULL,
  title      TEXT NOT NULL CHECK (length(trim(title)) > 0),
  progress   TEXT NOT NULL CHECK (progress IN ('pending', 'active', 'partial', 'done')),
  version    INTEGER NOT NULL CHECK (version > 0),
  UNIQUE (subject_id, local_key)
) STRICT;

CREATE TABLE activities (
  id           TEXT PRIMARY KEY,
  task_id      TEXT NOT NULL REFERENCES tasks(id),
  kind         TEXT NOT NULL CHECK (kind IN ('study', 'concept_retest', 'task_recall')),
  phase        TEXT NOT NULL CHECK (phase IN ('precheck', 'reading', 'collect', 'feedback', 'paused', 'closed', 'cancelled')),
  resume_point TEXT,
  rules_sha    TEXT NOT NULL REFERENCES objects(sha),
  started_ms   INTEGER NOT NULL,
  closed_ms    INTEGER,
  version      INTEGER NOT NULL CHECK (version > 0),
  CHECK ((phase IN ('closed', 'cancelled')) = (closed_ms IS NOT NULL)),
  UNIQUE (id, task_id)
) STRICT;
CREATE INDEX idx_activities_resume ON activities(task_id, phase, started_ms);

CREATE TABLE materials (
  id         TEXT PRIMARY KEY,
  subject_id TEXT NOT NULL REFERENCES subjects(id),
  source_uri TEXT NOT NULL,
  title      TEXT NOT NULL,
  UNIQUE (subject_id, source_uri)
) STRICT;

CREATE TABLE material_versions (
  material_id  TEXT NOT NULL REFERENCES materials(id),
  rev          INTEGER NOT NULL CHECK (rev > 0),
  original_sha TEXT NOT NULL REFERENCES objects(sha),
  mime         TEXT NOT NULL,
  text_sha     TEXT REFERENCES objects(sha),
  captured_ms  INTEGER NOT NULL,
  access       TEXT NOT NULL CHECK (access IN ('allowed', 'revoked', 'restricted')),
  PRIMARY KEY (material_id, rev)
) STRICT;

CREATE TABLE task_materials (
  task_id     TEXT NOT NULL REFERENCES tasks(id),
  material_id TEXT NOT NULL,
  rev         INTEGER NOT NULL,
  locator     TEXT NOT NULL,
  PRIMARY KEY (task_id, material_id, rev, locator),
  FOREIGN KEY (material_id, rev) REFERENCES material_versions(material_id, rev)
) STRICT;

CREATE TABLE completed_ranges (
  activity_id    TEXT NOT NULL,
  task_id        TEXT NOT NULL,
  material_id    TEXT NOT NULL,
  rev            INTEGER NOT NULL,
  locator        TEXT NOT NULL,
  completed_part TEXT NOT NULL,
  snapshot_sha   TEXT NOT NULL REFERENCES objects(sha),
  approved       INTEGER NOT NULL CHECK (approved IN (0, 1)),
  PRIMARY KEY (activity_id, material_id, rev, locator, completed_part),
  FOREIGN KEY (activity_id, task_id) REFERENCES activities(id, task_id),
  FOREIGN KEY (task_id, material_id, rev, locator) REFERENCES task_materials(task_id, material_id, rev, locator)
) STRICT;
CREATE INDEX idx_scope_by_task ON completed_ranges(task_id, approved, snapshot_sha);

-- 3. 知识点一等实体、别名与诊断观察
CREATE TABLE concepts (
  id        TEXT PRIMARY KEY,
  canonical TEXT NOT NULL CHECK (length(trim(canonical)) > 0),
  name_key  TEXT NOT NULL UNIQUE,
  note_path TEXT UNIQUE CHECK (note_path GLOB 'knowledge/*.md'),
  path_key  TEXT UNIQUE,
  version   INTEGER NOT NULL CHECK (version > 0),
  CHECK ((note_path IS NULL) = (path_key IS NULL))
) STRICT;

CREATE TABLE aliases (
  alias_key  TEXT PRIMARY KEY,
  display    TEXT NOT NULL,
  concept_id TEXT NOT NULL REFERENCES concepts(id)
) STRICT;
CREATE INDEX idx_aliases_owner ON aliases(concept_id);

CREATE TRIGGER trg_name_guard BEFORE INSERT ON concepts
WHEN EXISTS (SELECT 1 FROM aliases WHERE alias_key = NEW.name_key)
BEGIN SELECT RAISE(ABORT, 'alias collision'); END;

CREATE TRIGGER trg_rename_guard BEFORE UPDATE OF name_key ON concepts
WHEN EXISTS (SELECT 1 FROM aliases WHERE alias_key = NEW.name_key)
BEGIN SELECT RAISE(ABORT, 'alias collision'); END;

CREATE TRIGGER trg_alias_guard BEFORE INSERT ON aliases
WHEN EXISTS (SELECT 1 FROM concepts WHERE name_key = NEW.alias_key)
BEGIN SELECT RAISE(ABORT, 'name collision'); END;

CREATE TRIGGER trg_alias_immutable BEFORE UPDATE ON aliases
BEGIN SELECT RAISE(ABORT, 'replace alias explicitly'); END;

CREATE TABLE observations (
  id          TEXT PRIMARY KEY,
  activity_id TEXT NOT NULL REFERENCES activities(id),
  concept_id  TEXT REFERENCES concepts(id),
  kind        TEXT NOT NULL CHECK (kind IN ('baseline', 'confusion', 'overload', 'milestone')),
  evidence    TEXT NOT NULL CHECK (length(trim(evidence)) > 0),
  at_ms       INTEGER NOT NULL
) STRICT;
CREATE INDEX idx_observations_concept ON observations(concept_id, at_ms);

-- 4. 统一复习队列与短检索事件
CREATE TABLE review_items (
  id           TEXT PRIMARY KEY,
  kind         TEXT NOT NULL CHECK (kind IN ('concept_retest', 'task_recall')),
  concept_id   TEXT REFERENCES concepts(id),
  task_id      TEXT REFERENCES tasks(id),
  due_day      INTEGER,
  step         INTEGER NOT NULL CHECK (step >= 0),
  computed_seq INTEGER NOT NULL,
  CHECK (
    (kind = 'concept_retest' AND concept_id IS NOT NULL AND task_id IS NULL) OR
    (kind = 'task_recall'    AND task_id IS NOT NULL    AND concept_id IS NULL)
  )
) STRICT;
CREATE UNIQUE INDEX idx_review_one_concept ON review_items(concept_id) WHERE concept_id IS NOT NULL;
CREATE UNIQUE INDEX idx_review_one_task    ON review_items(task_id)    WHERE task_id IS NOT NULL;
CREATE INDEX idx_review_due ON review_items(due_day, kind, id) WHERE due_day IS NOT NULL;

CREATE TABLE recall_events (
  seq              INTEGER PRIMARY KEY,
  item_id          TEXT NOT NULL REFERENCES review_items(id),
  activity_id      TEXT NOT NULL REFERENCES activities(id),
  action           TEXT NOT NULL CHECK (action IN ('schedule', 'complete', 'cancel')),
  due_day          INTEGER,
  reason           TEXT NOT NULL,
  practice_seconds INTEGER CHECK (practice_seconds >= 0),
  CHECK ((action = 'schedule') = (due_day IS NOT NULL))
) STRICT;

-- 5. 冻题、不可变作答留痕、多模态原件与纠错事件
CREATE TABLE questions (
  id          TEXT PRIMARY KEY,
  activity_id TEXT NOT NULL REFERENCES activities(id),
  item_id     TEXT REFERENCES review_items(id),
  prompt      TEXT NOT NULL,
  rubric      TEXT NOT NULL,
  fingerprint TEXT NOT NULL CHECK (length(fingerprint) = 64),
  variation   TEXT,
  frozen_ms   INTEGER NOT NULL,
  UNIQUE (id, activity_id)
) STRICT;
CREATE INDEX idx_question_match ON questions(fingerprint, item_id);

CREATE TABLE attempts (
  seq            INTEGER PRIMARY KEY AUTOINCREMENT,
  id             TEXT NOT NULL UNIQUE,
  activity_id    TEXT NOT NULL REFERENCES activities(id),
  question_id    TEXT NOT NULL UNIQUE,
  answered_ms    INTEGER NOT NULL,
  study_day      INTEGER NOT NULL,
  initial_text   TEXT CHECK (length(trim(initial_text)) > 0),
  submission_sha TEXT REFERENCES objects(sha),
  missing_reason TEXT,
  observed_text  TEXT,
  independence   TEXT NOT NULL CHECK (independence IN ('unknown', 'unassisted', 'assisted')),
  seenness       TEXT NOT NULL CHECK (seenness IN ('unknown', 'seen', 'unseen')),
  hints          INTEGER CHECK (hints >= 0),
  help_detail    TEXT,
  FOREIGN KEY (question_id, activity_id) REFERENCES questions(id, activity_id),
  CHECK (initial_text IS NOT NULL OR submission_sha IS NOT NULL OR missing_reason IS NOT NULL),
  CHECK ((missing_reason IS NULL) = (observed_text IS NULL)),
  CHECK (independence <> 'unassisted' OR hints IS NULL OR hints = 0)
) STRICT;
CREATE INDEX idx_attempt_activity ON attempts(activity_id, seq);

CREATE TABLE submission_files (
  attempt_id    TEXT NOT NULL REFERENCES attempts(id) DEFERRABLE INITIALLY DEFERRED,
  ordinal       INTEGER NOT NULL CHECK (ordinal >= 0),
  sha           TEXT NOT NULL REFERENCES objects(sha),
  mime          TEXT NOT NULL,
  original_name TEXT NOT NULL,
  pages         TEXT,
  fragment      TEXT,
  PRIMARY KEY (attempt_id, ordinal)
) STRICT;

CREATE TRIGGER trg_files_sealed BEFORE INSERT ON submission_files
WHEN EXISTS (SELECT 1 FROM attempts WHERE id = NEW.attempt_id)
BEGIN SELECT RAISE(ABORT, 'sealed submission'); END;

CREATE TABLE answer_events (
  attempt_id     TEXT NOT NULL REFERENCES attempts(id),
  n              INTEGER NOT NULL CHECK (n > 0),
  kind           TEXT NOT NULL CHECK (kind IN ('transcription', 'clarification', 'revision', 'correction')),
  body           TEXT,
  attachment_sha TEXT REFERENCES objects(sha),
  basis          TEXT NOT NULL,
  supersedes     INTEGER,
  explanation    TEXT,
  check_question TEXT,
  feedback       TEXT,
  result         TEXT CHECK (result IN ('unknown', 'correct', 'partial', 'incorrect', 'unable')),
  at_ms          INTEGER NOT NULL,
  PRIMARY KEY (attempt_id, n),
  FOREIGN KEY (attempt_id, supersedes) REFERENCES answer_events(attempt_id, n),
  CHECK (supersedes < n),
  CHECK (body IS NOT NULL OR attachment_sha IS NOT NULL),
  CHECK (kind = 'correction' OR result IS NULL),
  CHECK (result IS NULL OR result = 'unknown' OR
         (explanation IS NOT NULL AND check_question IS NOT NULL AND feedback IS NOT NULL))
) STRICT;

CREATE TABLE attempt_sources (
  attempt_id  TEXT NOT NULL REFERENCES attempts(id),
  material_id TEXT NOT NULL,
  rev         INTEGER NOT NULL,
  locator     TEXT NOT NULL,
  added_ms    INTEGER NOT NULL,
  PRIMARY KEY (attempt_id, material_id, rev, locator),
  FOREIGN KEY (material_id, rev) REFERENCES material_versions(material_id, rev)
) STRICT;

-- 6. 裁判订正与单点知识点落点评估（先插子行、再插父行封口）
CREATE TABLE grading_revisions (
  attempt_id  TEXT NOT NULL REFERENCES attempts(id),
  rev         INTEGER NOT NULL CHECK (rev > 0),
  disposition TEXT NOT NULL CHECK (disposition IN ('graded', 'disputed', 'voided')),
  reason      TEXT NOT NULL,
  basis       TEXT NOT NULL CHECK (basis IN ('original', 'neutral_clarification')),
  evidence    TEXT NOT NULL,
  actor       TEXT NOT NULL,
  recorded_ms INTEGER NOT NULL,
  PRIMARY KEY (attempt_id, rev)
) STRICT;

CREATE TABLE concept_assessments (
  attempt_id   TEXT NOT NULL,
  rev          INTEGER NOT NULL,
  concept_id   TEXT NOT NULL REFERENCES concepts(id),
  result       TEXT NOT NULL CHECK (result IN ('correct', 'partial', 'incorrect', 'unable', 'unknown')),
  cause        TEXT CHECK (cause IN ('slip', 'conceptual', 'procedural', 'transfer', 'recall_gap', 'prerequisite')),
  needs_retest INTEGER NOT NULL CHECK (needs_retest IN (0, 1)),
  rationale    TEXT NOT NULL,
  PRIMARY KEY (attempt_id, rev, concept_id),
  FOREIGN KEY (attempt_id, rev) REFERENCES grading_revisions(attempt_id, rev) DEFERRABLE INITIALLY DEFERRED,
  CHECK (
    (result IN ('correct', 'unknown') AND cause IS NULL AND needs_retest = 0) OR
    (result IN ('partial', 'incorrect', 'unable') AND cause IS NOT NULL)
  )
) STRICT;
CREATE INDEX idx_assessment_history ON concept_assessments(concept_id, attempt_id, rev);

CREATE TRIGGER trg_rows_sealed BEFORE INSERT ON concept_assessments
WHEN EXISTS (SELECT 1 FROM grading_revisions WHERE attempt_id = NEW.attempt_id AND rev = NEW.rev)
BEGIN SELECT RAISE(ABORT, 'sealed revision'); END;

CREATE TRIGGER trg_seal_grade BEFORE INSERT ON grading_revisions
BEGIN
  SELECT CASE WHEN NEW.rev <> (SELECT coalesce(max(rev), 0) + 1 FROM grading_revisions WHERE attempt_id = NEW.attempt_id)
    THEN RAISE(ABORT, 'revision gap') END;
  SELECT CASE WHEN (NEW.disposition = 'graded') <> EXISTS (
    SELECT 1 FROM concept_assessments WHERE attempt_id = NEW.attempt_id AND rev = NEW.rev
  ) THEN RAISE(ABORT, 'invalid assessment set') END;
END;

-- 唯一权威读取视图（撤回自动退出掌握计算与去重指纹池）
CREATE VIEW latest_grade AS
SELECT g.* FROM grading_revisions g
WHERE NOT EXISTS (
  SELECT 1 FROM grading_revisions h WHERE h.attempt_id = g.attempt_id AND h.rev > g.rev
);

CREATE VIEW effective_assessments AS
SELECT c.*, a.seq, a.study_day, a.independence, a.hints, a.seenness,
       (a.missing_reason IS NULL) AS original_supported,
       q.fingerprint, q.variation, r.kind AS review_kind, r.concept_id AS review_target
FROM concept_assessments c
JOIN latest_grade g USING (attempt_id, rev)
JOIN attempts a ON a.id = c.attempt_id
JOIN questions q ON q.id = a.question_id
LEFT JOIN review_items r ON r.id = q.item_id
WHERE g.disposition = 'graded';

CREATE VIEW used_questions AS
SELECT q.id, q.item_id, q.fingerprint
FROM questions q
JOIN activities x ON x.id = q.activity_id
LEFT JOIN attempts a ON a.question_id = q.id
LEFT JOIN latest_grade g ON g.attempt_id = a.id
WHERE x.phase <> 'cancelled' AND coalesce(g.disposition, 'pending') <> 'voided';

-- Append-only 不可变触发器（略写重复模板：对 objects / questions / attempts /
-- submission_files / answer_events / attempt_sources / grading_revisions /
-- concept_assessments / recall_events 全部施加 BEFORE UPDATE/DELETE RAISE(ABORT)）

-- 7. 草稿、预览确认、幂等回执、受管笔记投递、派生水位、采集作业与词法缓存
CREATE TABLE drafts (
  id          TEXT PRIMARY KEY,
  activity_id TEXT NOT NULL REFERENCES activities(id),
  kind        TEXT NOT NULL CHECK (kind IN ('process', 'proposal')),
  version     INTEGER NOT NULL CHECK (version > 0),
  body_sha    TEXT NOT NULL REFERENCES objects(sha),
  rules_sha   TEXT NOT NULL REFERENCES objects(sha),
  UNIQUE (activity_id, id, version)
) STRICT;

CREATE TABLE previews (
  id           TEXT PRIMARY KEY,
  binding_hash TEXT NOT NULL,
  base_hash    TEXT NOT NULL,
  plan_sha     TEXT NOT NULL REFERENCES objects(sha),
  rendered_sha TEXT NOT NULL REFERENCES objects(sha),
  expires_ms   INTEGER NOT NULL,
  consumed_ms  INTEGER
) STRICT;

CREATE TABLE operations (
  operation_key TEXT PRIMARY KEY,
  request_hash  TEXT NOT NULL,
  preview_id    TEXT UNIQUE REFERENCES previews(id),
  receipt_sha   TEXT NOT NULL REFERENCES objects(sha),
  committed_ms  INTEGER NOT NULL
) STRICT;

-- 受管笔记投递账本：仅允许写入实例内 courses/*.md 与 knowledge/*.md，写入前强制核验 applied_sha 冲突保护
CREATE TABLE managed_notes (
  path_key    TEXT PRIMARY KEY,
  rel_path    TEXT NOT NULL UNIQUE CHECK (rel_path GLOB 'courses/*.md' OR rel_path GLOB 'knowledge/*.md'),
  desired_sha TEXT NOT NULL REFERENCES objects(sha),
  applied_sha TEXT REFERENCES objects(sha),
  generation  INTEGER NOT NULL CHECK (generation > 0)
) STRICT;

CREATE TABLE projection_work (
  kind      TEXT PRIMARY KEY CHECK (kind IN ('views', 'qmd', 'backup')),
  requested INTEGER NOT NULL,
  applied   INTEGER NOT NULL CHECK (applied <= requested),
  last_error TEXT
) STRICT;

CREATE TABLE jobs (
  id             TEXT PRIMARY KEY,
  subject_id     TEXT NOT NULL REFERENCES subjects(id),
  plan_sha       TEXT NOT NULL REFERENCES objects(sha),
  kind           TEXT NOT NULL CHECK (kind IN ('fetch', 'check', 'reprocess', 'inspect')),
  state          TEXT NOT NULL CHECK (state IN ('queued', 'running', 'done', 'failed', 'cancelled', 'uncertain')),
  operation_key  TEXT NOT NULL UNIQUE REFERENCES operations(operation_key),
  lease_until_ms INTEGER,
  result_sha     TEXT REFERENCES objects(sha)
) STRICT;
CREATE INDEX idx_jobs_pending ON jobs(state, lease_until_ms);

CREATE TABLE search_docs (
  rowid       INTEGER PRIMARY KEY,
  source_kind TEXT NOT NULL CHECK (source_kind IN ('concept', 'snapshot', 'note', 'material')),
  source_id   TEXT NOT NULL,
  sha         TEXT NOT NULL REFERENCES objects(sha),
  UNIQUE (source_kind, source_id, sha)
) STRICT;

CREATE VIRTUAL TABLE lexical USING fts5(title, body, tokenize = 'trigram');

PRAGMA user_version = 3;
COMMIT;
```

> **受管笔记写保护说明**：与历史档案隔离原则一致，v3 仅在**新实例根目录**内允许经完整预览确认后写入 `courses/*.md`（新任务记录）和 `knowledge/*.md`（新建或增量补充原子笔记）；落盘前强校验磁盘当前哈希等于 `applied_sha`，若你曾在 Obsidian 中手动改写，立即报冲突保留用户原件绝不覆盖。旧正式档案目录永不写入。

---

## 3. 单一真相：`MasteryState` 纯函数判定规约

每个 `Concept` 的当前掌握状态、复测过关进度与下次复测日**完全由 `effective_assessments` 按 `seq` 升序折叠算出**，对话查询、复习队列、`_knowledge_views/` 派生卡共用同一纯函数。

### 3.1 策略 v1 默认参数（可按主题/课程规则配置并随快照冻结）
- **无债首次直接证明**：普通 `study` 活动中，无错题债且满足 `clean`（独立 + 0 提示 + 未见 + 原件有效 + 题干指纹首次出现）答对 → 直接记为 `mastered`（精确对应样例 A：同作业 4 对 1 错，4 个概念获正面掌握，1 个进待复测）。
- **错后变式过关标准**（延续你现有课程默认习惯）：
  - `retest_other_days = 1`（首次暴露需追踪错因或复测未通过，间隔 **+1 天**）；
  - `retest_pass_days = 7`（独立变式首关通过后，间隔 **+7 天** 进行第二关巩固验证）；
  - `retest_passes = 2`（连续 **2 次** `clean` 且带有效变式说明的 `concept_retest` 独立通过 → 结清债务转为 `mastered`）。
- **错因默认追踪策略**：`slip` 默认 `needs_retest = false`（仅留档）；其余五类（`conceptual`/`procedural`/`transfer`/`recall_gap`/`prerequisite`）默认 `needs_retest = true`。任何偏离默认的选择均须在完整预览中给出理由。

### 3.2 纯函数伪代码

```text
derive_mastery_state(concept_id, rows, policy):
  earned = false, debt = false, helped = false, passes = 0, due = null
  used_fingerprints = {}

  for e in rows where e.concept_id == concept_id ordered by e.seq ASC:
    fresh = e.fingerprint not in used_fingerprints
    used_fingerprints.add(e.fingerprint)
    if e.result == 'unknown': continue

    if e.needs_retest == 1:
      debt = true; passes = 0; due = e.study_day + policy.retest_other_days
      continue

    if e.result != 'correct': continue

    assisted = (e.independence == 'assisted') or (e.hints is not null and e.hints > 0)
    helped = helped or assisted

    clean = (e.independence == 'unassisted')
            and (e.hints == 0)
            and (e.seenness == 'unseen')
            and e.original_supported
            and fresh
    if not clean or e.review_kind == 'task_recall':
      continue

    if e.review_kind is null and not debt:
      earned = true
      continue

    if e.review_kind != 'concept_retest' or e.review_target != concept_id or not valid_variation(e.variation):
      continue
    if not debt or e.study_day < due:
      continue

    passes += 1
    if passes < policy.retest_passes:
      due = e.study_day + policy.retest_pass_days
    else:
      debt = false; earned = true; due = null; passes = 0

  state = (regressed if earned else needs_retest) if debt else
          mastered      if earned else
          assisted_only if helped else
          unassessed
  return (state, passes, due)
```

### 3.3 关键边界轨迹核对表

| 场景轨迹 | 派生结果与副作用 |
|---|---|
| **样例 A**：同题 5 概念（C1–C4 独立正确、C5 `procedural` 错；C2 无笔记、C4 为旧课已掌握概念） | C1–C4 保持/转为 `mastered`（若 C4 原有债则不消债），仅 C5 变为 `needs_retest`；无笔记的 C2 不漏报，C1–C4 不连坐 |
| **样例 B（通关）**：C5 第 0 日错 → 第 1 日、第 8 日换情境独立变式通过 | 第 1 日 `needs_retest`（`step=1, due=8`）；第 8 日结清转为 `mastered`（`due=null`），对话与看板同步一致 |
| **样例 B（纯笔误）**：已掌握概念后续出现 `slip`（`needs_retest=false`） | 保留错因留档，仍为 `mastered`；孤立 `slip` 无其他证据则为 `unassessed`，永不误报待复测 |
| **样例 C（跨课归并）**：两门课 3 个任务指向同一 `concept_id` 分别在第 0、2 日暴露缺口 | 唯一队列锚点，最新 `due=3`，证据聚合全部跨课出处，不裂成多篇碎笔记 |
| 仅提示后答对，随后纠错完整复述 | 维持 `assisted_only`（纠错绝不覆盖首答、不升格为独立掌握） |
| 已 `mastered` 后新情境 `transfer` 错 | 转为 `regressed`（对外列为待复测，同时把旧坑历史交给私教） |
| 收尾后发现误判，追加整题 `voided` 撤回 | 重放立即恢复原状态，移除该题在 `used_questions` 的去重占用，保留首答与撤回审计链 |
| 已有 1 次复测通过，随后 `task_recall` 答对或同日提前复测 | `step` 仍为 1、原到期日不变（严守短检索不替代复测信用、不提前跳步） |
| `task_recall` 暴露某概念 `recall_gap` | 直接给该概念记 `gap` 并转入 `needs_retest` / `regressed` |

---

## 4. 无常驻服务（单二进制直连 SQLite WAL）并发与子系统架构

### 4.1 多进程并发与锁序（消灭 8766 常驻守护）
- **仅允许本地卷**（拒绝网络盘/云同步盘直挂热库）。统一严格锁序防死锁：`lifecycle` 共享锁（维护/恢复/离线 GC 独占） → 单角色文件锁（`archive` / `views` / 单路径 `note` / `model` / `refresh`） → SQLite `BEGIN IMMEDIATE` 写锁；**数据库事务内严禁再等文件锁**。
- SQLite `busy_timeout = 250ms` + 应用层抖动重试（30/90/180 ms 最多 3 次，总预算 1.5s），仅对 `BUSY`/快照冲突重试，约束错误与冲突绝不重试。
- 每次写入返回 `operation_key` 回执；超时或结果不明时必须用原 `operation_key` 查询 `inspect(kind="operation")`，返回 `uncertain` 时严禁换 key 重试。

### 4.2 预览、确认与跨文件一致性（精简旧 607 行 `engine.py`）
1. **暂存与完整预览**：对话中 via `record(action="propose")` 无打断暂存知识点归并/新建/错因提案；收尾或保存时调用 `prepare`，基于 `base_hash = SHA256(instance_uuid, epoch, policy_version, fact_seq, activity/draft versions, rules_sha, expected_file_shas)` 生成不可截断的完整 `rendered` 预览（默认 30 分钟有效）。
2. **确认通道（延续日常对话体验）**：
   - 默认延续你习惯的对话内完整预览明确确认（经 `confirm` 提交 `preview_id` + `rendered_digest` + `operation_key` + `confirmation_source="ai_relay"`），并在服务侧强校验预览未过期、未消费、`base_hash` 未漂移且 `operation_key` 幂等；
   - 同时支持本地 CLI 交互确认：`learning-assistant --root <实例根> confirm --preview-id <预览ID> --digest <rendered_digest> --operation-key <原操作键> --source cli_local`。`cli_local` 要求真实交互终端并由程序展示全文、收取输入；自动化代理经用户明确确认后使用 `--source ai_relay`，不能伪造本地确认。
3. **两阶段安全提交与崩溃恢复**：
   - **先写对象后提交库**：全部新字节（计划、回执、笔记内容）先在同卷临时文件 `flush + sync_all` 后原子落盘进 `objects/`；随后单个 SQLite 事务内原子校验 `base_hash`、写业务事实、递增 `fact_seq`、标记 `managed_notes.desired_sha` 与 `projection_work` 水位、写 `operations` 并 `COMMIT`。
   - **提交后投递与自愈**：DB 提交即权威生效；随后在路径锁下将受管笔记原子投递到目标路径（核验原文件未遭外部改动，冲突保留用户文件并告警），异步推进 `_knowledge_views/` 派生重建；每次启动与 `learning-assistant --root <实例根> repair` 按当前实现处理未投递文件与脏水位。

### 4.3 人机分离派生视图与已有原子笔记扫描
- **一键初始化扫描**：`learning-assistant --root <实例根> concepts scan --dir knowledge` 枚举既有 `knowledge/*.md`，按路径键/规范名/别名生成非破坏性预览提案，确认后仅写库建初始 `Concept`（状态 `unassessed`），**绝不修改任何原笔记字节**，重复运行幂等零差异。`--root` 是实例数据根，`--dir` 才是实例内扫描目录；准备预览会保存预览及对象，不等同于整项操作零写入。
- **派生目录 `<root>/_knowledge_views/`**（可见非隐藏目录，不入备份指纹，删除即无损重建）：
  - `concepts/<concept_id>.md`：为**全部 `Concept`（含 `note_path IS NULL` 无笔记锚点）**生成极简只读状态卡，YAML 暴露 `readonly_derived: true`、`concept_id`、`mastery_state`、`has_pending_retest`、`next_retest_date`、`subjects`、`target_note`、`generation`，正文 `## 主题与任务出处` 除正式评估外，亦聚合反向链接到该概念的 `courses/**/*.md` 课程笔记出处与关联 `observations`（不含参考答案）；
  - `_Dashboard.md`：纯标准 Markdown 跨课知识掌握总览表（按待复测 / 仅提示待验证 / 已掌握 / 未评估分组，任意编辑器可读）；
  - `学习复盘看板.base`：延续 `faddf83` 实机调优的 Obsidian 官方 Bases 看板（`note.` 中文表头前缀、`order` 隐藏 ID 文件名、4 视图过滤）。

### 4.4 QMD 2.9.0 跨课语义薄适配与无常驻按需模型托管
继承 v2 QMD 薄适配规格 中以下已验证的技术与数据保护约束：默认关闭；仅用于跨课讲解的已完成范围候选，词法/别名 0 命中且无扫描缺口时才触发；无 rerank、无查询扩展；`-c 4096 -b 4096 -ub 4096`；`3600 UTF-16` 回读窗；`allowlist` + SHA-256 双撤权防线；超时静默降级。已完成范围是语料约束，不据此假定 v3 工具支持旧 `completed_only` 参数。

旧规格及其 组件选型评估 中的共享 HTTP 服务拓扑、“正式模式禁用”“未正式发布切换”和强制历史核对写前阻断不在继承范围内。v3 的 `history` 为只读检索，已取消 `history_review_required` 阻断；collect（含暂停后待恢复 collect）阶段防剧透、来源授权、原件校验与完整预览确认边界继续有效。QMD 是否启用、是否可用按当前实例配置及领域校验核对，不由旧版阶段状态或本节设计说明推断。

- **无常驻 HTTP 服务下的多进程托管解**：
  - 调用者（任意 `mcp` 或 CLI 进程）先连实例私有 Windows Named Pipe；未就绪则在短 `launch` 锁内拉起同 exe 内部子模式 `learning-assistant --root <实例根> internal model-host`（脱离调用者 STDIO 与父 Job 独立存活，持全生命周期 `model.lock`）。
  - `model-host` 负责：只读锁定并校验模型 SHA-256 → 绑定 `SO_EXCLUSIVEADDRUSE` 固定回环代理与随机内部端口 `llama-server`（受不可继承 `KILL_ON_JOB_CLOSE` Win32 JobObject 托管，每连接校验 TCP PID 四元组与独立 256-bit Bearer Token）→ 托管 `node qmd_bridge.mjs` 执行查询/增量刷新 → 全部租约结束后单调时钟空闲 **7 分钟自动退出并回收 `llama-server`**。
  - **语料升维**：QMD 仅投影已批准的完成范围（`completed_ranges`）、已登记概念（`concepts`）及别名、已关闭活动的错因摘要，以及通过安全检查的 `courses/**/*.md` 和 `knowledge/**/*.md` 非草稿笔记。排除前置元数据含 `draft: true` 或 `qmd_exclude: true` 的笔记、`drafts/`、`answers/`、`solutions/` 下的笔记、文件名含 `.draft.` 或以 `-draft.md` 结尾的笔记及 `answers.md`、`solutions.md`。数据库 `drafts`、未批准的材料正文、题目 `rubric` 和活动中的答案均不投影。外部编辑后由 manifest 哈希校验标记过期，实时词法检索仍覆盖用户笔记正文与双链。

### 4.5 轻量备份与外部归档（继承 ADR 0004 思路，移除 `storage.py` 过度设计）
- 取消停服钩子与 680 行空间预留清理机；改为**写后轻量非阻塞触发 `learning-assistant --root <实例根> backup tick --local`**（非阻塞取 `archive` 锁，若今日已有公开点且 `fact_seq` 未变直接毫秒退出；有变化则用 SQLite Online Backup API 建点 + 历史已公开对象尺寸核验 + 新增对象 100% SHA-256 验真 + 原子公开 `manifest.json`）。
- 如需更紧的备份窗口，后续可按需另行授权配置 Windows 一次性计划任务调用 `learning-assistant --root <实例根> backup tick --if-changed`。当前 `tick` 仅提供 `--local` 和 `--if-changed`，没有 `--publish`；实际外部归档行为核对当前备份实现和配置，不因本文计划而默认启用。外部盘增量 ZIP 归档（`present/missing/offline/corrupt` 探测）与 7 日在线全量 `audit` 保持显式授权开启，恢复始终输出到全新隔离目录并刷新 `epoch`。

---

## 5. 精简本机 MCP 接口（33 → 12 工具）与 CLI 管理命令

### 5.1 当前 MCP 契约

按三层划分（**L1 只读 5 个 / L2 会话暂存与准备 5 个 / L3 正式确认与联网作业 2 个**）。`history` 保留在 L2 分类但行为只读；`preflight` 离线、不联网。参数拒绝未知字段；下表是入口速查，`?` 表示可选字段，按动作必需的条件仍由运行时校验。类型与枚举见 [mcp.rs](../../v3/src/mcp.rs)，嵌套领域载荷见 [contract.rs](../../v3/src/contract.rs) 及对应领域模块。

| 层级 | MCP 工具 | 当前动作与输入 → 输出 |
|---|---|---|
| L1 | `guide` | `topic`(entry/rules/record/review/mcp)、`subject?` → 指引、`policy_version`；指定主题时附规则快照 |
| L1 | `overview` | `view`(home/subjects/tasks/activity/scope/concepts)、`subject?`、`filter?` → 概览、实体或完成范围；仅 tasks 接受非空 filter，匹配标题/local_key 字面子串（英文忽略大小写），`subject` 仅支持 home/subjects/tasks/activity；home 同步返回未关闭教学跟进 `open_followups`（按 `subject` 过滤），概念汇总仍为全局范围 |
| L1 | `context` | `mode`(context/search)、`activity_id?`、`query?`、`semantic?` → 活动全文（含本主题 `open_followups`）或跨课检索；context 模式要求 `activity_id`，search 模式实时词法/双链检索概念、观察、已完成范围与 `courses`/`knowledge` 笔记，0 命中时才补充 QMD 语义候选 |
| L1 | `documents` | `kind`(note/material/submission)、`action`(list/check/read)、`ref?` 或 material list 专用互斥 `subject+task_key`（完整短键）、`range?`、`mode?`(text/image)、`page_start?`、`page_end?`、`page?`、`max_dim?` → 笔记／原件文本、本机检查或多模态 `ImageContent`，图像元信息含 `rendered_path`/`markdown_image`；文本 `range` 为字符起止位置 |
| L1 | `inspect` | `kind`(concept/preview/operation/jobs/source)、`id?`、`key?` → 详情或原回执；操作查询使用原 `operation_key` 作为 `key`；source 可改用 `subject`(主题ID或slug)+`source_uri?` 精确查询数组，与 id/key 互斥，source_uri 必须带 subject |
| L2 | `session` | `action`(read/start/freeze/pause/resume/phase)、`kind?`(study/concept_retest/task_recall)、`activity_id?`、`task_id?`、`phase?`、`questions?`、`operation_key?` → 活动状态；start 要求 `task_id`，`kind` 仅可用于 start；其他动作定位已有 `activity_id` |
| L2 | `record` | `action`(first/event/process/propose/observe/followup/attach)、`operation_key?`；除 process 外以 `payload` 承载对应领域数据，process 直接传 `activity_id` 和 `text` → 首答、追加事件、过程草稿、归并提案、诊断观察、跨课教学跟进（`op`: `open`/`resolve`/`dismiss`，独立于掌握度与复测队列）或附件回执 |
| L2 | `history` | `action`(find/read)、`query?`、`concept_id?` → 只读历史检索或概念证据链；read 要求 `concept_id`；已取消 `history_review_required` 写前阻断 |
| L2 | `prepare` | `kind`(close/review/regrade/schedule/note/concept_scan/material_sources/material_attach/subject_rules) 与该类 `payload` → 完整预览的 `preview_id`、`rendered`、`rendered_digest`、`base_hash`、`expires_ms`；concept_scan 返回 has_changes/conflicts，有变更时预览位于 preview 字段，无变更时不生成预览；subject_rules 用于更新主题已采用规则快照（不改写既有活动冻结快照）；material_attach 单项/批量每项可用 task_id 或互斥的 subject+task_key；嵌套载荷按类型传入，不使用通用 refs/resolutions 外壳 |
| L2 | `preflight` | 单条（`source_id`、`selection`、`source_type`）或批量 `items`（1–50 项）+ `limits`(`max_bytes/max_items`)、`timeout_seconds?`、`subtitle_language?` → 离线计划与摘要；支持 `http_html`/`http_pdf`/`http_text`/`local_import`/`yt_dlp_subtitle`，单条 ≤20 MiB、1–120 秒，批量 ≤256 MiB、1–1800 秒，网络目标须与登记来源一致 |
| L3 | `confirm` | `preview_id`、`rendered_digest`、`operation_key`、`confirmation_source="ai_relay"` → `OperationReceipt`（含 `fact_seq`、确认来源与告警）及 `affected_concepts`；MCP 拒绝 `cli_local` |
| L3 | `acquisition` | `action`(start/check/cancel/retry)、`plan_digest?`、`job_id?` → 有界采集作业回执；产物先进入候选区，正式关联需 material_attach 预览确认 |

`session` 的 `phase` 接受 `intake/reading/freeze/collect/review`；freeze 必须通过 `action="freeze"` 及非空 `questions`，不能仅用 phase 赋值代替冻题。Lecture 新讲次在 `intake` 完成 AI 备课与 1–2 题预检后可推进至 `reading` 交还学习者看资料，读完讨论后再按需 `freeze` → `collect` 收首答 → `review` 反馈（`collect` 阶段禁止直接切回 `reading`/`intake`，只能先离开 `collect` 进入 `review`）。普通 study 题目省略 `item_id`，复习题才绑定对应复习项；collect（含暂停后待恢复 collect）期间对受保护的历史、笔记和答案内容跨进程防剧透。

写入虽有部分可选 `operation_key` 字段，调用者仍应为同一逻辑写入显式保留稳定键及原始载荷。结果未知先 `inspect(kind="operation", key=原键)` 查回，不换键或跨通道重发。重要学习变更必须完整原样展示 `rendered` 并获明确确认；MCP 的摘要字段名是 `rendered_digest`，不能照搬 CLI 的 `--digest` 参数名。

**任务检索与资料补挂**（`guide(topic="mcp").acquisition_contract.task_link_selectors=subject-task-key-v1`）

- `overview(view="tasks",subject="课程ID或slug",filter="Lecture 3")` 可省略主题，% 和 _ 按字面匹配。检索只生成候选，核准课程、标题和完整短键后再选择。
- `documents(kind="material",action="list",subject=课程,task_key=完整local_key)` 仅在该主题内精确定位。单条 `material_attach` 和批量 items 每项在 candidate_id 旁使用同一对字段，二者必须成对、非空，与旧 task_id 互斥。用户指定任务时不能因失败省略选择器，仅课程级转正仍可不指定任务。
- 预览展示解析后的课程、任务 ID、短键和标题。批量按候选和实际任务去重。确认时在事务中重新核对预览绑定，防止短键改指其他任务。可用已转正候选补挂并复用相同的最新 allowed 版本，再用相同选择器查验关联。

### 5.2 当前 CLI 覆盖与参数

CLI 通过同一领域逻辑工作，但没有为全部 MCP 工具提供同名子命令。当前入口由 [cli.rs](../../v3/src/cli.rs) 定义；下表按真实命令列出覆盖范围，不将设计中的 CLI 映射视为已实现能力。

| CLI 子命令 | 当前覆盖与限制 |
|---|---|
| `init --timezone <时区>`、`mcp` | 初始化指定实例；启动原生 STDIO MCP |
| `subject create/list/show`、`task create/list/show`、`activity create/list/show`、`concept create/list/show` | 实体管理；没有 `subject configure`，`activity create` 不等同于完整 MCP 会话冻题与阶段流转 |
| `status`、`review list`、`search --query <文本> [--semantic]` | 状态、复习队列和跨课检索；没有同名的 guide/overview/context/history/scope CLI，不能据此假定与这些 MCP 工具一一等价 |
| `docs list/check/read/import/expand-playlist/export-legacy-manifest`、`notes list/read` | 已登记原件及笔记；播放列表仅只读展开；旧清单只读校验并导出来源及本地导入条目；`docs import` 仅支持 local_import，不是通用 preflight/acquisition 替代入口；文本／图像参数按各子命令帮助 |
| `show preview <id>`、`show operation <key>`、`show concept <id>` | 完整预览、原操作回执及概念详情；没有 jobs/source 同名查询命令 |
| `record first/event/propose/observe/attach` | 五类领域载荷；过程草稿 process 当前通过 MCP record 提供，CLI 没有该动作 |
| `prepare close/review/regrade/schedule/note/material-sources/material-attach/subject-rules` | 八类预览；`subject-rules` 预览并经确认更新主题已采用规则快照（不改写既有活动快照）；概念扫描通过 `concepts scan --dir <实例内目录>` 准备，不使用 `prepare concept_scan` |
| `confirm --preview-id <id> --digest <rendered_digest> --operation-key <原键> --source <来源>` | 显式来源必填；代理确认使用 ai_relay，cli_local 仅用于真实交互终端的本地全文确认 |
| `concepts scan --dir knowledge`、`views rebuild` | 准备概念扫描预览、重建派生视图 |
| `qmd configure/doctor/refresh` | 配置、诊断和刷新；模型托管的 internal model-host 是内部子模式 |
| `backup tick/verify/audit/export/restore`、`doctor`、`repair` | 备份与恢复、诊断和修复；恢复 `--from <来源> --to <全新隔离目录> [--upgrade]`（schema v5 备份升至 v6 须显式传 `--upgrade` 写入全新目录，源备份零改动），tick 无 --publish 开关 |

所有实际调用显式 `--root <实例根>`，需要结构化输出时加 `--json`；开发与验证使用 `.runtime/` 下的新隔离实例，不能使用正式学习数据做实验。`Input` 类型命令的领域 JSON 通过 `--input-json <文件>` 或标准输入传入：MCP record 的 action/payload 外壳、prepare 的 kind/payload 外壳不随领域 JSON 一起传给 CLI，CLI 由子命令选择动作；可幂等记录动作的 `--operation-key` 在命令参数中单独传入。

CLI 必须显式传入 `--root` 指定独立数据目录。未覆盖的 MCP 能力不能靠虚构 guide/session/history/acquire 等 CLI 子命令补齐；权限拒绝、只读模式或版本问题也不能通过切通道绕过。查询帮助只解析参数，不执行领域写入，例如：

```powershell
./v3/target/debug/learning-assistant --root .runtime/demo --help
./v3/target/debug/learning-assistant --root .runtime/demo record --help
./v3/target/debug/learning-assistant --root .runtime/demo prepare --help
./v3/target/debug/learning-assistant --root .runtime/demo confirm --help
```

---

来源通过 `prepare(kind="material_sources",payload={subject_id,sources:[{source_uri,title}]})` 预览并确认，CLI 对应 `prepare material-sources --input-json FILE`；`source_uri` 支持无片段公网 URL 与受控逻辑来源 `local://<path>`，登记仅保存元数据。有候选原件后，`prepare(kind="material_attach")` 支持单条 `{candidate_id,subject,task_key}`（也可用 task_id，课程级可省略选择器）或批量 `{items:[...]}`（1–100 项）在单事务内原子转正并关联同主题任务，同来源同哈希且与最新 `allowed` 版本一致时复用已有版本不增 `rev`。`documents(kind="material",action="list",ref=任务ID)` 返回该任务关联的可读资料版本；也可改用 subject 和 task_key，省略全部任务选择器时列出来源。公开 Google Slides/Docs/Drive 链接通过逐跳 SSRF 校验的安全重定向自动导出；强登录态动态站（如 Coursera）或受限 Drive 经外部受控工具／持久化浏览器导出至实例外目录后统一走 `local_import` 预览转正（完整架构取舍见 [ADR 0007](../adr/0007-v3-tiered-material-acquisition.md)）。

采集调用契约 **`materials-v1`**（独立于学习 `policy_version`、发布号和 Cargo 版本）：仍使用现有 12 工具、Rust/rmcp/schemars，无新依赖或数据迁移。原始 `tools/list` 的 `prepare` 原本通过 `$defs` 引用资料结构；现将 `material_sources`、`material_attach` 及其子项内联，保留其他准备类型及原请求语义，附工具文字说明和 `guide` 中可用示例，处理客户端仍把联合载荷显示为 `unknown` 的情况。任意 `guide` 的 `acquisition_contract` 提供接口标识和刷新入口，完整流程、限制和示例按需从 `guide(topic="mcp")` 获取。旧会话在参数不兼容或恢复采集时先 `guide(topic="mcp")`，再刷新 `tools/list`，必要时重连；服务器不能保证客户端主动失效缓存。

类型枚举在 schema 中显式声明，运行时仍接收字符串后校验，使未知类型也得到合法值和恢复入口，避免反序列化提前截断指导。批量条目的缺失字符串字段同样留给逐项校验，错误保留 items[n] 定位；schema 仍显式要求 source_id/source_type/target，并移除空字符串默认值。schemars 对带 serde 默认值的字符串不自动保留必填标记，故通过现有 schema transform 明确恢复，真实 STDIO tools/list 回归同时检查内联结构、必填字段和枚举，防止只核对 Rust 类型而遗漏客户端实际契约。

AI 按用户请求主动发现官方公开资料并核对课程、主题、讲次与完整 URL；先 `inspect(kind="source",subject=主题ID或slug,source_uri=完整URL)` 精确查询，返回匹配数组，元素含 `id/subject_id/title/source_uri/latest_allowed_revision`（未转正为 null）。仅传 subject 时列出该主题来源，URL 查询必须带主题；与 `id/key` 互斥，其他 inspect 类型拒绝这两个过滤字段。旧 `inspect(kind="source",id=来源ID)` 仍返回对象并补充 subject_id；旧全库 `documents(kind="material",action="list")` 不变。若 ID 与另一主题的 slug 冲突，拒绝歧义匹配。查询沿现有主题/URL 唯一键，不将其他主题的相同 URL 当成本主题记录。已有 allowed 版本先核对任务关联及可读性，只补缺；无记录时 AI 准备来源登记的完整预览，请用户确认后继续，不能让用户提供内部来源 ID。来源登记与采集后转正各自展示完整 rendered 并取得明确确认，不增加用户常规操作。

`preflight` 单条模式要求 `source_id/source_type/selection:[一个完整目标]`；批量模式要求 `items:[{source_id,source_type,target,subtitle_language?}]` 1–50 项，省略顶层单条字段，两种模式互斥。source_id 为已登记来源记录 ID，不是域名、URL、任务 ID 或讲次名称；selection/target 为完整 URL（或 local_import 的实例外绝对路径），不是资料名称。五种合法类型严格为 `http_html/http_pdf/http_text/local_import/yt_dlp_subtitle`，不接受 `web`；公开 Google Slides 使用 http_pdf，YouTube 只以 yt_dlp_subtitle 采单轨 WebVTT，视频链接本身不是字幕原件。limits.max_bytes 必填且 >=1，单条上限 20971520、批量总计上限 268435456；limits.max_items 必填且 >=1 且 >=实际条数。timeout_seconds 默认30，单条1–120，批量总计1–1800，每项仍<=120秒/20 MiB。仅兼容旧批量请求的顶层空字符串占位，单条与批量子项必须使用合法类型。计划序列化及摘要算法不变，旧成功请求与已存计划继续可用。

错误依次区分 selection 条数/模式冲突、limits 与时限、source_type、source_id 不存在、target 不匹配等；批量标出从0开始的 items[n]。未知/缺失类型在来源查询之前拒绝，同时列出合法值、站点对应类型及 guide 刷新入口。缺失来源指向主题/URL 查询与 material_sources 预览确认；目标不匹配指向来源详情与完整 URL。错误不回显凭据或完整输入 URL。预检不联网、不启动作业；采集后先核对作业状态、候选 ID、MIME、URL 与原件 sha，再在 material_attach 完整预览中核对 subject_id、任务、original_sha 和可选的 text_sha。明确确认转正后通过 documents 检查任务关联、完整性和正文可读性。失败项沿原作业 retry；collect/暂停 collect、防剧透、权限、网络/路径/预算和双预览确认限制不放宽，不引入通用爬虫或重写下载器。Slides/YouTube 的批量请求形状和最小单条示例见主 skill 与内置 guide；离线预检通过不代表官方出处或真实站点下载已验收。

## 6. 前置探针实测现状与所需本地 Rust 依赖报备

### 6.1 `w1-rust-spike` 实测结果（2026-12-18，报告 `.local/rust-spike/REPORT.md`）
- **环境发现**：Codex 沙箱直接访问 crates.io 触发 Windows Schannel `SEC_E_NO_CREDENTIALS (0x8009030e)`。解决方式：获你批准联网拉取本地项目依赖后，先在宿主环境执行一次 `cargo fetch` 锁定 `Cargo.lock` 与工作区/本地缓存，随后全部 Codex 开发与测试即可走高速稳定的 **`cargo test --offline`**，无任何全局环境污染。

### 6.2 拟引入的隔离 Rust Crate 依赖清单（仅锁入项目本地 `Cargo.toml` / `Cargo.lock`）
- **核心骨架**：`clap`（CLI）、`serde` + `serde_json`（严格反序列化）、`thiserror`/`anyhow`、`uuid`、`sha2`、`time` 或 `chrono` + `chrono-tz`、`tracing`（仅写 stderr）。
- **数据存储与 MCP**：`rusqlite`（`bundled` 内嵌最新 SQLite + FTS5 + Online Backup API）、`rmcp` + `schemars` + `tokio`（官方 Rust MCP STDIO SDK）。
- **资料与平台原语**：`reqwest`（HTTP 资料抓取）、`dom_smoothie`（HTML 正文去噪提取）、`pdfium-render`（动态绑定同目录固定版本 `pdfium.dll`，覆盖 PDF 文本提取与页渲染）、`image`（PNG 校验与缩略图）、`zip`（外部归档）、`windows-sys`（Win32 JobObject、Named Pipe、文件锁与 TCP PID 校验）。
- **系统影响与回滚**：仅写入工作区 Rust 项目与 Cargo 本地缓存，**不安装任何全局软件、不修改系统 PATH/注册表/计划任务**；不需要时直接删除工作区目录即可干净回滚。

---

## 7. Rust 项目结构与分阶段垂直实施切片

采用扁平单 Cargo 包（暂放在独立目录 `v3/` 下与旧 Python 源码隔离，避免过早拆 workspace）：`v3/Cargo.toml`、`v3/src/{main,lib,cli,mcp,contract,db,evidence,mastery,review,preview,objects,documents,views,qmd,windows,backup}.rs`、`v3/sql/schema_v3.sql`、`v3/tests/`。

| 切片 | 范围与核心交付 | 独立可验证的真实退出条件 |
|---|---|---|
| **Slice 0（技术证伪闭环）** | 获批联网后完成 `Cargo.lock` 锁定，补完 `w1` 四项真实 crate 探针（`rusqlite` bundled+FTS5+WAL、`rmcp` STDIO 文本+图片、`pdfium-render` 对本机 `pdfium.dll` 文本+PNG、`windows-sys` JobObject + `tokio` Node） | 4/4 真实命令通过，确认无 crate 兼容或链接器卡点 |
| **Slice 1（核心账本闭环）** | `init`、强 Schema SQLite、`Subject`/`Task`/`Activity`/`Concept`/`Attempt`/`ConceptAssessment`、预览确认与 CLI 查询 | 隔离端到端跑通 **样例 A**（5 概念 4 对 1 错含无笔记与跨课旧概念，零漏报零连坐）；数据库层拒绝改首答、删评分与别名冲突 |
| **Slice 2（复测、修订与并发）** | `derive_mastery_state` 完整规则、`concept_retest` & `task_recall` 队列、`grading_revisions`（争议/撤回）、`Observation` 与多进程锁/恢复 | 跑通 **样例 B/C**、撤回误判回退原状态并释放指纹、双进程并发抢确认仅一次成功、崩溃点恢复测试 |
| **Slice 3（12-Tool 本机 MCP）** | `rmcp` STDIO 12 工具全量接入、批量首答跨进程防剧透门禁、知识点对话暂存与收尾归并预览 | 真实 STDIO 客户端跑通完整学习闭环 + 防剧透负例 + 原 `operation_key` 查回 + 量测 `tools/list` 上下文体积 |
| **Slice 4（笔记扫描与派生视图）** | `concepts scan --dir knowledge`（另传实例数据根 --root）非破坏性登记、`_knowledge_views/` 派生概念卡 + `_Dashboard.md` + Obsidian `.base`、受管笔记冲突保护 | 对只读测试笔记副本重复扫描 0 差异、原文件 SHA-256 100% 不变、Obsidian 与纯文本双视图状态与对话查询 100% 一致 |
| **Slice 5（资料阅读与多模态）** | 多模态作答原件校验/CAS/PDF 页图、`material` 读取/PDFium 文本渲染/HTML 提取、`yt-dlp` 采集与离线 preflight | 隔离真实课程 PDF/HTML/图片/公开视频回放通过，无并发崩溃与路径越界 |
| **Slice 6（QMD 语义薄适配）** | `internal model-host` 命名管道 + Win32 JobObject + 7 分钟空闲回收、复用 `qmd_bridge.mjs` 与双撤权防线、`Concept` 语料投影 | 假桥撤权/混版/错 PID/超时/UTF-16 测试全过；另经授权做隔离真机双会话冷启、空闲回收与长文实测 |
| **Slice 7（轻量备份、恢复与全链路验收）** | 写后异步 `backup tick`、SQLite Online Backup、外部 ZIP 增量归档、离线 `audit`/恢复新根与全套黑盒回归 | 断电/离线盘/同长度损坏注入恢复通过，独立安全/代码审查 `no issues found` |
