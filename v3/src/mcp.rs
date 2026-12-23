use crate::{
    contract::{AnswerEvent, Attempt, ClosePlan, ConfirmationSource, Error, Question, json_enum},
    db, evidence, mastery, objects, preview, review, views,
};
use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
macro_rules! input {($n:ident {$($f:ident:$t:ty),* $(,)?})=>{#[derive(Deserialize,Serialize,schemars::JsonSchema)] #[serde(deny_unknown_fields)] pub struct $n {$(pub $f:$t),*}}}
macro_rules! choices {
    ($name:ident {$($v:ident),*}) => {
        #[derive(Clone,Copy,PartialEq,Eq,Deserialize,Serialize,schemars::JsonSchema)]
        #[serde(rename_all="snake_case")]
        pub enum $name {$($v),*}
    }
}
choices!(GuideTopic {
    Entry,
    Rules,
    Record,
    Review,
    Mcp
});
choices!(OverviewView {
    Home,
    Subjects,
    Tasks,
    Activity,
    Scope,
    Concepts
});
choices!(ContextMode { Context, Search });
choices!(DocumentKind {
    Note,
    Material,
    Submission
});
choices!(DocumentAction { List, Check, Read });
choices!(DocumentReadMode { Text, Image });
choices!(InspectKind {
    Concept,
    Preview,
    Operation,
    Jobs,
    Source
});
choices!(SessionAction {
    Read,
    Start,
    Freeze,
    Pause,
    Resume,
    Phase
});
choices!(ActivityKind {
    Study,
    ConceptRetest,
    TaskRecall
});
choices!(SessionPhase {
    Intake,
    Reading,
    Freeze,
    Collect,
    Review
});
choices!(HistoryAction { Find, Read });
choices!(AcquisitionAction {
    Start,
    Check,
    Cancel,
    Retry
});
input!(Guide {topic:GuideTopic,subject:Option<String>});
input!(Overview {view:OverviewView,subject:Option<String>,filter:Option<String>});
input!(Context {activity_id:Option<String>,mode:ContextMode,query:Option<String>,semantic:Option<bool>});
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Documents {
    pub kind: DocumentKind,
    pub action: DocumentAction,
    pub r#ref: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "selector_string"
    )]
    #[schemars(with = "String", length(min = 1), regex(pattern = r"\S"))]
    pub subject: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "selector_string"
    )]
    #[schemars(with = "String", length(min = 1), regex(pattern = r"\S"))]
    pub task_key: Option<String>,
    pub range: Option<[usize; 2]>,
    pub mode: Option<DocumentReadMode>,
    pub page_start: Option<u16>,
    pub page_end: Option<u16>,
    pub page: Option<u16>,
    pub max_dim: Option<u32>,
}
pub(crate) fn selector_string<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<String>, D::Error> {
    let value = String::deserialize(d)?;
    if value.trim().is_empty() {
        return Err(serde::de::Error::custom(
            "selector must be non-empty; search overview(view=tasks,filter=title)",
        ));
    }
    Ok(Some(value))
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Inspect {
    pub kind: InspectKind,
    pub id: Option<String>,
    pub key: Option<String>,
    /// 仅 source 查询：主题 ID 或 slug；与 source_uri 精确定位，不跨主题复用 ID。
    pub subject: Option<String>,
    /// 仅 source 查询：已核对的完整来源 URL，需同时提供 subject。
    pub source_uri: Option<String>,
}
input!(Session {action:SessionAction,kind:Option<ActivityKind>,activity_id:Option<String>,task_id:Option<String>,phase:Option<SessionPhase>,questions:Option<Vec<Question>>,operation_key:Option<String>});
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
#[schemars(transform = object_schema)]
pub enum Record {
    Followup {
        payload: review::FollowupAction,
        operation_key: Option<String>,
    },
    Attach {
        payload: crate::documents::Attachment,
        operation_key: Option<String>,
    },
    First {
        payload: Attempt,
        operation_key: Option<String>,
    },
    Event {
        payload: AnswerEvent,
        operation_key: Option<String>,
    },
    Propose {
        payload: ClosePlan,
        operation_key: Option<String>,
    },
    Observe {
        payload: review::Observation,
        operation_key: Option<String>,
    },
    Process {
        activity_id: String,
        text: String,
        operation_key: Option<String>,
    },
}
input!(History {action:HistoryAction,query:Option<String>,concept_id:Option<String>});
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(
    tag = "kind",
    content = "payload",
    rename_all = "snake_case",
    deny_unknown_fields
)]
#[schemars(transform = object_schema)]
pub enum Prepare {
    SubjectRules(review::SubjectRulesPlan),
    MaterialSources(crate::acquisition::MaterialSources),
    MaterialAttach(crate::acquisition::AttachRequest),
    Close(ClosePlan),
    Review(review::ReviewPlan),
    Regrade(review::RegradePlan),
    Schedule(review::SchedulePlan),
    Note(views::NoteInput),
    ConceptScan(Scan),
}
input!(Scan { dir: String });
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct Limits {
    /// 总字节预算：单条 1..20971520；批量 1..268435456，每项不超过 20 MiB。
    #[schemars(range(min = 1, max = 268435456))]
    pub max_bytes: u64,
    /// 必须 >= 实际条数且 >= 1；单条恰好一项，批量 1..50 项。
    #[schemars(range(min = 1))]
    pub max_items: u32,
}
/// 单条 source_id/source_type/selection:[完整目标]，或批量 items，二者互斥；不联网。
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = preflight_schema)]
pub struct Preflight {
    /// 已登记来源记录 ID；不是域名、URL、任务 ID 或讲次名称。
    pub source_id: Option<String>,
    /// 单条专用，恰好一项：完整 URL，或 local_import 的实例外绝对文件路径。
    #[schemars(length(max = 1))]
    pub selection: Option<Vec<String>>,
    /// 批量专用，省略顶层 source_id/source_type/selection/subtitle_language。
    #[schemars(length(min = 1, max = 50))]
    pub items: Option<Vec<crate::acquisition::PlanItem>>,
    pub limits: Limits,
    #[schemars(with = "Option<crate::acquisition::SourceType>")]
    pub source_type: Option<String>,
    /// 默认 30 秒；单条 1..120，批量总计 1..1800，每项仍限 120 秒。
    #[schemars(range(min = 1, max = 1800))]
    pub timeout_seconds: Option<u64>,
    /// 单条 yt_dlp_subtitle 专用，1..8 个逗号分隔语言标签；批量放在对应项内。
    pub subtitle_language: Option<String>,
}
fn preflight_schema(schema: &mut schemars::Schema) {
    // 保留 Option/null 及旧批量空字段兼容；按模式表达真正的条件要求。
    // 顶层允许历史占位空串，单条分支用 minLength 排除它；items 内仍是五种类型。
    if let Some(values) = schema
        .get_mut("properties")
        .and_then(|p| p.get_mut("source_type"))
        .and_then(|t| t.get_mut("enum"))
        .and_then(Value::as_array_mut)
    {
        values.push(json!(""));
    }
    schema.insert("oneOf".into(), json!([
        {"required":["source_id","source_type","selection"],"properties":{"source_id":{"type":"string","minLength":1},"source_type":{"type":"string","minLength":1},"selection":{"type":"array","minItems":1},"items":{"type":"null"}}},
        {"required":["items"],"properties":{"items":{"type":"array"},"source_id":{"type":["string","null"],"maxLength":0},"source_type":{"type":["string","null"],"maxLength":0},"selection":{"type":["array","null"],"maxItems":0},"subtitle_language":{"type":"null"}}}
    ]));
}
input!(Confirm {
    preview_id: String,
    rendered_digest: String,
    operation_key: String,
    confirmation_source: ConfirmationSource
});
input!(Acquisition {action:AcquisitionAction,plan_digest:Option<String>,job_id:Option<String>});
fn invalid(s: impl Into<String>) -> Error {
    Error::InvalidInput(s.into())
}
fn required(v: &Option<String>) -> crate::contract::Result<&str> {
    v.as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("missing identifier"))
}
pub fn collecting(c: &Connection) -> crate::contract::Result<bool> {
    Ok(c.query_row("SELECT EXISTS(SELECT 1 FROM activities a LEFT JOIN sessions s ON s.activity_id=a.id WHERE a.phase='collect' OR (a.phase='paused' AND s.resume_phase='collect'))",[],|r|r.get(0))?)
}
pub fn guard(c: &Connection) -> crate::contract::Result<()> {
    if collecting(c)? {
        return Err(invalid(
            "SpoilerBlocked: collect 阶段隐藏历史错因、答案和解法",
        ));
    }
    Ok(())
}
pub fn guard_document(c: &Connection, _path: &str) -> crate::contract::Result<()> {
    guard(c)
}

