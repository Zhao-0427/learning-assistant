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
  size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
  kind TEXT NOT NULL,
  created_at INTEGER NOT NULL
) STRICT;

-- 2. 学习主题、任务、活动与资料范围
CREATE TABLE subjects (
  id        TEXT PRIMARY KEY,
  kind      TEXT NOT NULL CHECK (kind IN ('course', 'book', 'problem_set', 'topic')),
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
  kind         TEXT NOT NULL CHECK (kind IN ('study', 'retest', 'concept_retest', 'task_recall')),
  phase        TEXT NOT NULL CHECK (phase IN ('precheck', 'intake', 'freeze', 'review', 'reading', 'collect', 'feedback', 'paused', 'closed', 'cancelled')),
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
 OR EXISTS (SELECT 1 FROM aliases WHERE alias_key=NEW.alias_key AND concept_id<>NEW.concept_id)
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
  page_count    INTEGER CHECK (page_count > 0),
  width         INTEGER CHECK (width > 0),
  height        INTEGER CHECK (height > 0),
  pages         TEXT,
  fragment      TEXT,
  PRIMARY KEY (attempt_id, ordinal)
) STRICT;

CREATE TRIGGER trg_files_sealed BEFORE INSERT ON submission_files
WHEN NOT EXISTS (SELECT 1 FROM attempts a JOIN activities v ON v.id=a.activity_id WHERE a.id=NEW.attempt_id AND v.phase='collect' AND NOT EXISTS (SELECT 1 FROM grading_revisions g WHERE g.attempt_id=a.id))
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

CREATE TRIGGER question_activity_binding BEFORE INSERT ON questions
WHEN NOT EXISTS (
 SELECT 1 FROM activities a WHERE a.id=NEW.activity_id AND (
 (a.kind='study' AND NEW.item_id IS NULL) OR
 (a.kind IN ('retest','concept_retest') AND EXISTS(SELECT 1 FROM review_items r WHERE r.id=NEW.item_id AND r.kind='concept_retest')) OR
 (a.kind='task_recall' AND (NEW.item_id IS NULL OR EXISTS(SELECT 1 FROM review_items r WHERE r.id=NEW.item_id AND r.kind='task_recall' AND r.task_id=a.task_id)))
 ))
BEGIN SELECT RAISE(ABORT,'activity review binding'); END;

CREATE VIEW effective_assessments AS
SELECT c.*, a.seq, a.study_day, a.independence, a.hints, a.seenness,
       (a.missing_reason IS NULL) AS original_supported,
       q.fingerprint, q.variation, CASE x.kind WHEN 'retest' THEN 'concept_retest' WHEN 'concept_retest' THEN 'concept_retest' WHEN 'task_recall' THEN 'task_recall' ELSE NULL END AS review_kind, r.concept_id AS review_target
FROM concept_assessments c
JOIN latest_grade g USING (attempt_id, rev)
JOIN attempts a ON a.id = c.attempt_id
JOIN questions q ON q.id = a.question_id
JOIN activities x ON x.id=a.activity_id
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
  consumed_ms  INTEGER,
  preview_kind TEXT NOT NULL DEFAULT 'close' CHECK(preview_kind IN ('close','review','regrade','schedule','note','concept_scan','material_attach'))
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
  generation  INTEGER NOT NULL CHECK (generation > 0),
  expected_sha TEXT,
  conflict TEXT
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

