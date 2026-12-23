mod legacy;
use crate::{contract::*, db, evidence, mastery, preview, review};
use clap::{Args, Parser, Subcommand};
use std::{io::Read, path::PathBuf};
#[derive(Parser)]
#[command(version)]
pub struct Cli {
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Qmd {
    Configure(Input),
    Doctor,
    Refresh,
}
#[derive(Subcommand)]
enum Internal {
    ModelHost,
}
#[derive(Subcommand)]
enum Command {
    Backup {
        #[command(subcommand)]
        action: Backup,
    },
    Qmd {
        #[command(subcommand)]
        action: Qmd,
    },
    Search {
        #[arg(long)]
        query: String,
        #[arg(long)]
        semantic: bool,
    },
    #[command(hide = true)]
    Internal {
        #[command(subcommand)]
        action: Internal,
    },
    Docs {
        #[command(subcommand)]
        action: Docs,
    },
    Mcp,
    Concepts {
        #[command(subcommand)]
        action: Concepts,
    },
    Views {
        #[command(subcommand)]
        action: Views,
    },
    Notes {
        #[command(subcommand)]
        action: Notes,
    },
    Init {
        #[arg(long)]
        timezone: String,
    },
    Subject {
        #[command(subcommand)]
        action: Entity,
    },
    Task {
        #[command(subcommand)]
        action: Entity,
    },
    Activity {
        #[command(subcommand)]
        action: Entity,
    },
    Concept {
        #[command(subcommand)]
        action: Entity,
    },
    Record {
        #[command(subcommand)]
        action: Record,
    },
    Prepare {
        #[command(subcommand)]
        action: Prepare,
    },
    Confirm {
        #[arg(long)]
        preview_id: String,
        #[arg(long)]
        digest: String,
        #[arg(long)]
        operation_key: String,
        #[arg(long)]
        source: Option<String>,
    },
    Doctor,
    Repair,
    Review {
        #[command(subcommand)]
        action: Review,
    },
    Status,
    Show {
        #[command(subcommand)]
        action: Show,
    },
}
#[derive(Subcommand)]
enum Backup {
    Tick {
        #[arg(long)]
        local: bool,
        #[arg(long)]
        if_changed: bool,
    },
    Verify {
        #[arg(long, alias = "source")]
        from: Option<PathBuf>,
    },
    Audit {
        #[arg(long, alias = "source")]
        from: Option<PathBuf>,
    },
    Export {
        #[arg(long)]
        dest: PathBuf,
    },
    Restore {
        #[arg(long)]
        from: PathBuf,
        #[arg(long)]
        to: PathBuf,
        #[arg(long)]
        upgrade: bool,
    },
}
#[derive(Subcommand)]
enum Docs {
    /// 只读展开播放列表，不写入资料库
    ExpandPlaylist {
        #[arg(long)]
        url: String,
        #[arg(long, default_value_t = 100)]
        max_items: usize,
        #[arg(long, default_value_t = 60)]
        timeout_seconds: u64,
    },
    List,
    Check,
    Import(Input),
    ExportLegacyManifest {
        #[arg(long)]
        legacy_materials_dir: PathBuf,
        #[arg(long)]
        subject_id: String,
        #[arg(long)]
        task: Vec<String>,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    Read {
        id: String,
        #[arg(long, default_value = "text")]
        mode: String,
        #[arg(long, default_value_t = 1)]
        page: u16,
        #[arg(long)]
        page_end: Option<u16>,
    },
}
#[derive(Subcommand)]
enum Concepts {
    Scan {
        #[arg(long, default_value = "knowledge")]
        dir: String,
    },
}
#[derive(Subcommand)]
enum Views {
    Rebuild,
}
#[derive(Subcommand)]
enum Notes {
    List {
        #[arg(long, default_value = "knowledge")]
        dir: String,
    },
    Read {
        rel_path: String,
    },
}
#[derive(Subcommand)]
enum Review {
    List {
        #[arg(long)]
        as_of_day: Option<i64>,
        #[arg(long)]
        subject: Option<String>,
    },
}
#[derive(Subcommand)]
enum Entity {
    Create(Input),
    List,
    Show { id: String },
}
#[derive(Subcommand)]
enum Record {
    Attach(Input),
    First(Input),
    Event(Input),
    Propose(Input),
    Observe(Input),
}
#[derive(Subcommand)]
enum Prepare {
    SubjectRules {
        #[arg(long)]
        input_json: Option<PathBuf>,
    },
    MaterialSources(Input),
    MaterialAttach(Input),
    Note(Input),
    Close(Input),
    Review(Input),
    Regrade(Input),
    Schedule(Input),
}
#[derive(Subcommand)]
enum Show {
    Preview { id: String },
    Operation { key: String },
    Concept { id: String },
}
#[derive(Args)]
struct Input {
    #[arg(long)]
    operation_key: Option<String>,
    #[arg(long)]
    input_json: Option<PathBuf>,
}
fn input<T: serde::de::DeserializeOwned>(i: Input) -> Result<T> {
    let bytes = if let Some(p) = i.input_json {
        std::fs::read(p)?
    } else {
        let mut b = Vec::new();
        std::io::stdin().read_to_end(&mut b)?;
        b
    };
    Ok(serde_json::from_slice(&bytes)?)
}
pub fn run() -> Result<()> {
    run_cli(Cli::parse())
}
pub fn run_cli(cli: Cli) -> Result<()> {
    let root = cli
        .root
        .ok_or_else(|| Error::InvalidInput("--root is required".into()))?;
    if matches!(cli.command, Command::Mcp) {
        return crate::mcp::serve(root);
    }
    if let Command::Docs {
        action:
            Docs::ExportLegacyManifest {
                legacy_materials_dir,
                subject_id,
                task,
                out,
            },
    } = &cli.command
    {
        return legacy::export(
            &root,
            legacy_materials_dir,
            subject_id,
            task,
            out.as_deref(),
        );
    }
    let value = if let Command::Backup { action } = cli.command {
        match action {
            Backup::Tick { local, if_changed } => {
                crate::backup::backup_tick(&root, local, if_changed)?
            }
            Backup::Verify { from } => crate::backup::backup_verify(
                &root,
                from.as_deref()
                    .filter(|p| *p != std::path::Path::new("local")),
                false,
            )?,
            Backup::Audit { from } => crate::backup::backup_verify(
                &root,
                from.as_deref()
                    .filter(|p| *p != std::path::Path::new("local")),
                true,
            )?,
            Backup::Export { dest } => crate::backup::backup_export(&root, &dest)?,
            Backup::Restore { from, to, upgrade } => {
                crate::backup::backup_restore_with_options(&from, &to, upgrade)?
            }
        }
    } else if let Command::Init { timezone } = cli.command {
        db::init_instance(&root, &timezone)?;
        serde_json::json!({"initialized":true})
    } else {
        if matches!(cli.command, Command::Repair) {
            let value = review::repair(&root)?;
            println!("{}", serde_json::to_string_pretty(&value)?);
            return Ok(());
        }
        let _lifecycle = crate::windows::shared(&root)?;
        let mut c = db::connect(&root)?;
        match cli.command {
            Command::Search { query, semantic } => crate::qmd::search(&root, &c, &query, semantic)?,
            Command::Qmd { action } => match action {
                Qmd::Configure(i) => crate::qmd::configure(&root, input(i)?)?,
                Qmd::Doctor => crate::qmd::doctor(&root, &c)?,
                Qmd::Refresh => crate::qmd::refresh(&root, &c)?,
            },
            Command::Internal {
                action: Internal::ModelHost,
            } => return crate::qmd::model_host(&root, &c),
            Command::Docs { action } => match action {
                Docs::ExpandPlaylist {
                    url,
                    max_items,
                    timeout_seconds,
                } => crate::acquisition::expand_playlist(
                    &url,
                    max_items,
                    timeout_seconds,
                    Default::default(),
                )?,
                Docs::ExportLegacyManifest { .. } => unreachable!(),
                Docs::List => crate::documents::list(&c)?,
                Docs::Import(i) => {
                    let p: crate::acquisition::Plan = input(i)?;
                    crate::acquisition::import(&mut c, &root, &p)?
                }
                Docs::Check => crate::documents::check(&c, &root)?,
                Docs::Read {
                    id,
                    mode,
                    page,
                    page_end,
                } => crate::documents::read(
                    &c,
                    &root,
                    "material",
                    &id,
                    &mode,
                    None,
                    page,
                    page_end.unwrap_or(page),
                    1600,
                )?,
            },
            Command::Concepts {
                action: Concepts::Scan { dir },
            } => crate::views::prepare_concepts_scan(&root, &dir)?,
            Command::Views {
                action: Views::Rebuild,
            } => crate::views::rebuild_views(&root)?,
            Command::Notes {
                action: Notes::List { dir },
            } => crate::views::list_notes(&root, &dir)?,
            Command::Notes {
                action: Notes::Read { rel_path },
            } => crate::views::read_note(&root, &rel_path)?,
            Command::Prepare {
                action: Prepare::Note(i),
            } => serde_json::to_value(crate::views::prepare_note_update(
                &mut c,
                &root,
                &input(i)?,
            )?)?,
            Command::Init { .. } | Command::Mcp => unreachable!(),
            Command::Subject { action } => match action {
                Entity::Create(i) => {
                    let v: Subject = input(i)?;
                    evidence::create_subject(&mut c, &root, &v)?;
                    serde_json::to_value(v)?
                }
                Entity::List => evidence::list(&c, "subjects")?,
                Entity::Show { id } => find(&c, "subjects", &id)?,
            },
            Command::Task { action } => match action {
                Entity::Create(i) => {
                    let v: Task = input(i)?;
                    evidence::create_task(&mut c, &v)?;
                    serde_json::to_value(v)?
                }
                Entity::List => evidence::list(&c, "tasks")?,
                Entity::Show { id } => find(&c, "tasks", &id)?,
            },
            Command::Activity { action } => match action {
                Entity::Create(i) => {
                    let v: Activity = input(i)?;
                    evidence::create_activity(&mut c, &v)?;
                    serde_json::to_value(v)?
                }
                Entity::List => evidence::list(&c, "activities")?,
                Entity::Show { id } => find(&c, "activities", &id)?,
            },
            Command::Concept { action } => match action {
                Entity::Create(i) => {
                    let mut v: Concept = input(i)?;
                    if v.id.is_empty() {
                        v.id = db::id();
                    }
                    evidence::create_concept(&mut c, &v)?;
                    serde_json::to_value(v)?
                }
                Entity::List => evidence::list(&c, "concepts")?,
                Entity::Show { id } => {
                    crate::mcp::guard(&c)?;
                    evidence::show_concept(&c, &id)?
                }
            },
            Command::Record { action } => match action {
                Record::Attach(i) => {
                    let key = i.operation_key.clone();
                    crate::documents::attach_submission_file(
                        &mut c,
                        &root,
                        &input(i)?,
                        key.as_deref(),
                    )?
                }
                Record::Observe(i) => {
                    let key = i.operation_key.clone();
                    review::record_observation_with_key(&mut c, &input(i)?, key.as_deref())?
                }
                Record::First(i) => {
                    let key = i.operation_key.clone();
                    evidence::record_first_answer_with_key(&mut c, &input(i)?, key.as_deref())?
                }
                Record::Event(i) => {
                    let key = i.operation_key.clone();
                    evidence::record_answer_event_with_key(&mut c, &input(i)?, key.as_deref())?
                }
                Record::Propose(i) => {
                    let key = i.operation_key.clone();
                    evidence::stage_proposal_with_key(&mut c, &root, &input(i)?, key.as_deref())?
                }
            },
            Command::Prepare {
                action: Prepare::MaterialSources(i),
            } => serde_json::to_value(crate::acquisition::prepare_sources(
                &mut c,
                &root,
                &input(i)?,
            )?)?,
            Command::Prepare {
                action: Prepare::MaterialAttach(i),
            } => serde_json::to_value(crate::acquisition::prepare_attach(
                &mut c,
                &root,
                &input(i)?,
            )?)?,
            Command::Prepare {
                action: Prepare::SubjectRules { input_json },
            } => serde_json::to_value(review::prepare_subject_rules(
                &mut c,
                &root,
                &input(Input {
                    operation_key: None,
                    input_json,
                })?,
            )?)?,
            Command::Prepare {
                action: Prepare::Close(i),
            } => serde_json::to_value(preview::prepare_close(&mut c, &root, &input(i)?)?)?,
            Command::Prepare {
                action: Prepare::Review(i),
            } => serde_json::to_value(review::prepare_review(&mut c, &root, &input(i)?)?)?,
            Command::Prepare {
                action: Prepare::Regrade(i),
            } => serde_json::to_value(review::prepare_regrade(&mut c, &root, &input(i)?)?)?,
            Command::Prepare {
                action: Prepare::Schedule(i),
            } => serde_json::to_value(review::prepare_schedule(&mut c, &root, &input(i)?)?)?,
            Command::Doctor => review::doctor(&root)?,
            Command::Repair | Command::Backup { .. } => unreachable!(),
            Command::Review {
                action: Review::List { as_of_day, subject },
            } => review::list_review_queue(
                &c,
                subject.as_deref(),
                as_of_day.unwrap_or(db::study_day(&c)?),
            )?,
            Command::Show {
                action: Show::Preview { id },
            } => {
                crate::mcp::guard(&c)?;
                review::show_preview(&c, &root, &id)?
            }
            Command::Show {
                action: Show::Operation { key },
            } => review::show_operation(&c, &root, &key)?,
            Command::Confirm {
                preview_id,
                digest,
                operation_key,
                source,
            } => {
                let source: ConfirmationSource =
                    serde_json::from_value(serde_json::Value::String(source.ok_or_else(
                        || Error::InvalidInput("explicit --source required".into()),
                    )?))?;
                if source == ConfirmationSource::CliLocal {
                    use std::io::IsTerminal;
                    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
                        return Err(Error::InvalidInput("cli_local requires interactive stdin and stdout; use --source ai_relay".into()));
                    }
                    let shown = review::show_preview(&c, &root, &preview_id)?;
                    confirm_text(
                        &mut std::io::stdin().lock(),
                        &mut std::io::stdout().lock(),
                        shown["rendered"].as_str().unwrap_or(""),
                    )?;
                }
                serde_json::to_value(preview::confirm_preview(
                    &mut c,
                    &root,
                    &preview_id,
                    &digest,
                    &operation_key,
                    source,
                )?)?
            }
            Command::Status => {
                let _snapshot = db::ReadSnapshot::new(&c)?;
                let concepts = mastery::all(&c)?;
                serde_json::json!({"spoiler_redacted":crate::mcp::collecting(&c)?,"observations":if crate::mcp::collecting(&c)? {serde_json::json!([])}else{review::list_observations(&c,None)?},"concepts":concepts,"pending_retests":review::list_review_queue(&c,None,db::study_day(&c)?)?["concept_retest"],"review_queue":review::list_review_queue(&c,None,db::study_day(&c)?)?})
            }
            Command::Show {
                action: Show::Concept { id },
            } => {
                crate::mcp::guard(&c)?;
                evidence::show_concept(&c, &id)?
            }
        }
    };
    if cli.json {
        println!("{}", serde_json::to_string(&value)?)
    } else {
        println!("{}", serde_json::to_string_pretty(&value)?)
    }
    Ok(())
}
fn find(c: &rusqlite::Connection, table: &str, id: &str) -> Result<serde_json::Value> {
    evidence::list(c, table)?
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == id)
        .cloned()
        .ok_or_else(|| Error::NotFound(id.into()))
}

fn confirm_text(
    input: &mut impl std::io::BufRead,
    output: &mut impl std::io::Write,
    rendered: &str,
) -> Result<()> {
    writeln!(output, "{rendered}\n输入 YES 或 确认：")?;
    output.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    if !matches!(answer.trim(), "YES" | "确认") {
        return Err(Error::InvalidInput("confirmation declined".into()));
    }
    Ok(())
}
#[cfg(test)]
mod confirmation_tests {
    #[test]
    fn injected_confirmation() {
        for word in ["YES\n", "确认\n", "NO\n", ""] {
            let mut output = Vec::new();
            assert_eq!(
                super::confirm_text(&mut word.as_bytes(), &mut output, "完整正文").is_ok(),
                matches!(word, "YES\n" | "确认\n")
            );
            assert!(String::from_utf8(output).unwrap().contains("完整正文"));
        }
    }
}
