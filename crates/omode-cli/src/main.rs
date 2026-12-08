use std::collections::HashSet;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use omode_cli::hub::{DEFAULT_HUB_URL, HubClient};
use omode_cli::migrate::{MigrateMode, run_migrate};
use omode_cli::public_check::{load_extra_denylist, scan_directory};
use omode_cli::sync::{SyncMode, resolve_repo_root, run_sync};
use omode_common::{
    CrossViewResponse, HandoffRequest, HandoffResponse, HubStatusResponse, TodoEvidence,
    TodoProgressRequest, TodoStepPatch, TrackingOverview, UpsertAgentRequest,
};

#[derive(Parser)]
#[command(name = "omode-core", about = "o-mode SSOT sync, hub CLI, Herdr state migration, and public safety scanner")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Unidirectional static policy projection to Herdr, Paseo, Loom, and Orca
    Sync(SyncArgs),
    /// Idempotent read-only Herdr .state/*.json migration and verification
    Migrate(MigrateArgs),
    /// Interact with the o-mode Docker HTTP/JSON Hub
    Hub(HubArgs),
    /// Scan repository for secrets, personal paths, private IPs, and forbidden files
    CheckPublic(CheckPublicArgs),
}

#[derive(Args)]
struct SyncArgs {
    /// Preview changes without modifying targets (default)
    #[arg(long, conflicts_with_all = ["apply", "check"])]
    dry_run: bool,
    /// Apply policy projection to all targets with automatic backups
    #[arg(long, conflicts_with_all = ["dry_run", "check"])]
    apply: bool,
    /// Exit non-zero if any target has drift
    #[arg(long, conflicts_with_all = ["dry_run", "apply"])]
    check: bool,
    /// Path to local config (default: ~/.o-mode/local.json)
    #[arg(long)]
    config: Option<String>,
    /// Comma-separated subset of adapters (herdr,paseo,loom,orca)
    #[arg(long, value_delimiter = ',')]
    only: Option<Vec<String>>,
    /// Path to o-mode-core repository root
    #[arg(long)]
    repo_root: Option<PathBuf>,
    /// Output report as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct MigrateArgs {
    /// Inspect Herdr .state without writing to hub (default)
    #[arg(long, conflicts_with_all = ["apply", "verify"])]
    dry_run: bool,
    /// Idempotently import Herdr .state/*.json into the hub
    #[arg(long, conflicts_with_all = ["dry_run", "verify"])]
    apply: bool,
    /// Compare source Herdr .state against hub /export/herdr-state
    #[arg(long, conflicts_with_all = ["dry_run", "apply"])]
    verify: bool,
    /// Explicit Herdr .state directory
    #[arg(long, env = "OMODE_HERDR_STATE_DIR")]
    state_dir: Option<String>,
    /// Path to local config (default: ~/.o-mode/local.json)
    #[arg(long)]
    config: Option<String>,
    /// Hub base URL
    #[arg(long, env = "OMODE_HUB_URL", default_value = DEFAULT_HUB_URL)]
    hub: String,
    /// Optional Bearer token
    #[arg(long, env = "OMODE_HUB_TOKEN")]
    token: Option<String>,
    /// Output report as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct HubArgs {
    /// Hub base URL
    #[arg(long, env = "OMODE_HUB_URL", default_value = DEFAULT_HUB_URL, global = true)]
    hub: String,
    /// Optional Bearer token
    #[arg(long, env = "OMODE_HUB_TOKEN", global = true)]
    token: Option<String>,
    #[command(subcommand)]
    cmd: HubCmd,
}