#[derive(Clone)]
pub struct Mcp {
    root: PathBuf,
    tool_router: ToolRouter<Self>,
}
impl Mcp {
    fn call(
        &self,
        f: impl FnOnce(&mut Connection, &Path) -> crate::contract::Result<Value>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        let result = (|| {
            let _lock = crate::windows::shared(&self.root)?;
            let mut c = db::connect(&self.root)?;
            f(&mut c, &self.root)
        })();
        Ok(match result {
            Ok(v) => CallToolResult::success(vec![ContentBlock::text(v.to_string())]),
            Err(e) => CallToolResult::error(vec![ContentBlock::text(e.to_string())]),
        })
    }
}
#[tool_router]
impl Mcp {
    #[tool(description = "v3 严格私教指引：entry/rules/record/review/mcp")]
    async fn guide(
        &self,
        Parameters(i): Parameters<Guide>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        self.call(|c, root| {
            let guide = match i.topic {
                GuideTopic::Entry => "先 overview(view=home) 看主题、任务、待处理教学跟进(open_followups)与复习队列；session(action=start) 开课，讲次摸底用 record(action=observe, payload.kind=baseline)。按下述 Lecture 或 Lab/HW 流程推进：读后讨论中暴露但暂未进入正式考核的盲区或待下讲衔接点，用 record(action=followup, payload.op=open) 留档并在后续课/作业中 resolve/dismiss 闭环；需要正式检验时先 freeze 冻题，再进入 collect 批量收首答，进入 review 后统一反馈并查历史（含 courses/knowledge 笔记实时检索与双链）。收尾 prepare 展示完整 rendered 预览，用户明确确认后 confirm(confirmation_source=ai_relay)。不剧透；首答与帮助条件不可篡改；提示后改对不算独立掌握；取消旧版 history_review_required 写前阻断。",
                GuideTopic::Rules => "一对一教学先诊断再推进，每次聚焦一个可验证落点。ConceptAssessment 按 (attempt_id, concept_id) 各记各账，零连坐。ErrorCause 中 slip 默认 needs_retest=false，仅留档；conceptual/procedural/transfer/recall_gap/prerequisite 默认追踪。Observation：baseline 课前基线、confusion 困惑、overload 过载、milestone 进步节点。跨课轻跟进使用 teaching_followups（record action=followup），与 MasteryState 及 review_items 严格分离：普通讲次无正式考核题时不强建空占位概念，不污染 +1/+7 复测队列。先给独立思考空间，按需逐级提示，避免过度脚手架；过载时缩小步幅、减少并行概念；正向反馈具体指出有效策略，不把受助成功算成独立掌握。",
                GuideTopic::Record => "record 七动作：first 保存冻结题的原始首答与帮助条件；event 追加提示、修正等事件而不覆盖首答；process 留存活动过程；propose 暂存归并提案；observe 记录 baseline/confusion/overload/milestone 诊断信号；followup（op=open/resolve/dismiss）记录并闭环跨课轻量教学跟进（不入掌握度与复测队列，自动浮出于 home/context）；attach 登记提交附件。prepare 类型：subject_rules 预览并经确认更新主题已采用规则快照，仅影响新活动、不改写既有历史活动快照；close 活动收尾（普通讲次无新概念/评估属正常情况）；review 复习结果；regrade 随时追加重评；schedule 调整复习安排；note 笔记更新；concept_scan 扫描概念候选；material_sources 登记采集来源（支持公网无片段 URL 与 local:// 逻辑来源）；material_attach 将单条或批量（1–100 项）采集候选一次预览转正并按同哈希复用最新 allowed 版本，传 subject+task_key 或 task_id 时关联该版本。重要变更展示完整 rendered 后再明确确认。同一逻辑写入固定 operation_key 与原始载荷；超时先 inspect(kind=operation, key=原 operation_key) 查回回执，绝不盲重发或换键重做。",
                GuideTopic::Review => "concept_retest：+1/+7 天两连独立变式过关；用 session(action=start, kind=concept_retest) 开始，冻结题绑定 item_id 与非空 variation，首答保持同一绑定及帮助条件。task_recall：讲后轻量巩固，用 kind=task_recall；不替代复测信用，暴露真实缺口直接记录对应知识点。可随时 prepare(kind=regrade) 追加重评，状态 graded/disputed/voided，保留原证据与裁定轨迹，完整预览确认后生效。",
                GuideTopic::Mcp => "12 工具分层：L1 只读 guide/overview/context/documents/inspect；L2 会话与准备 session/record/history/prepare/preflight；L3 确认与采集 confirm/acquisition。collect（含暂停后待恢复 collect）阶段跨进程防剧透，禁止读取历史错因、笔记、答案与解法；先完成首答再 review。documents(mode=image) 读取 PDF/图片；context(mode=search, semantic=true) 优先对概念、观察、已完成范围及 courses/knowledge 笔记做实时词法与双链/反链检索，全量词法 0 命中时再由跨课 QMD 语义补召回安全投影候选。资料采集分层：公开 HTML/PDF/纯文本（http_text）/公开 Google 导出与受信 YouTube 单轨字幕走 preflight + acquisition（支持单条或 1–50 项批量及失败项局部 retry）；Coursera 等登录态动态站或受限 Google Drive 经本机受控工具／持久化浏览器导出至实例外目录后统一走 local_import 预览转正。MCP 严禁伪造 cli_local，只能在用户看完完整 rendered 并明确确认后以 ai_relay 提交。",
            };
            let mut guide=guide.to_owned();
            if matches!(i.topic, GuideTopic::Entry|GuideTopic::Rules|GuideTopic::Record) {
                guide.push_str("默认全程使用简体中文出题、讲解、点评与收尾总结；遇英文原版教材、讲义或作业题时，翻译或转述为简体中文呈现，代码、标识符与必要术语可保留原文或括注。普通新任务或新习题首答默认 seenness=unseen，明确见过或做过原题、复用旧题才记 seen，仅历史导入缺失记 unknown。Lecture 新讲次：若课程规则要求备课，模型先按本讲清单读完可用资料，说明已读范围与缺项（AI 备课，不要求学习者先看资料再预检）；随后在 intake 做 1–2 道具体诊断题，一次一题，不剧透、不入正式错题账，记 record(action=observe, payload.kind=baseline)。预检完成调用 session(action=phase, phase=reading)，给出官方视频/教材入口与预检关注点，把节奏交还学习者自行看视频/读教材，期间可随时提问或暂停，不强推正式题。读完回来后围绕核心机制与实际疑问开展读后讨论，需要正式检验理解并留档概念证据时再 freeze 冻题、collect 收首答、review 统一反馈并查历史。最后 prepare(kind=close) 展示完整 rendered 预览，用户明确确认后 confirm(confirmation_source=ai_relay)。续接处于 reading 或后续阶段时不重做预检。Lab/HW/习题直接按课程规则推进，已有明确题面则冻题收首答，独立编程作业由学习者按课程规则先独立完成，求助或审阅时介入，不做口头自评问卷。做题看图或讲解引用图例时，在允许读资料的阶段调用 documents(mode=image)，用返回的 markdown_image（对应 rendered_path）直接贴 Markdown 图片到会话。PDF 代码用多行代码块保留缩进。");
            }
            if matches!(i.topic, GuideTopic::Mcp | GuideTopic::Record) { guide.push_str("普通 study 活动冻题勿填 question.item_id（仅 concept_retest/task_recall 绑定复习项时使用）。"); }
            let policy: i64 = c.query_row("SELECT policy_version FROM instance", [], |r| r.get(0))?;
            let mut result = json!({"topic":i.topic,"policy_version":policy,"guide":guide,"acquisition_contract":{
                "interface_version":crate::acquisition::INTERFACE_VERSION,"task_link_selectors":"subject-task-key-v1","refresh":crate::acquisition::RECOVERY
            }});
            if matches!(i.topic, GuideTopic::Mcp) {
                result["acquisition_contract"] = acquisition_contract();
            }
            if let Some(subject) = &i.subject {
                let id = subject_id(c, subject)?;
                let sha: String = c.query_row("SELECT rules_sha FROM subjects WHERE id=?1", [&id], |r| r.get(0))?;
                result["subject"] = find(c, "subjects", &id)?;
                result["subject_rules"] = json!(String::from_utf8_lossy(&objects::read(root, &sha)?));
            }
            Ok(result)
        })
    }
    #[tool(
        description = "tasks 支持可选 subject 与非空 filter（标题/local_key 字面子串，英文忽略大小写）；home/subjects/tasks/activity/scope/concepts；统一概念派生状态、未关闭教学跟进与分列复习队列"
    )]
    async fn overview(
        &self,
        Parameters(i): Parameters<Overview>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        self.call(|c, _| {
            if (i.filter.is_some() && !matches!(i.view, OverviewView::Tasks)) || (i.subject.is_some() && matches!(i.view, OverviewView::Concepts | OverviewView::Scope)) {
                return Err(invalid("subject/filter combination not supported"));
            }
            let subject = i.subject.as_deref().map(|s| subject_id(c, s)).transpose()?;
            let filtered = |table: &str, field: &str| -> crate::contract::Result<Value> {
                let all = evidence::list(c, table)?;
                Ok(json!(all.as_array().unwrap().iter().filter(|r| subject.as_ref().is_none_or(|s| r[field] == *s)).collect::<Vec<_>>()))
            };
            match i.view {
                OverviewView::Subjects => filtered("subjects", "id"),
                OverviewView::Tasks => {
                    let all = filtered("tasks", "subject_id")?;
                    let Some(filter) = &i.filter else { return Ok(all); };
                    if filter.trim().is_empty() { return Err(invalid("tasks filter must be non-empty")); }
                    let needle = filter.to_ascii_lowercase();
                    Ok(json!(all.as_array().unwrap().iter().filter(|r| ["title", "local_key"].iter().any(|k| r[k].as_str().unwrap_or("").to_ascii_lowercase().contains(&needle))).collect::<Vec<_>>()))
                },
                OverviewView::Activity => {
                    let tasks = filtered("tasks", "subject_id")?;
                    let all = evidence::list(c, "activities")?;
                    Ok(json!(all.as_array().unwrap().iter().filter(|a| tasks.as_array().unwrap().iter().any(|t| t["id"] == a["task_id"])).collect::<Vec<_>>()))
                }
                OverviewView::Concepts => named_concepts(c,None),
                OverviewView::Scope => rows(c, "SELECT * FROM completed_ranges"),
                OverviewView::Home => {
                    let _snapshot = db::ReadSnapshot::new(c)?;
                    let mut active=named_concepts(c,None)?;
                    let mut counts=json!({"mastered":0,"needs_retest":0,"regressed":0,"assisted_only":0,"unassessed":0,"total":active.as_array().unwrap().len()});
                    active.as_array_mut().unwrap().retain(|v|{
                        let state=v["mastery"]["state"].as_str().unwrap();
                        counts[state]=json!(counts[state].as_u64().unwrap()+1);
                        state!="unassessed"
                    });
                    let open_followups = if collecting(c)? { json!([]) } else { review::list_open_followups(c,subject.as_deref())? };
                    Ok(json!({"open_followups":open_followups,"subjects":filtered("subjects", "id")?,"concept_summary":counts,"active_concepts":active,"concepts_scope":"global","review_queue":review::list_review_queue(c,subject.as_deref(),db::study_day(c)?)?,"tasks":filtered("tasks", "subject_id")?}))},
            }
        })
    }
    #[tool(
        description = "活动上下文（含本主题 open_followups）或跨课词法/笔记双链检索；collect 阶段防剧透；semantic=true 仅在无词法命中时由 QMD 语义补召回"
    )]
    async fn context(
        &self,
        Parameters(i): Parameters<Context>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        self.call(|c,root|{match i.mode{ContextMode::Search=>crate::qmd::search(root,c,i.query.as_deref().unwrap_or(""),i.semantic.unwrap_or(false)),ContextMode::Context=>{guard(c)?;let id=required(&i.activity_id)?;let task=find(c,"tasks",find(c,"activities",id)?["task_id"].as_str().unwrap())?;Ok(json!({"open_followups":review::list_open_followups(c,task["subject_id"].as_str())?,"activity":find(c,"activities",id)?,"task":find(c,"tasks",find(c,"activities",id)?["task_id"].as_str().unwrap())?,"concepts":mastery::all(c)?,"observations":review::list_observations(c,None)?,"semantic_status":"disabled: lexical only"}))},}})
    }
    #[tool(
        description = "material list 使用 ref=任务ID 或互斥的 subject=主题ID或slug+task_key=完整local_key；安全读取 knowledge/courses 笔记及已登记 UTF-8 资料；range 为字符起止位置"
    )]
    async fn documents(
        &self,
        Parameters(i): Parameters<Documents>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        let result = self.call(|c, root| {
            guard(c)?;
            let selected = if i.subject.is_some() || i.task_key.is_some() {
                if i.kind != DocumentKind::Material || i.action != DocumentAction::List || i.r#ref.is_some() {
                    return Err(invalid("subject+task_key only supports documents(kind=material,action=list), exclusive with ref"));
                }
                resolve_task(c, None, i.subject.as_deref(), i.task_key.as_deref())?
            } else { None };
            if let Some(task) = selected { return crate::documents::list_task_materials(c, &task); }
            if i.kind == DocumentKind::Note {
                let path = i.r#ref.as_deref().unwrap_or("knowledge");
                return match i.action {
                    DocumentAction::List => views::list_notes(root, path),
                    DocumentAction::Check => {
                        views::safe_path(root, path)?;
                        Ok(json!({"safe":true}))
                    }
                    DocumentAction::Read => apply_range(views::read_note(root, path)?, i.range),
                };
            }
            match i.action {
                DocumentAction::List if i.kind == DocumentKind::Material && i.r#ref.is_some() => {
                    crate::documents::list_task_materials(c, required(&i.r#ref)?)
                }
                DocumentAction::List => crate::documents::list(c),
                DocumentAction::Check => crate::documents::check(c, root),
                DocumentAction::Read => crate::documents::read(
                    c,
                    root,
                    &json_enum(&i.kind),
                    required(&i.r#ref)?,
                    &json_enum(&i.mode.unwrap_or(DocumentReadMode::Text)),
                    i.range,
                    i.page.or(i.page_start).unwrap_or(1),
                    i.page_end.or(i.page).or(i.page_start).unwrap_or(1),
                    i.max_dim.unwrap_or(1600),
                ),
            }
        })?;
        if result.is_error != Some(true) && i.mode == Some(DocumentReadMode::Image) {
            if let Some(v) = result
                .content
                .first()
                .and_then(|b| b.as_text())
                .and_then(|t| serde_json::from_str::<Value>(&t.text).ok())
            {
                if let Some(data) = v["data"].as_str() {
                    let mime = v["mime"].as_str().unwrap_or("image/png");
                    return Ok(CallToolResult::success(vec![
                        ContentBlock::text(
                            json!({"width":v["width"],"height":v["height"],"mime":mime,"page":v["page"],"page_count":v["page_count"],"sha":v["sha"],"rendered_path":v["rendered_path"],"markdown_image":v["markdown_image"]})
                                .to_string(),
                        ),
                        ContentBlock::image(data, mime),
                    ]));
                }
            }
        }
        Ok(result)
    }

    #[tool(
        description = "概念证据链、预览、原 operation_key 回执、作业。来源详情 inspect(kind=source,id=来源ID)；精确查重 inspect(kind=source,subject=主题ID或slug,source_uri=完整URL)，返回数组。无记录先 prepare(material_sources) 完整预览确认。"
    )]
    async fn inspect(
        &self,
        Parameters(i): Parameters<Inspect>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        self.call(|c, root| {
            if i.subject.is_some() || i.source_uri.is_some() {
                if i.kind != InspectKind::Source || i.id.is_some() || i.key.is_some() {
                    return Err(invalid("inspect: subject/source_uri 仅用于 source 查询，与 id/key 互斥"));
                }
                guard(c)?;
                let subject = i.subject.as_deref().ok_or_else(|| invalid("inspect.source: source_uri 查询必须同时传 subject（主题 ID 或 slug），避免跨主题误认"))?;
                return sources(c, &subject_id(c, subject)?, i.source_uri.as_deref());
            }
            let id =
                i.id.as_deref()
                    .or(i.key.as_deref())
                    .ok_or_else(|| if i.kind == InspectKind::Source {
                        invalid("inspect.source: 必须传 id/key；来源查重用 inspect(kind=\"source\",subject=主题ID或slug,source_uri=完整URL)，无记录则 prepare(kind=\"material_sources\") 完整预览确认；当前调用指引 guide(topic=\"mcp\")")
                    } else { invalid("id/key") })?;
            match i.kind {
                InspectKind::Concept => {
                    guard(c)?;
                    evidence::show_concept(c, id)
                }
                InspectKind::Preview => {
                    guard(c)?;
                    review::show_preview(c, root, id)
                }
                InspectKind::Operation => review::show_operation(c, root, id),
                InspectKind::Jobs => crate::acquisition::job(c, id),
                InspectKind::Source => {
                    guard(c)?;
                    source(c, id)
                }
            }
        })
    }
    #[tool(
        description = "持久化活动 start/freeze/pause/resume/phase/read；阶段 intake/reading/freeze/collect/review"
    )]
    async fn session(
        &self,
        Parameters(i): Parameters<Session>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        self.call(|c,_|{
 if i.action!=SessionAction::Start && i.kind.is_some() {return Err(invalid("kind only allowed for start"));}
 let kind=json_enum(&i.kind.unwrap_or(ActivityKind::Study));
 if i.action==SessionAction::Read {return find(c,"activities",required(&i.activity_id)?);}
 db::record_tx(c,i.operation_key.as_deref(),&i,|tx|{
 let id=i.activity_id.clone().unwrap_or_else(db::id);
 if i.action==SessionAction::Start {let task=required(&i.task_id)?;tx.execute("INSERT INTO activities(id,task_id,kind,phase,rules_sha,started_ms,version) SELECT ?1,t.id,?4,'intake',s.rules_sha,?3,1 FROM tasks t JOIN subjects s ON s.id=t.subject_id WHERE t.id=?2",params![id,task,db::now(),kind])?;if tx.changes()==0{return Err(Error::NotFound(task.into()));}tx.execute("INSERT INTO sessions(activity_id) VALUES(?1)",[&id])?;}
 else {let old:String=tx.query_row("SELECT phase FROM activities WHERE id=?1",[&id],|r|r.get(0))?;if ["closed","cancelled"].contains(&old.as_str()){return Err(invalid("terminal activity"));}
 if old=="paused" && i.action!=SessionAction::Resume {return Err(invalid("paused only allows resume"));}
 let phase=match i.action{SessionAction::Freeze=>{if old=="collect"{return Err(invalid("cannot refreeze collect"));}let mut q=i.questions.clone().ok_or_else(||invalid("questions required"))?;for question in &mut q { if question.id.is_empty(){question.id=db::id();} }if q.is_empty(){return Err(invalid("empty questions"));}let ids:std::collections::BTreeSet<_>=q.iter().map(|q|&q.id).collect();if ids.len()!=q.len(){return Err(invalid("duplicate frozen question ID"));}for question in &q { evidence::validate_binding(tx, &id, question.item_id.as_deref())?; }tx.execute("UPDATE sessions SET questions=?2,version=version+1 WHERE activity_id=?1",params![id,serde_json::to_string(&q)?])?;if tx.changes()!=1{return Err(invalid("session missing"));}"freeze".to_string()},SessionAction::Pause=>{tx.execute("UPDATE sessions SET resume_phase=?2 WHERE activity_id=?1",params![id,old])?;if tx.changes()!=1{return Err(invalid("session missing"));}"paused".into()},SessionAction::Resume=>{if old!="paused"{return Err(invalid("not paused"));}tx.query_row("SELECT resume_phase FROM sessions WHERE activity_id=?1",[&id],|r|r.get(0))?},SessionAction::Phase=>{let p=json_enum(&i.phase.ok_or_else(|| invalid("phase required"))?);if (old=="collect" && p!="review") || (p=="collect" && old!="freeze"){return Err(invalid("freeze required"));}if p=="freeze" {return Err(invalid("use freeze with questions"));}if p=="collect" {let frozen:String=tx.query_row("SELECT questions FROM sessions WHERE activity_id=?1",[&id],|r|r.get(0))?;if serde_json::from_str::<Vec<Question>>(&frozen)?.is_empty(){return Err(invalid("nonempty frozen questions required"));}}p},_=>return Err(invalid("action"))};tx.execute("UPDATE activities SET phase=?2,version=version+1 WHERE id=?1",params![id,phase])?;
 }db::bump(tx)?;find(tx,"activities",&id)
 })})
    }
    #[tool(
        description = "强类型首答、纠错、过程、知识归并提案、观察、跨课教学跟进与附件；可用 operation_key 幂等重放"
    )]
    async fn record(
        &self,
        Parameters(i): Parameters<Record>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        self.call(|c,root|match &i{
 Record::Followup{payload,operation_key}=>review::record_followup(c,payload,operation_key.as_deref()),
 Record::Attach{payload,operation_key}=>crate::documents::attach_submission_file(c,root,payload,operation_key.as_deref()),
 Record::First{payload,operation_key}=>{
 evidence::record_first_answer_with_key(c,payload,operation_key.as_deref())},Record::Event{payload,operation_key}=>evidence::record_answer_event_with_key(c,payload,operation_key.as_deref()),Record::Propose{payload,operation_key}=>evidence::stage_proposal_with_key(c,root,payload,operation_key.as_deref()),Record::Observe{payload,operation_key}=>review::record_observation_with_key(c,payload,operation_key.as_deref()),Record::Process{activity_id,text,operation_key}=>{let bytes=text.as_bytes();let sha=objects::put_bytes(root,bytes)?;db::record_tx(c,operation_key.as_deref(),&i,|tx|{objects::register(tx,&sha,bytes.len(),"process")?;let id=db::id();tx.execute("INSERT INTO drafts SELECT ?1,id,'process',1,?3,rules_sha FROM activities WHERE id=?2",params![id,activity_id,sha])?;if tx.changes()!=1{return Err(Error::NotFound(activity_id.clone()));}db::bump(tx)?;Ok(json!({"draft_id":id}))})}})
    }
    #[tool(description = "只读历史 find/read；无 history_review_required；collect 阶段拦截")]
    async fn history(
        &self,
        Parameters(i): Parameters<History>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        self.call(|c, root| {
            guard(c)?;
            match i.action {
                HistoryAction::Find => search(c, root, i.query.as_deref().unwrap_or("")),
                HistoryAction::Read => evidence::show_concept(c, required(&i.concept_id)?),
            }
        })
    }
    #[tool(
        description = "准备完整 rendered 预览。material_sources payload={subject_id,sources:[{source_uri,title}]}；material_attach payload={candidate_id,task_id? 或 subject+task_key} 或 {items:[{candidate_id,task_id? 或 subject+task_key}]}（1..100）。来源登记与候选转正分别完整展示并明确确认；还支持 subject_rules/close/review/regrade/schedule/note/concept_scan。schema 显示 unknown 时读 guide(topic=mcp).acquisition_contract.examples。"
    )]
    async fn prepare(
        &self,
        Parameters(i): Parameters<Prepare>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        self.call(|c, root| {
            guard(c)?;
            let p = match i {
                Prepare::MaterialSources(p) => crate::acquisition::prepare_sources(c, root, &p)?,
                Prepare::MaterialAttach(p) => crate::acquisition::prepare_attach(c, root, &p)?,
                Prepare::SubjectRules(p) => review::prepare_subject_rules(c, root, &p)?,
                Prepare::Close(p) => preview::prepare_close(c, root, &p)?,
                Prepare::Review(p) => review::prepare_review(c, root, &p)?,
                Prepare::Regrade(p) => review::prepare_regrade(c, root, &p)?,
                Prepare::Schedule(p) => review::prepare_schedule(c, root, &p)?,
                Prepare::Note(p) => views::prepare_note_update(c, root, &p)?,
                Prepare::ConceptScan(p) => return views::prepare_concepts_scan(root, &p.dir),
            };
            Ok(serde_json::to_value(p)?)
        })
    }
    #[tool(
        description = "materials-v1 离线预检，不下载。单条 source_id+source_type+selection:[完整URL或绝对路径]；或批量 items:[{source_id,source_type,target,subtitle_language?}]（1..50），两模式互斥。limits={max_bytes,max_items} 必填。合法类型 http_html/http_pdf/http_text/local_import/yt_dlp_subtitle；Slides 用 http_pdf，YouTube 用 yt_dlp_subtitle。来源 ID 先 inspect(kind=source,subject=主题,source_uri=URL)，缺失先 prepare(material_sources) 预览确认。错误/恢复先 guide(topic=mcp)，刷新 tools/list 或重连。"
    )]
    async fn preflight(
        &self,
        Parameters(i): Parameters<Preflight>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        self.call(|c, _| {
            if i.limits.max_items == 0
                || i.items
                    .as_ref()
                    .map_or_else(|| i.selection.as_ref().map_or(0, Vec::len), Vec::len)
                    > i.limits.max_items as usize
            {
                return Err(invalid(format!("preflight.limits.max_items: 必须 >= 实际条数且 >=1；单条 selection 恰好1项，多项使用 items（1..50）；{}", crate::acquisition::RECOVERY)));
            }
            crate::acquisition::preflight(
                c,
                &crate::acquisition::Plan {
                    items: i.items.clone(),
                    source_id: i.source_id.clone().unwrap_or_default(),
                    source_type: i.source_type.clone().unwrap_or_default(),
                    selection: i.selection.clone().unwrap_or_default(),
                    max_bytes: i.limits.max_bytes,
                    timeout_seconds: i.timeout_seconds.unwrap_or(30),
                    subtitle_language: i.subtitle_language.clone(),
                },
                crate::acquisition::Policy::default(),
            )
        })
    }

    #[tool(description = "仅 ai_relay 完整预览确认；拒绝 cli_local，提交后投递笔记及重建派生视图")]
    async fn confirm(
        &self,
        Parameters(i): Parameters<Confirm>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        self.call(|c, root| {
            if i.confirmation_source != ConfirmationSource::AiRelay {
                return Err(invalid("MCP forbids cli_local; ai_relay required"));
            }
            let receipt = preview::confirm_preview(
                c,
                root,
                &i.preview_id,
                &i.rendered_digest,
                &i.operation_key,
                i.confirmation_source,
            )?;
            let mut v = serde_json::to_value(receipt)?;
            let ids = affected_ids(c, root, &i.preview_id)?;
            v["affected_concepts"] = named_concepts(c, Some(&ids))?;
            Ok(v)
        })
    }
    #[tool(description = "有界资料采集 start/check/cancel/retry；候选产物需完整预览确认转正")]
    async fn acquisition(
        &self,
        Parameters(i): Parameters<Acquisition>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        self.call(|c, root| {
            crate::acquisition::action(
                c,
                root,
                &json_enum(&i.action),
                i.plan_digest.as_deref(),
                i.job_id.as_deref(),
                crate::acquisition::Policy::default(),
            )
        })
    }
}
type ConceptIds = std::collections::BTreeSet<String>;
fn affected_ids(c: &Connection, root: &Path, id: &str) -> crate::contract::Result<ConceptIds> {
    let (kind, sha): (String, String) = c.query_row(
        "SELECT preview_kind,plan_sha FROM previews WHERE id=?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut ids = ConceptIds::new();
    match kind.as_str() {
        "close" => {
            let p: ClosePlan = serde_json::from_slice(&objects::read(root, &sha)?)?;
            ids.extend(p.concepts.into_iter().map(|v| v.id));
            ids.extend(p.aliases.into_iter().map(|v| v.concept_id));
            ids.extend(p.assessments.into_iter().map(|v| v.concept_id));
        }
        "review" | "regrade" | "schedule" => {
            let plan: review::Plan = serde_json::from_slice(&objects::read(root, &sha)?)?;
            match plan {
                review::Plan::SubjectRules(_) => {}
                review::Plan::Regrade(p) => {
                    let mut st = c.prepare(
                        "SELECT DISTINCT concept_id FROM concept_assessments
                         WHERE attempt_id=?1 AND rev IN (
                           SELECT rev FROM grading_revisions WHERE attempt_id=?1
                           AND recorded_ms <= (SELECT consumed_ms FROM previews WHERE id=?2)
                           ORDER BY rev DESC LIMIT 2
                         )",
                    )?;
                    ids.extend(
                        st.query_map(params![p.attempt_id, id], |r| r.get::<_, String>(0))?
                            .collect::<rusqlite::Result<Vec<_>>>()?,
                    );
                }
                review::Plan::Review(p) => {
                    ids.extend(p.assessments.into_iter().map(|a| a.concept_id))
                }
                review::Plan::Schedule(p) => ids.extend(
                    c.query_row(
                        "SELECT concept_id FROM review_items WHERE id=?",
                        [p.item_id],
                        |r| r.get::<_, Option<String>>(0),
                    )
                    .optional()?
                    .flatten(),
                ),
            }
        }
        _ => {}
    }
    Ok(ids)
}
fn named_concepts(c: &Connection, ids: Option<&ConceptIds>) -> crate::contract::Result<Value> {
    let mut rows = evidence::list(c, "concepts")?;
    let list = rows.as_array_mut().unwrap();
    list.retain(|v| ids.is_none_or(|set| set.contains(v["id"].as_str().unwrap())));
    for row in list {
        row["mastery"] = json!(mastery::for_concept(c, row["id"].as_str().unwrap())?);
    }
    Ok(rows)
}
fn subject_id(c: &Connection, subject: &str) -> crate::contract::Result<String> {
    let mut stmt = c.prepare("SELECT id FROM subjects WHERE id=?1 OR slug=?1 LIMIT 2")?;
    let mut rows = stmt.query([subject])?;
    let id = rows
        .next()?
        .ok_or_else(|| Error::NotFound(subject.into()))?
        .get(0)?;
    if rows.next()?.is_some() {
        return Err(invalid(
            "ambiguous subject identifier：主题 ID 与另一主题的 slug 冲突，请核对后使用无歧义的标识",
        ));
    }
    Ok(id)
}
pub(crate) fn resolve_task(
    c: &Connection,
    task_id: Option<&str>,
    subject: Option<&str>,
    key: Option<&str>,
) -> crate::contract::Result<Option<String>> {
    let help = "use overview(view=tasks, subject=course, filter=title), verify subject_id/local_key/title, then provide full subject+task_key or task_id";
    if subject.is_some() || key.is_some() {
        if task_id.is_some()
            || subject.is_none_or(|s| s.trim().is_empty())
            || key.is_none_or(|s| s.trim().is_empty())
        {
            return Err(invalid(format!(
                "subject+task_key must be paired, non-empty and exclusive with task_id/ref; {help}"
            )));
        }
        let sid = subject_id(c, subject.unwrap()).map_err(|err| match err {
            Error::NotFound(s) => {
                Error::NotFound(format!("subject {s}; verify via overview(view=subjects)"))
            }
            other => other,
        })?;
        let id = c
            .query_row(
                "SELECT id FROM tasks WHERE subject_id=?1 AND local_key=?2",
                rusqlite::params![sid, key.unwrap()],
                |r| r.get(0),
            )
            .optional()?;
        return id.map(Some).ok_or_else(|| {
            invalid(format!(
                "task_key {} not found in subject {}; {help}",
                key.unwrap(),
                sid
            ))
        });
    }
    if let Some(id) = task_id {
        if id.trim().is_empty() {
            return Err(invalid(format!("empty task_id; {help}")));
        }
        return Ok(Some(id.to_owned()));
    }
    Ok(None)
}
fn rows(c: &Connection, sql: &str) -> crate::contract::Result<Value> {
    let mut s = c.prepare(sql)?;
    let names = s.column_names().map(|s| s.to_string()).collect::<Vec<_>>();
    let rows = s
        .query_map([], |r| {
            let mut m = serde_json::Map::new();
            for (i, n) in names.iter().enumerate() {
                let v = match r.get_ref(i)? {
                    rusqlite::types::ValueRef::Null => Value::Null,
                    rusqlite::types::ValueRef::Integer(x) => json!(x),
                    rusqlite::types::ValueRef::Text(x) => json!(String::from_utf8_lossy(x)),
                    _ => Value::Null,
                };
                m.insert(n.clone(), v);
            }
            Ok(Value::Object(m))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(json!(rows))
}
fn find(c: &Connection, table: &str, id: &str) -> crate::contract::Result<Value> {
    evidence::list(c, table)?
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == id)
        .cloned()
        .ok_or_else(|| Error::NotFound(id.into()))
}
pub(crate) fn term_matcher(query: &str) -> impl Fn(&str) -> bool {
    let words = query
        .split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>();
    move |text| {
        let text = text.to_lowercase();
        words.iter().all(|w| text.contains(w))
    }
}
pub(crate) fn search(c: &Connection, root: &Path, q: &str) -> crate::contract::Result<Value> {
    guard(c)?;
    let notes = views::notes_index::search(root, c, q)?;
    let matches = term_matcher(q);
    let concepts = evidence::list(c, "concepts")?;
    let hits: Vec<_> = concepts
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| matches(&v.to_string()))
        .collect();
    let observations = review::list_observations(c, None)?;
    let observations: Vec<_> = observations
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| matches(&v.to_string()))
        .collect();
    let mut stmt = c.prepare("SELECT rowid,title,body FROM lexical")?;
    let mut rows = stmt.query([])?;
    let mut lexical = Vec::new();
    while let Some(row) = rows.next()? {
        let title: String = row.get(1)?;
        let body: String = row.get(2)?;
        if matches(&format!("{title} {body}")) {
            lexical.push(json!({"rowid":row.get::<_,i64>(0)?,"title":title,"body":body}));
            if lexical.len() == 51 {
                break;
            }
        }
    }
    Ok(
        json!({"notes":notes,"results":hits,"observations":observations,"lexical":lexical,"semantic_status":"disabled: lexical only"}),
    )
}
#[tool_handler(router=self.tool_router)]
impl ServerHandler for Mcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}
pub fn serve(root: PathBuf) -> crate::contract::Result<()> {
    db::connect(&root)?;
    let _ = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .try_init();
    tokio::runtime::Runtime::new()?.block_on(async move {
        Mcp {
            root,
            tool_router: Mcp::tool_router(),
        }
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|e| invalid(e.to_string()))?
        .waiting()
        .await
        .map_err(|e| invalid(e.to_string()))?;
        Ok(())
    })
}