CREATE TRIGGER immutable_objects_UPDATE BEFORE UPDATE ON objects BEGIN SELECT RAISE(ABORT, 'append only'); END;
CREATE TRIGGER immutable_objects_DELETE BEFORE DELETE ON objects BEGIN SELECT RAISE(ABORT, 'append only'); END;
CREATE TRIGGER immutable_questions_UPDATE BEFORE UPDATE ON questions BEGIN SELECT RAISE(ABORT, 'append only'); END;
CREATE TRIGGER immutable_questions_DELETE BEFORE DELETE ON questions BEGIN SELECT RAISE(ABORT, 'append only'); END;
CREATE TRIGGER immutable_attempts_UPDATE BEFORE UPDATE ON attempts BEGIN SELECT RAISE(ABORT, 'append only'); END;
CREATE TRIGGER immutable_attempts_DELETE BEFORE DELETE ON attempts BEGIN SELECT RAISE(ABORT, 'append only'); END;
CREATE TRIGGER immutable_submission_files_UPDATE BEFORE UPDATE ON submission_files BEGIN SELECT RAISE(ABORT, 'append only'); END;
CREATE TRIGGER immutable_submission_files_DELETE BEFORE DELETE ON submission_files BEGIN SELECT RAISE(ABORT, 'append only'); END;
CREATE TRIGGER immutable_answer_events_UPDATE BEFORE UPDATE ON answer_events BEGIN SELECT RAISE(ABORT, 'append only'); END;
CREATE TRIGGER immutable_answer_events_DELETE BEFORE DELETE ON answer_events BEGIN SELECT RAISE(ABORT, 'append only'); END;
CREATE TRIGGER immutable_attempt_sources_UPDATE BEFORE UPDATE ON attempt_sources BEGIN SELECT RAISE(ABORT, 'append only'); END;
CREATE TRIGGER immutable_attempt_sources_DELETE BEFORE DELETE ON attempt_sources BEGIN SELECT RAISE(ABORT, 'append only'); END;
CREATE TRIGGER immutable_grading_revisions_UPDATE BEFORE UPDATE ON grading_revisions BEGIN SELECT RAISE(ABORT, 'append only'); END;
CREATE TRIGGER immutable_grading_revisions_DELETE BEFORE DELETE ON grading_revisions BEGIN SELECT RAISE(ABORT, 'append only'); END;
CREATE TRIGGER immutable_concept_assessments_UPDATE BEFORE UPDATE ON concept_assessments BEGIN SELECT RAISE(ABORT, 'append only'); END;
CREATE TRIGGER immutable_concept_assessments_DELETE BEFORE DELETE ON concept_assessments BEGIN SELECT RAISE(ABORT, 'append only'); END;
CREATE TRIGGER immutable_recall_events_UPDATE BEFORE UPDATE ON recall_events BEGIN SELECT RAISE(ABORT, 'append only'); END;
CREATE TRIGGER immutable_recall_events_DELETE BEFORE DELETE ON recall_events BEGIN SELECT RAISE(ABORT, 'append only'); END;

CREATE TABLE sessions (
 activity_id TEXT PRIMARY KEY REFERENCES activities(id), questions TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(questions)), resume_phase TEXT NOT NULL DEFAULT 'intake', version INTEGER NOT NULL DEFAULT 1 CHECK(version>0)
) STRICT;
CREATE TABLE acquisition_plans (digest TEXT PRIMARY KEY CHECK(length(digest)=64), body TEXT NOT NULL CHECK(json_valid(body)), byte_budget INTEGER NOT NULL CHECK(byte_budget>0)) STRICT;
CREATE TABLE acquisition_jobs (id TEXT PRIMARY KEY, plan_digest TEXT NOT NULL REFERENCES acquisition_plans(digest), state TEXT NOT NULL CHECK(state IN ('queued','running','cancelled','failed','done','succeeded')), retries INTEGER NOT NULL DEFAULT 0 CHECK(retries BETWEEN 0 AND 3)) STRICT;
CREATE TABLE acquisition_candidates (
 id TEXT PRIMARY KEY, job_id TEXT REFERENCES acquisition_jobs(id), subject_id TEXT NOT NULL REFERENCES subjects(id), title TEXT NOT NULL,
 source_uri TEXT NOT NULL, original_sha TEXT NOT NULL REFERENCES objects(sha), text_sha TEXT REFERENCES objects(sha), mime TEXT NOT NULL,
 created_ms INTEGER NOT NULL
) STRICT;
CREATE TRIGGER immutable_candidates_update BEFORE UPDATE ON acquisition_candidates BEGIN SELECT RAISE(ABORT,'append only'); END;
CREATE TRIGGER immutable_candidates_delete BEFORE DELETE ON acquisition_candidates BEGIN SELECT RAISE(ABORT,'append only'); END;
CREATE TABLE acquisition_errors (job_id TEXT PRIMARY KEY REFERENCES acquisition_jobs(id), message TEXT NOT NULL) STRICT;
PRAGMA user_version = 6;




CREATE TABLE operation_delivery(operation_key TEXT PRIMARY KEY REFERENCES operations(operation_key),status TEXT NOT NULL) STRICT;

CREATE TABLE operation_notes(operation_key TEXT NOT NULL REFERENCES operations(operation_key),path_key TEXT NOT NULL,generation INTEGER NOT NULL,desired_sha TEXT NOT NULL,PRIMARY KEY(operation_key,path_key)) STRICT;

CREATE TABLE teaching_followups (
  id TEXT PRIMARY KEY NOT NULL,
  subject_id TEXT NOT NULL REFERENCES subjects(id),
  source_activity_id TEXT NOT NULL REFERENCES activities(id),
  source_observation_id TEXT REFERENCES observations(id),
  concept_id TEXT REFERENCES concepts(id),
  summary TEXT NOT NULL CHECK(length(trim(summary))>0),
  suggested_check TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL CHECK(status IN ('open','resolved','dismissed')),
  resolution_note TEXT,
  resolved_activity_id TEXT REFERENCES activities(id),
  created_ms INTEGER NOT NULL,
  resolved_ms INTEGER,
  CHECK((status='open') = (resolved_ms IS NULL))
) STRICT;
CREATE INDEX idx_teaching_followups_subject_status ON teaching_followups(subject_id,status,created_ms);

COMMIT;