#[derive(Subcommand)]
enum HubCmd {
    /// Query /api/v1/health
    Health,
    /// Query compact /api/v1/status summary
    Status {
        /// Output JSON instead of summary text
        #[arg(long)]
        json: bool,
    },
    /// Query unified /api/v1/cross-view across runtimes
    CrossView {
        /// Filter to a single runtime (herdr|paseo|loom|orca)
        #[arg(long)]
        runtime: Option<String>,
        /// Filter agents by status (e.g. active, idle)
        #[arg(long)]
        status: Option<String>,
        /// Filter agents by project
        #[arg(long)]
        project: Option<String>,
        /// Output JSON instead of summary text
        #[arg(long)]
        json: bool,
    },
    /// Query /api/v1/tracking 3-bucket agent work tracking and liveness alerts
    Tracking {
        /// Include closed issues as well as open issues
        #[arg(long)]
        all: bool,
        /// Heartbeat staleness threshold in seconds (default: 300)
        #[arg(long)]
        stale_sec: Option<i64>,
        /// Output JSON instead of summary text
        #[arg(long)]
        json: bool,
    },
    /// Hand off work between runtime agent URIs via /api/v1/handoff
    Handoff {
        /// Source agent URI (herdr://, paseo://, loom://, orca://)
        #[arg(long)]
        from: String,
        /// Target agent URI (herdr://, paseo://, loom://, orca://)
        #[arg(long)]
        to: String,
        /// Optional issue ID (e.g. 96 or #96)
        #[arg(long)]
        issue: Option<String>,
        /// Optional todo number to reassign to --to
        #[arg(long)]
        todo: Option<i64>,
        /// Optional handoff note
        #[arg(long)]
        note: Option<String>,
        /// Output JSON instead of summary text
        #[arg(long)]
        json: bool,
    },
    /// Manage issues
    Issues {
        #[command(subcommand)]
        action: IssuesCmd,
    },
    /// Manage todos on an issue
    Todos {
        #[command(subcommand)]
        action: TodosCmd,
    },
    /// Manage user questions
    Questions {
        #[command(subcommand)]
        action: QuestionsCmd,
    },
    /// Query docs
    Docs {
        #[command(subcommand)]
        action: DocsCmd,
    },
    /// Manage runtime agent URIs
    Agents {
        #[command(subcommand)]
        action: AgentsCmd,
    },
}

#[derive(Subcommand)]
enum IssuesCmd {
    List {
        #[arg(long)]
        status: Option<String>,
    },
    Get {
        id: String,
    },
    Create {
        title: String,
        #[arg(long)]
        by: Option<String>,
    },
    Close {
        id: String,
    },
    Reopen {
        id: String,
    },
}

#[derive(Args)]
struct TodoProgressArgs {
    issue_id: String,
    todo_id: String,
    #[arg(long)]
    phase: Option<String>,
    #[arg(long)]
    note: Option<String>,
    #[arg(long = "step")]
    steps: Vec<String>,
    #[arg(long = "step-done")]
    steps_done: Vec<String>,
    #[arg(long)]
    summary: Option<String>,
    #[arg(long)]
    branch: Option<String>,
    #[arg(long)]
    commit: Option<String>,
    #[arg(long)]
    tests: Option<String>,
    #[arg(long)]
    files_changed: Option<i64>,
    #[arg(long)]
    url: Option<String>,
    #[arg(long)]
    liveness: Option<String>,
    #[arg(long)]
    state: Option<String>,
}

#[derive(Subcommand)]
enum TodosCmd {
    Add {
        issue_id: String,
        text: String,
        #[arg(long)]
        agent: Option<String>,
    },
    Start {
        issue_id: String,
        todo_id: String,
    },
    Progress(Box<TodoProgressArgs>),
    Done {
        issue_id: String,
        todo_id: String,
        #[arg(long)]
        summary: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        commit: Option<String>,
        #[arg(long)]
        tests: Option<String>,
        #[arg(long)]
        url: Option<String>,
    },
    Delete {
        issue_id: String,
        todo_id: String,
    },
}

#[derive(Subcommand)]
enum QuestionsCmd {
    List {
        #[arg(long)]
        status: Option<String>,
    },
    Create {
        text: String,
        #[arg(long)]
        from: Option<String>,
        #[arg(long = "opt")]
        opts: Vec<String>,
        #[arg(long)]
        rec: Option<i64>,
    },
    Answer {
        id: String,
        text: String,
        #[arg(long)]
        choice: Option<i64>,
    },
}