fn object_schema(schema: &mut schemars::Schema) {
    schema.insert("type".into(), json!("object"));
}

fn apply_range(mut v: Value, range: Option<[usize; 2]>) -> crate::contract::Result<Value> {
    if let Some([start, end]) = range {
        let key = if v.get("content").is_some() {
            "content"
        } else {
            "text"
        };
        let text = v[key]
            .as_str()
            .ok_or_else(|| invalid("text range unavailable"))?;
        let chars: Vec<char> = text.chars().collect();
        if start > end || end > chars.len() {
            return Err(invalid("range out of bounds"));
        }
        v[key] = json!(chars[start..end].iter().collect::<String>());
    }
    Ok(v)
}

fn source(c: &Connection, id: &str) -> crate::contract::Result<Value> {
    use rusqlite::OptionalExtension;
    c.query_row("SELECT id,title,source_uri,subject_id FROM materials WHERE id=?1", [id], |r| Ok(json!({"id":r.get::<_,String>(0)?,"title":r.get::<_,String>(1)?,"source_uri":r.get::<_,String>(2)?,"subject_id":r.get::<_,String>(3)?}))).optional()?.ok_or_else(|| Error::NotFound("inspect.source: 来源 ID 不存在；用 subject+source_uri 精确查询，无记录则 prepare(kind=material_sources) 完整预览确认；guide(topic=mcp) 获取当前契约".into()))
}

