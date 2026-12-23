use crate::contract::*;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MasteryEvent {
    pub seq: i64,
    pub concept_id: String,
    pub study_day: i64,
    pub result: AssessmentResult,
    pub needs_retest: bool,
    pub independence: String,
    pub hints: Option<i64>,
    pub seenness: String,
    pub original_supported: bool,
    pub fingerprint: String,
    pub variation: Option<String>,
    pub review_kind: Option<String>,
    pub review_target: Option<String>,
}
#[derive(Debug, Clone)]
pub struct Policy {
    pub policy_version: i64,
    pub retest_other_days: i64,
    pub retest_pass_days: i64,
    pub retest_passes: i64,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            policy_version: 1,
            retest_other_days: 1,
            retest_pass_days: 7,
            retest_passes: 2,
        }
    }
}
#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct Mastery {
    pub state: MasteryState,
    pub passes: i64,
    pub due_day: Option<i64>,
}
pub fn derive_mastery_state(events: &[MasteryEvent], policy: &Policy) -> Mastery {
    let (mut earned, mut debt, mut helped, mut passes, mut due) = (false, false, false, 0, None);
    let mut used = HashSet::new();
    let mut rows: Vec<_> = events.iter().collect();
    rows.sort_by_key(|e| e.seq);
    for e in rows {
        let fresh = used.insert(e.fingerprint.clone());
        if e.result == AssessmentResult::Unknown {
            continue;
        }
        if e.needs_retest {
            debt = true;
            passes = 0;
            due = Some(e.study_day + policy.retest_other_days);
            continue;
        }
        if e.result != AssessmentResult::Correct {
            continue;
        }
        helped |= e.independence == "assisted" || e.hints.is_some_and(|n| n > 0);
        let clean = e.independence == "unassisted"
            && e.hints == Some(0)
            && e.seenness == "unseen"
            && e.original_supported
            && fresh;
        if !clean || e.review_kind.as_deref() == Some("task_recall") {
            continue;
        }
        if e.review_kind.is_none() && !debt {
            earned = true;
            continue;
        }
        if e.review_kind.as_deref() != Some("concept_retest")
            || e.review_target.as_deref() != Some(&e.concept_id)
            || !e.variation.as_ref().is_some_and(|s| !s.trim().is_empty())
        {
            continue;
        }
        if !debt || due.is_none_or(|d| e.study_day < d) {
            continue;
        }
        passes += 1;
        if passes < policy.retest_passes {
            due = Some(e.study_day + policy.retest_pass_days)
        } else {
            debt = false;
            earned = true;
            due = None;
            passes = 0
        }
    }
    Mastery {
        state: if debt {
            if earned {
                MasteryState::Regressed
            } else {
                MasteryState::NeedsRetest
            }
        } else if earned {
            MasteryState::Mastered
        } else if helped {
            MasteryState::AssistedOnly
        } else {
            MasteryState::Unassessed
        },
        passes,
        due_day: due,
    }
}
pub fn events(c: &Connection, id: &str) -> Result<Vec<MasteryEvent>> {
    let mut s=c.prepare("SELECT seq,concept_id,study_day,result,needs_retest,independence,hints,seenness,original_supported,fingerprint,variation,review_kind,review_target FROM effective_assessments WHERE concept_id=?1 ORDER BY seq")?;
    let rows = s.query_map([id], |r| {
        Ok(MasteryEvent {
            seq: r.get(0)?,
            concept_id: r.get(1)?,
            study_day: r.get(2)?,
            result: serde_json::from_value(serde_json::Value::String(r.get(3)?)).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    3,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?,
            needs_retest: r.get(4)?,
            independence: r.get(5)?,
            hints: r.get(6)?,
            seenness: r.get(7)?,
            original_supported: r.get(8)?,
            fingerprint: r.get(9)?,
            variation: r.get(10)?,
            review_kind: r.get(11)?,
            review_target: r.get(12)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}
pub fn for_concept(c: &Connection, id: &str) -> Result<Mastery> {
    Ok(derive_mastery_state(&events(c, id)?, &Policy::default()))
}
pub fn all(c: &Connection) -> Result<Vec<(String, Mastery)>> {
    let mut s = c.prepare("SELECT id FROM concepts ORDER BY id")?;
    let ids = s
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    ids.into_iter()
        .map(|id| Ok((id.clone(), for_concept(c, &id)?)))
        .collect()
}