#[derive(Subcommand)]
enum DocsCmd {
    List,
    Get { id: String },
}

#[derive(Subcommand)]
enum AgentsCmd {
    List {
        #[arg(long)]
        runtime: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        project: Option<String>,
    },
    Register {
        uri: String,
        #[arg(long)]
        role: Option<String>,
        #[arg(long)]
        program: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        address: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        #[arg(long)]
        parent: Option<String>,
        #[arg(long)]
        project: Option<String>,
    },
    Get {
        uri: String,
    },
    Delete {
        uri: String,
    },
}

#[derive(Args)]
struct CheckPublicArgs {
    /// Directory to scan (default: repo root)
    #[arg(long)]
    root: Option<PathBuf>,
    /// Optional extra denylist file
    #[arg(long)]
    denylist: Option<PathBuf>,
    /// Output JSON report
    #[arg(long)]
    json: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("[omode-core:error] {err:#}");
            ExitCode::from(2)
        }
    }
}

async fn run() -> Result<ExitCode> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Sync(args) => {
            let mode = if args.apply {
                SyncMode::Apply
            } else if args.check {
                SyncMode::Check
            } else {
                SyncMode::DryRun
            };
            let root = resolve_repo_root(args.repo_root.as_deref());
            let only: Option<HashSet<String>> = args.only.map(|v| {
                v.into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            });
            let report = run_sync(&root, args.config.as_deref(), mode, only.as_ref()).await?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                let mode_str = match report.mode {
                    SyncMode::DryRun => "dry-run",
                    SyncMode::Apply => "apply",
                    SyncMode::Check => "check",
                };
                println!(
                    "[omode-core sync:{mode_str}] config={} total={} drift={}",
                    report.config_path, report.total, report.changed_count
                );
                if let Some(ref b) = report.backup_root {
                    println!("[omode-core sync:backup] {b}");
                }
                for r in &report.results {
                    let tag = if r.applied {
                        "APPLIED"
                    } else if r.changed {
                        "DRIFT  "
                    } else {
                        "OK     "
                    };
                    println!("  {tag} [{}] {} -> {}", r.adapter, r.label, r.target);
                }
            }
            Ok(if report.ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }
        Commands::Migrate(args) => {
            let mode = if args.apply {
                MigrateMode::Apply
            } else if args.verify {
                MigrateMode::Verify
            } else {
                MigrateMode::DryRun
            };
            let report = run_migrate(
                mode,
                args.state_dir.as_deref(),
                args.config.as_deref(),
                &args.hub,
                args.token.as_deref(),
            )
            .await?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                let mode_str = match report.mode {
                    MigrateMode::DryRun => "dry-run",
                    MigrateMode::Apply => "apply",
                    MigrateMode::Verify => "verify",
                };
                println!(
                    "[omode-core migrate:{mode_str}] ok={} counts={}",
                    report.ok,
                    serde_json::to_string(&report.source_counts)?
                );
                if let Some(ref imp) = report.imported {
                    println!("  imported={}", serde_json::to_string(imp)?);
                }
                if let Some(ref hc) = report.hub_counts {
                    println!("  hubCounts={}", serde_json::to_string(hc)?);
                }
                for d in report.diffs.iter().take(20) {
                    eprintln!("  DIFF: {d}");
                }
            }
            Ok(if report.ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }
        Commands::Hub(args) => {
            let client = HubClient::new(&args.hub, args.token.as_deref())?;
            match args.cmd {
                HubCmd::Status { json } => {
                    let s = client.status().await?;
                    if json {
                        println!("{}", serde_json::to_string_pretty(&s)?);
                    } else {
                        print_hub_status(&s);
                    }
                    Ok(ExitCode::SUCCESS)
                }
                HubCmd::CrossView {
                    runtime,
                    status,
                    project,
                    json,
                } => {
                    let view = client
                        .cross_view(runtime.as_deref(), status.as_deref(), project.as_deref())
                        .await?;
                    if json {
                        println!("{}", serde_json::to_string_pretty(&view)?);
                    } else {
                        print_cross_view(&view);
                    }
                    Ok(ExitCode::SUCCESS)
                }
                HubCmd::Tracking {
                    all,
                    stale_sec,
                    json,
                } => {
                    let status = if all { Some("all") } else { Some("open") };
                    let overview = client.tracking(status, stale_sec).await?;
                    if json {
                        println!("{}", serde_json::to_string_pretty(&overview)?);
                    } else {
                        print_tracking(&overview);
                    }
                    Ok(ExitCode::SUCCESS)
                }
                HubCmd::Handoff {
                    from,
                    to,
                    issue,
                    todo,
                    note,
                    json,
                } => {
                    let issue_id = match issue {
                        Some(raw) => {
                            let parsed = raw
                                .trim()
                                .trim_start_matches('#')
                                .parse::<i64>()
                                .with_context(|| format!("Invalid --issue id: {raw}"))?;
                            Some(parsed)
                        }
                        None => None,
                    };
                    let req = HandoffRequest {
                        from_uri: from,
                        to_uri: to,
                        issue_id,
                        todo_id: todo,
                        note,
                    };
                    let res = client.handoff(&req).await?;
                    if json {
                        println!("{}", serde_json::to_string_pretty(&res)?);
                    } else {
                        print_handoff(&res);
                    }
                    Ok(ExitCode::SUCCESS)
                }
                other => {
                    let out = match other {
                        HubCmd::Health => client.health().await?,
                        HubCmd::Issues { action } => match action {
                            IssuesCmd::List { status } => {
                                client.list_issues(status.as_deref()).await?
                            }
                            IssuesCmd::Get { id } => client.get_issue(&id).await?,
                            IssuesCmd::Create { title, by } => {
                                client.create_issue(&title, by.as_deref()).await?
                            }
                            IssuesCmd::Close { id } => {
                                client.update_issue_status(&id, "closed").await?
                            }
                            IssuesCmd::Reopen { id } => {
                                client.update_issue_status(&id, "open").await?
                            }
                        },
                        HubCmd::Todos { action } => match action {
                            TodosCmd::Add {
                                issue_id,
                                text,
                                agent,
                            } => client.add_todo(&issue_id, &text, agent.as_deref()).await?,
                            TodosCmd::Start { issue_id, todo_id } => {
                                client.update_todo_state(&issue_id, &todo_id, "doing").await?
                            }
                            TodosCmd::Progress(args) => {
                                let TodoProgressArgs {
                                    issue_id,
                                    todo_id,
                                    phase,
                                    note,
                                    steps,
                                    steps_done,
                                    summary,
                                    branch,
                                    commit,
                                    tests,
                                    files_changed,
                                    url,
                                    liveness,
                                    state,
                                } = *args;
                                let mut step_patches: Vec<TodoStepPatch> = Vec::new();
                                for text in steps {
                                    step_patches.push(TodoStepPatch {
                                        id: None,
                                        text: Some(text),
                                        done: Some(false),
                                        at: None,
                                    });
                                }
                                for text in steps_done {
                                    step_patches.push(TodoStepPatch {
                                        id: None,
                                        text: Some(text),
                                        done: Some(true),
                                        at: None,
                                    });
                                }
                                let ev = TodoEvidence {
                                    branch,
                                    commit,
                                    tests,
                                    files_changed,
                                    url,
                                    ..Default::default()
                                };
                                let req = TodoProgressRequest {
                                    state,
                                    phase,
                                    progress_note: note,
                                    steps: (!step_patches.is_empty()).then_some(step_patches),
                                    replace_steps: None,
                                    summary,
                                    evidence: (!ev.is_empty()).then_some(ev),
                                    last_heartbeat: None,
                                    liveness,
                                    source: None,
                                };
                                serde_json::to_value(
                                    client.todo_progress(&issue_id, &todo_id, &req).await?,
                                )?
                            }
                            TodosCmd::Done {
                                issue_id,
                                todo_id,
                                summary,
                                branch,
                                commit,
                                tests,
                                url,
                            } => {
                                let ev = TodoEvidence {
                                    branch,
                                    commit,
                                    tests,
                                    url,
                                    ..Default::default()
                                };
                                if summary.is_some() || !ev.is_empty() {
                                    let req = TodoProgressRequest {
                                        state: Some("done".to_string()),
                                        summary,
                                        evidence: (!ev.is_empty()).then_some(ev),
                                        liveness: Some("completed".to_string()),
                                        ..Default::default()
                                    };
                                    serde_json::to_value(
                                        client.todo_progress(&issue_id, &todo_id, &req).await?,
                                    )?
                                } else {
                                    client.update_todo_state(&issue_id, &todo_id, "done").await?
                                }
                            }
                            TodosCmd::Delete { issue_id, todo_id } => {
                                client.delete_todo(&issue_id, &todo_id).await?
                            }
                        },
                        HubCmd::Questions { action } => match action {
                            QuestionsCmd::List { status } => {
                                client.list_questions(status.as_deref()).await?
                            }
                            QuestionsCmd::Create {
                                text,
                                from,
                                opts,
                                rec,
                            } => {
                                client
                                    .create_question(&text, from.as_deref(), opts, rec)
                                    .await?
                            }
                            QuestionsCmd::Answer { id, text, choice } => {
                                client.answer_question(&id, &text, choice).await?
                            }
                        },
                        HubCmd::Docs { action } => match action {
                            DocsCmd::List => client.list_docs().await?,
                            DocsCmd::Get { id } => client.get_doc(&id).await?,
                        },
                        HubCmd::Agents { action } => match action {
                            AgentsCmd::List {
                                runtime,
                                status,
                                project,
                            } => {
                                client
                                    .list_agents(
                                        runtime.as_deref(),
                                        status.as_deref(),
                                        project.as_deref(),
                                    )
                                    .await?
                            }
                            AgentsCmd::Register {
                                uri,
                                role,
                                program,
                                status,
                                address,
                                model,
                                effort,
                                parent,
                                project,
                            } => {
                                let req = UpsertAgentRequest {
                                    uri,
                                    runtime: None,
                                    address,
                                    role,
                                    program,
                                    model,
                                    effort,
                                    status: Some(status.unwrap_or_else(|| "active".into())),
                                    parent_uri: parent,
                                    project,
                                    meta: None,
                                    seen_at: None,
                                };
                                serde_json::to_value(client.register_agent(&req).await?)?
                            }
                            AgentsCmd::Get { uri } => {
                                serde_json::to_value(client.resolve_agent(&uri).await?)?
                            }
                            AgentsCmd::Delete { uri } => client.delete_agent(&uri).await?,
                        },
                        HubCmd::Status { .. }
                        | HubCmd::CrossView { .. }
                        | HubCmd::Tracking { .. }
                        | HubCmd::Handoff { .. } => unreachable!(),
                    };
                    println!("{}", serde_json::to_string_pretty(&out)?);
                    Ok(ExitCode::SUCCESS)
                }
            }
        }
        Commands::CheckPublic(args) => {
            let root = resolve_repo_root(args.root.as_deref());
            let extra = load_extra_denylist(args.denylist.as_deref());
            let report = scan_directory(&root, &extra);
            if args.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else if !report.findings.is_empty() {
                eprintln!(
                    "[check-public] FAILED: {} finding(s) across {} file(s)",
                    report.findings.len(),
                    report.scanned_files
                );
                for f in &report.findings {
                    eprintln!("  - {}:{} [{}] {}", f.file, f.line, f.rule, f.r#match);
                }
            } else {
                println!(
                    "[check-public] OK: 0 findings across {} file(s) (extra rules: {})",
                    report.scanned_files, report.extra_rules
                );
            }
            Ok(if report.findings.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }
    }
}

