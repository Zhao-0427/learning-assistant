use serde::{Deserialize, Serialize};
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not_found: {0}")]
    NotFound(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("invariant_violation: {0}")]
    InvariantViolation(String),
    #[error("preview_expired")]
    PreviewExpired,
    #[error("preview_consumed")]
    PreviewConsumed,
    #[error("base_hash_mismatch")]
    BaseHashMismatch,
    #[error("digest_mismatch")]
    DigestMismatch,
    #[error("idempotency_conflict")]
    IdempotencyConflict,
    #[error("invalid_input: {0}")]
    InvalidInput(String),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}
pub type Result<T> = std::result::Result<T, Error>;
macro_rules! enums { ($name:ident {$($v:ident),*}) => {#[derive(Debug,Clone,Copy,Serialize,Deserialize,PartialEq,Eq,schemars::JsonSchema)] #[serde(rename_all="snake_case")] pub enum $name {$($v),*}} }
enums!(TaskProgress {
    Pending,
    Active,
    Partial,
    Done
});
enums!(Independence {
    Unknown,
    Unassisted,
    Assisted
});
enums!(Seenness {
    Unknown,
    Unseen,
    Seen
});
enums!(ObservationKind {
    Baseline,
    Confusion,
    Overload,
    Milestone
});
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RegradeStatus {
    #[serde(alias = "active")]
    Graded,
    Disputed,
    Voided,
}
enums!(SubjectKind {
    Course,
    Book,
    ProblemSet,
    Topic
});
enums!(ErrorCause {
    Slip,
    Procedural,
    Conceptual,
    Transfer,
    RecallGap,
    Prerequisite
});
enums!(MasteryState {
    Unassessed,
    AssistedOnly,
    NeedsRetest,
    Regressed,
    Mastered
});
enums!(ConfirmationSource { AiRelay, CliLocal });
enums!(AssessmentResult {
    Correct,
    Partial,
    Incorrect,
    Unable,
    Unknown
});
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Subject {
    #[serde(default = "crate::db::id")]
    pub id: String,
    pub kind: SubjectKind,
    pub title: String,
    pub slug: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Task {
    #[serde(default = "crate::db::id")]
    pub id: String,
    pub subject_id: String,
    pub local_key: String,
    pub title: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Activity {
    #[serde(default = "crate::db::id")]
    pub id: String,
    pub task_id: String,
    pub kind: String,
    pub phase: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(try_from = "ConceptInput")]
pub struct Concept {
    #[serde(serialize_with = "crate::contract::serialize_optional_id")]
    pub id: String,
    pub canonical: String,
    pub note_path: Option<String>,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConceptInput {
    #[serde(default)]
    pub id: Option<String>,
    pub canonical: String,
    pub note_path: Option<String>,
}
impl TryFrom<ConceptInput> for Concept {
    type Error = String;
    fn try_from(v: ConceptInput) -> std::result::Result<Self, String> {
        if let Some(id) = &v.id {
            validate_id(id).map_err(|e| e.to_string())?;
        }
        Ok(Self {
            id: v.id.unwrap_or_default(),
            canonical: v.canonical,
            note_path: v.note_path,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConceptAlias {
    pub concept_id: String,
    pub display: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(try_from = "QuestionInput")]
pub struct Question {
    #[serde(serialize_with = "crate::contract::serialize_optional_id")]
    pub id: String,
    pub prompt: String,
    pub rubric: String,
    pub variation: Option<String>,
    /// 仅 concept_retest/task_recall 绑定复习项 ID 时填写；普通 study 活动必须省略或为 null
    pub item_id: Option<String>,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionInput {
    #[serde(default)]
    pub id: Option<String>,
    pub prompt: String,
    pub rubric: String,
    pub variation: Option<String>,
    /// 仅 concept_retest/task_recall 绑定复习项 ID 时填写；普通 study 活动必须省略或为 null
    pub item_id: Option<String>,
}
impl TryFrom<QuestionInput> for Question {
    type Error = String;
    fn try_from(v: QuestionInput) -> std::result::Result<Self, String> {
        if let Some(id) = &v.id {
            validate_id(id).map_err(|e| e.to_string())?;
        }
        Ok(Self {
            id: v.id.unwrap_or_default(),
            prompt: v.prompt,
            rubric: v.rubric,
            variation: v.variation,
            item_id: v.item_id,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(try_from = "AttemptInput")]
pub struct Attempt {
    #[serde(serialize_with = "crate::contract::serialize_optional_id")]
    pub id: String,
    pub activity_id: String,
    pub question: Question,
    pub initial_text: String,
    pub independence: Independence,
    pub seenness: Seenness,
    pub hints: Option<i64>,
    pub help_detail: Option<String>,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttemptInput {
    #[serde(default)]
    pub id: Option<String>,
    pub activity_id: String,
    pub question: Question,
    pub initial_text: String,
    pub independence: Independence,
    pub seenness: Seenness,
    pub hints: Option<i64>,
    pub help_detail: Option<String>,
}
impl TryFrom<AttemptInput> for Attempt {
    type Error = String;
    fn try_from(v: AttemptInput) -> std::result::Result<Self, String> {
        if let Some(id) = &v.id {
            validate_id(id).map_err(|e| e.to_string())?;
        }
        Ok(Self {
            id: v.id.unwrap_or_default(),
            activity_id: v.activity_id,
            question: v.question,
            initial_text: v.initial_text,
            independence: v.independence,
            seenness: v.seenness,
            hints: v.hints,
            help_detail: v.help_detail,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AnswerEvent {
    pub attempt_id: String,
    pub kind: String,
    pub body: String,
    pub basis: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConceptAssessment {
    pub attempt_id: String,
    pub concept_id: String,
    pub result: AssessmentResult,
    pub cause: Option<ErrorCause>,
    pub needs_retest: bool,
    pub rationale: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClosePlan {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_progress: Option<TaskProgress>,
    pub activity_id: String,
    #[serde(default)]
    pub concepts: Vec<Concept>,
    #[serde(default)]
    pub aliases: Vec<ConceptAlias>,
    #[serde(default)]
    pub assessments: Vec<ConceptAssessment>,
}
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Preview {
    pub preview_id: String,
    pub rendered: String,
    pub rendered_digest: String,
    pub base_hash: String,
    pub expires_ms: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OperationReceipt {
    #[serde(default)]
    pub warnings: Vec<String>,
    pub operation_key: String,
    pub preview_id: String,
    pub fact_seq: i64,
    pub confirmation_source: ConfirmationSource,
}
pub fn json_enum<T: Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

pub fn validate_assessment(a: &ConceptAssessment) -> Result<()> {
    match a.result {
        AssessmentResult::Correct | AssessmentResult::Unknown => {
            if a.cause.is_some() || a.needs_retest {
                return Err(Error::InvalidInput(
                    "correct/unknown 要求 cause 为空且 needs_retest=false".into(),
                ));
            }
        }
        _ if a.cause.is_none() => {
            return Err(Error::InvalidInput(
                "partial/incorrect/unable 必须提供 cause".into(),
            ));
        }
        _ => {}
    }
    if let Some(cause) = a.cause {
        let default = !matches!(cause, ErrorCause::Slip);
        if default != a.needs_retest && a.rationale.trim().is_empty() {
            return Err(Error::InvalidInput(
                "policy override requires rationale".into(),
            ));
        }
    }
    Ok(())
}

pub fn validate_id(id: &str) -> Result<()> {
    if id.trim().is_empty() || id.chars().any(char::is_control) {
        return Err(Error::InvalidInput("invalid identifier".into()));
    }
    Ok(())
}

// 缺省 ID 在规范请求中保持 None，不能在反序列化阶段生成随机值。
pub fn serialize_optional_id<S: serde::Serializer>(
    id: &str,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    if id.is_empty() {
        serializer.serialize_none()
    } else {
        serializer.serialize_some(id)
    }
}