fn sources(c: &Connection, subject: &str, uri: Option<&str>) -> crate::contract::Result<Value> {
    let mut stmt = c.prepare("SELECT m.id,m.subject_id,m.title,m.source_uri,(SELECT MAX(v.rev) FROM material_versions v WHERE v.material_id=m.id AND v.access='allowed') FROM materials m WHERE m.subject_id=?1 AND (?2 IS NULL OR m.source_uri=?2) ORDER BY m.source_uri,m.id")?;
    Ok(json!(stmt.query_map(params![subject, uri], |r| Ok(json!({"id":r.get::<_,String>(0)?,"subject_id":r.get::<_,String>(1)?,"title":r.get::<_,String>(2)?,"source_uri":r.get::<_,String>(3)?,"latest_allowed_revision":r.get::<_,Option<i64>>(4)?})))?.collect::<std::result::Result<Vec<_>,_>>()?))
}

fn acquisition_contract() -> Value {
    json!({
        "interface_version":crate::acquisition::INTERFACE_VERSION,"task_link_selectors":"subject-task-key-v1",
        "refresh":"采集恢复或参数不兼容时先 guide(topic=\"mcp\") 读取本字段，再刷新 tools/list；必要时重连 MCP。接口版本独立于 policy_version、发布号及 Cargo 版本，不能保证客户端主动清除缓存。",
        "task_workflow":"先 overview(view=tasks,subject=课程,filter=Lecture 3) 或 overview(view=tasks,filter=Demo Lecture 3)，核准 subject_id、id、local_key、title；再 documents(kind=material,action=list,subject=课程,task_key=完整local_key)。prepare(kind=material_attach,payload={candidate_id,subject,task_key}) 或 items 每项同形，完整展示 rendered 后确认；用同一 documents 查询核验。已转正候选可补挂并复用版本，无需重新下载。指定任务失败时修复选择器或询问歧义，严禁改为课程级绕过。客户端字段显示 unknown 也可按 examples 传参。",
        "workflow":"AI 按用户请求主动发现官方公开资料，核对课程/主题/讲次及完整 URL，先 inspect(kind=source,subject=主题ID或slug,source_uri=URL) 精确查重，只补缺。已有 allowed 版本先检查 documents 的任务关联及可读性，避免重复下载；无来源由 AI prepare(material_sources) 完整展示 rendered 并获明确确认，confirm(ai_relay) 后继续，不要求用户找 ID。preflight 离线校验后 acquisition(start/check)，核对作业状态、候选 ID、URL、MIME 和原件 sha；部分失败仅 retry 原作业失败项。从 prepare(material_attach) 完整预览核对 subject_id、任务、original_sha 与可选 text_sha，再明确确认并 confirm(ai_relay)，最后按原任务选择器调用 documents(kind=material,action=list) 与 documents(action=check) 检查关联和完整性，再 documents(action=read) 验证正文可读性。视频链接不是字幕原件；YouTube 只采 WebVTT。collect/暂停 collect 防剧透、权限、网络/路径/预算限制及两次预览确认均不变，不用通用爬虫或重写下载器。",
        "source_types":["http_html","http_pdf","http_text","local_import","yt_dlp_subtitle"],
        "modes":"单条 source_id/source_type/selection:[一个完整URL或实例外绝对路径]；批量 items:[{source_id,source_type,target,subtitle_language?}] 1..50项，省略单条顶层字段。source_id 是已登记记录 ID，selection/target 不是讲次/文件名称。",
        "limits":"limits.max_bytes 必填且 >=1：单条 <=20971520，批量总计 <=268435456，每项 <=20 MiB；limits.max_items 必填且 >=1 且 >=实际条数。timeout_seconds 默认30：单条1..120，批量1..1800，每项仍<=120。",
        "examples":{
            "task_search":{"view":"tasks","subject":"<主题ID或slug>","filter":"Lecture 3"},
            "task_materials":{"kind":"material","action":"list","subject":"<主题ID或slug>","task_key":"<查询返回的完整local_key>"},
            "task_attach":{"kind":"material_attach","payload":{"candidate_id":"<候选ID>","subject":"<主题ID或slug>","task_key":"<查询返回的完整local_key>"}},
            "lookup":{"kind":"source","subject":"<主题ID或slug>","source_uri":"https://example.com/lecture.pdf"},
            "material_sources":{"kind":"material_sources","payload":{"subject_id":"<主题ID>","sources":[{"source_uri":"https://example.com/lecture.pdf","title":"讲义"}]}},
            "single":{"source_id":"<已登记来源ID>","source_type":"http_pdf","selection":["https://example.com/lecture.pdf"],"limits":{"max_bytes":20971520,"max_items":1}},
            "batch":{"items":[{"source_id":"<Slides来源ID>","source_type":"http_pdf","target":"https://docs.google.com/presentation/d/<Slides文档ID>/edit"},{"source_id":"<字幕来源ID>","source_type":"yt_dlp_subtitle","target":"https://www.youtube.com/watch?v=<视频ID>","subtitle_language":"en-US,en"}],"limits":{"max_bytes":41943040,"max_items":2},"timeout_seconds":240},
            "material_attach":{"kind":"material_attach","payload":{"items":[{"candidate_id":"<已验证候选ID>","task_id":"<同主题任务ID>"}]}}
        }
    })
}