fn print_hub_status(s: &HubStatusResponse) {
    println!(
        "[omode-hub status] ok={} db={} journal={} schema={} auth={}",
        s.ok,
        s.db,
        s.journal_mode,
        s.schema_version,
        if s.auth_required { "bearer" } else { "loopback" }
    );
    println!(
        "  open: issues={} todos={} questions={} docs={}",
        s.open.issues, s.open.todos, s.open.questions, s.open.docs
    );
    println!(
        "  totals: issues={} todos={} questions={} docs={} agents={} events={}",
        s.counts.issues,
        s.counts.todos,
        s.counts.questions,
        s.counts.docs,
        s.counts.runtime_agents,
        s.counts.events
    );
    let rt_summary = s
        .runtimes
        .iter()
        .map(|(rt, st)| format!("{rt}={}/{}", st.active, st.total))
        .collect::<Vec<_>>()
        .join(" ");
    println!("  runtimes (active/total): {rt_summary}");
}

fn print_cross_view(view: &CrossViewResponse) {
    let scope = view.runtime.as_deref().unwrap_or("all");
    println!(
        "[omode-hub cross-view] runtime={scope} open_issues={} open_questions={} recent_docs={} recent_events={}",
        view.open_issues.len(),
        view.open_questions.len(),
        view.recent_docs.len(),
        view.recent_events.len()
    );
    for (rt, agents) in &view.agents_by_runtime {
        println!("  runtime[{rt}] ({}):", agents.len());
        for a in agents {
            let role = a.role.as_deref().unwrap_or("-");
            let status = a.status.as_deref().unwrap_or("-");
            let prog = a.program.as_deref().unwrap_or("-");
            println!("    - {} ({role} · {prog} · {status})", a.uri);
        }
    }
    if !view.open_issues.is_empty() {
        println!("  open_issues:");
        for item in &view.open_issues {
            let uris = if item.agent_uris.is_empty() {
                "-".to_string()
            } else {
                item.agent_uris.join(", ")
            };
            println!(
                "    - #{} {} (todos={}, agents=[{uris}])",
                item.issue.id,
                item.issue.title,
                item.issue.todos.len()
            );
        }
    }
    if !view.open_questions.is_empty() {
        println!("  open_questions:");
        for q in &view.open_questions {
            let from = q.from.as_deref().unwrap_or("-");
            println!("    - Q{} ({from}): {}", q.id, q.text);
        }
    }
}

fn print_handoff(res: &HandoffResponse) {
    let tag = if res.cross_runtime {
        "cross-runtime"
    } else {
        "same-runtime"
    };
    println!(
        "[omode-hub handoff] event=#{} {tag}: {} -> {}",
        res.event_id, res.from.uri, res.to.uri
    );
    if let Some(ref td) = res.todo {
        println!(
            "  reassigned: #{}/{} -> {}",
            td.issue,
            td.todo.n,
            td.todo.agent.as_deref().unwrap_or("-")
        );
    } else if let Some(iid) = res.issue_id {
        println!("  issue: #{iid}");
    }
    if let Some(ref note) = res.note {
        println!("  note: {note}");
    }
}

fn print_tracking(overview: &TrackingOverview) {
    let s = &overview.summary;
    println!(
        "[omode-hub tracking] status={} stale_sec={} issues={} (open={}) working={} remaining={} done={} ask={}",
        overview.status_filter,
        overview.stale_sec,
        s.issues_total,
        s.open_issues,
        s.working_count,
        s.remaining_count,
        s.done_count,
        s.ask_count
    );
    println!(
        "  alerts: errored={} stalled={} unreported_idle={} untracked_agents={}",
        s.errored_count, s.stalled_count, s.unreported_idle_count, s.untracked_agents_count
    );
    for iss in &overview.issues {
        println!(
            "  #{} [{}] {} (working={}, remaining={}, done={}, ask={})",
            iss.id,
            iss.status,
            iss.title,
            iss.working_count,
            iss.remaining_count,
            iss.done_count,
            iss.ask_count
        );
        for td in &iss.working {
            let ag = td.agent.as_deref().unwrap_or("-");
            let liv = td.liveness.map(|l| l.as_str()).unwrap_or("-");
            let phase = td.phase.as_deref().unwrap_or("-");
            let steps_info = td
                .steps
                .as_ref()
                .map(|st| {
                    let done_n = st.iter().filter(|x| x.done).count();
                    format!(" steps={done_n}/{}", st.len())
                })
                .unwrap_or_default();
            let note = td
                .progress_note
                .as_deref()
                .map(|n| format!(" note=\"{n}\""))
                .unwrap_or_default();
            println!(
                "    [WORKING #{}/{}] {} (agent={ag} state={} liveness={liv} phase={phase}{steps_info}{note})",
                iss.id, td.n, td.text, td.state
            );
        }
        for td in &iss.remaining {
            let ag = td.agent.as_deref().unwrap_or("-");
            println!(
                "    [REMAIN  #{}/{}] {} (agent={ag} state={})",
                iss.id, td.n, td.text, td.state
            );
        }
        for td in &iss.done {
            let summary = td
                .summary
                .as_deref()
                .map(|m| format!(" summary=\"{m}\""))
                .unwrap_or_default();
            let commit = td
                .evidence
                .as_ref()
                .and_then(|e| e.commit.as_deref())
                .map(|c| format!(" commit={c}"))
                .unwrap_or_default();
            println!(
                "    [DONE    #{}/{}] {}{summary}{commit}",
                iss.id, td.n, td.text
            );
        }
    }
    if !overview.errored_todos.is_empty() {
        println!("  errored_todos:");
        for a in &overview.errored_todos {
            println!(
                "    - #{}/{} ({}) {}",
                a.issue_id,
                a.todo_n,
                a.agent.as_deref().unwrap_or("-"),
                a.reason
            );
        }
    }
    if !overview.stalled_todos.is_empty() {
        println!("  stalled_todos:");
        for a in &overview.stalled_todos {
            println!(
                "    - #{}/{} ({}) {}",
                a.issue_id,
                a.todo_n,
                a.agent.as_deref().unwrap_or("-"),
                a.reason
            );
        }
    }
    if !overview.unreported_idle_todos.is_empty() {
        println!("  unreported_idle_todos:");
        for a in &overview.unreported_idle_todos {
            println!(
                "    - #{}/{} ({}) {}",
                a.issue_id,
                a.todo_n,
                a.agent.as_deref().unwrap_or("-"),
                a.reason
            );
        }
    }
    if !overview.untracked_agents.is_empty() {
        println!("  untracked_agents:");
        for ag in &overview.untracked_agents {
            println!(
                "    - {} (role={} status={})",
                ag.uri,
                ag.role.as_deref().unwrap_or("-"),
                ag.status.as_deref().unwrap_or("-")
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_stage3_hub_subcommands() {
        let cli = Cli::try_parse_from(["omode-core", "hub", "status", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Hub(HubArgs { cmd: HubCmd::Status { json: true }, .. })
        ));

        let cli = Cli::try_parse_from([
            "omode-core", "hub", "cross-view",
            "--runtime", "paseo",
            "--status", "active",
            "--project", "o-mode-core",
            "--json",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Commands::Hub(HubArgs {
                cmd: HubCmd::CrossView {
                    runtime: Some(ref rt),
                    status: Some(ref st),
                    project: Some(ref proj),
                    json: true,
                },
                ..
            }) if rt == "paseo" && st == "active" && proj == "o-mode-core"
        ));

        let cli = Cli::try_parse_from([
            "omode-core", "hub", "agents", "list",
            "--runtime", "PASEO",
            "--status", "active",
            "--project", "o-mode-core",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Commands::Hub(HubArgs {
                cmd: HubCmd::Agents {
                    action: AgentsCmd::List {
                        runtime: Some(ref rt),
                        status: Some(ref st),
                        project: Some(ref proj),
                    }
                },
                ..
            }) if rt == "PASEO" && st == "active" && proj == "o-mode-core"
        ));

        let cli = Cli::try_parse_from([
            "omode-core", "hub", "agents", "register", "paseo://wsl/a1",
            "--address", "wsl/a1",
            "--role", "worker-mid",
            "--program", "codex",
            "--model", "gpt-5",
            "--effort", "high",
            "--parent", "herdr://wsl/t12",
            "--project", "o-mode-core",
            "--status", "active",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Commands::Hub(HubArgs {
                cmd: HubCmd::Agents {
                    action: AgentsCmd::Register {
                        ref uri,
                        address: Some(ref addr),
                        model: Some(ref m),
                        effort: Some(ref e),
                        parent: Some(ref p),
                        project: Some(ref proj),
                        ..
                    }
                },
                ..
            }) if uri == "paseo://wsl/a1"
                && addr == "wsl/a1"
                && m == "gpt-5"
                && e == "high"
                && p == "herdr://wsl/t12"
                && proj == "o-mode-core"
        ));

        let cli = Cli::try_parse_from(["omode-core", "hub", "agents", "get", "orca://ws/wt-1"])
            .unwrap();
        assert!(matches!(
            cli.command,
            Commands::Hub(HubArgs {
                cmd: HubCmd::Agents { action: AgentsCmd::Get { ref uri } },
                ..
            }) if uri == "orca://ws/wt-1"
        ));

        let cli = Cli::try_parse_from([
            "omode-core", "hub", "handoff",
            "--from", "herdr://wsl/t12",
            "--to", "loom://n1",
            "--issue", "#96",
            "--todo", "6",
            "--note", "Stage 3 handoff",
            "--json",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Commands::Hub(HubArgs {
                cmd: HubCmd::Handoff {
                    ref from,
                    ref to,
                    issue: Some(ref issue),
                    todo: Some(6),
                    note: Some(ref note),
                    json: true,
                },
                ..
            }) if from == "herdr://wsl/t12"
                && to == "loom://n1"
                && issue == "#96"
                && note == "Stage 3 handoff"
        ));
    }

    #[test]
    fn cli_parses_tracking_and_todo_progress_subcommands() {
        let cli = Cli::try_parse_from([
            "omode-core",
            "hub",
            "tracking",
            "--all",
            "--stale-sec",
            "120",
            "--json",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Commands::Hub(HubArgs {
                cmd: HubCmd::Tracking {
                    all: true,
                    stale_sec: Some(120),
                    json: true,
                },
                ..
            })
        ));

        let cli = Cli::try_parse_from([
            "omode-core",
            "hub",
            "todos",
            "progress",
            "111",
            "1",
            "--phase",
            "testing",
            "--note",
            "Running integration tests",
            "--step",
            "Schema migration",
            "--step-done",
            "s1",
            "--summary",
            "All checks passed",
            "--commit",
            "abc1234",
            "--tests",
            "41/41 PASS",
            "--liveness",
            "active",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Commands::Hub(HubArgs {
                cmd: HubCmd::Todos {
                    action: TodosCmd::Progress(ref args)
                },
                ..
            }) if args.issue_id == "111"
                && args.todo_id == "1"
                && args.phase.as_deref() == Some("testing")
                && args.note.as_deref() == Some("Running integration tests")
                && args.steps == vec!["Schema migration".to_string()]
                && args.steps_done == vec!["s1".to_string()]
                && args.summary.as_deref() == Some("All checks passed")
                && args.commit.as_deref() == Some("abc1234")
                && args.tests.as_deref() == Some("41/41 PASS")
                && args.liveness.as_deref() == Some("active")
        ));

        let cli = Cli::try_parse_from([
            "omode-core",
            "hub",
            "todos",
            "done",
            "111",
            "1",
            "--summary",
            "Shipped tracking",
            "--commit",
            "deadbeef",
            "--tests",
            "20/20 PASS",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Commands::Hub(HubArgs {
                cmd: HubCmd::Todos {
                    action: TodosCmd::Done {
                        ref issue_id,
                        ref todo_id,
                        summary: Some(ref summary),
                        commit: Some(ref commit),
                        tests: Some(ref tests),
                        ..
                    }
                },
                ..
            }) if issue_id == "111"
                && todo_id == "1"
                && summary == "Shipped tracking"
                && commit == "deadbeef"
                && tests == "20/20 PASS"
        ));
    }
}
