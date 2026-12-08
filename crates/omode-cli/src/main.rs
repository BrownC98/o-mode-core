use std::collections::HashSet;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use omode_cli::hub::{DEFAULT_HUB_URL, HubClient};
use omode_cli::migrate::{MigrateMode, run_migrate};
use omode_cli::public_check::{load_extra_denylist, scan_directory};
use omode_cli::sync::{SyncMode, resolve_repo_root, run_sync};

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
    Done {
        issue_id: String,
        todo_id: String,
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
    },
    Register {
        uri: String,
        #[arg(long)]
        role: Option<String>,
        #[arg(long)]
        program: Option<String>,
        #[arg(long)]
        status: Option<String>,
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
            let out = match args.cmd {
                HubCmd::Health => client.health().await?,
                HubCmd::Issues { action } => match action {
                    IssuesCmd::List { status } => client.list_issues(status.as_deref()).await?,
                    IssuesCmd::Get { id } => client.get_issue(&id).await?,
                    IssuesCmd::Create { title, by } => {
                        client.create_issue(&title, by.as_deref()).await?
                    }
                    IssuesCmd::Close { id } => client.update_issue_status(&id, "closed").await?,
                    IssuesCmd::Reopen { id } => client.update_issue_status(&id, "open").await?,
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
                    TodosCmd::Done { issue_id, todo_id } => {
                        client.update_todo_state(&issue_id, &todo_id, "done").await?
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
                    AgentsCmd::List { runtime, status } => {
                        client
                            .list_agents(runtime.as_deref(), status.as_deref())
                            .await?
                    }
                    AgentsCmd::Register {
                        uri,
                        role,
                        program,
                        status,
                    } => {
                        client
                            .register_agent(
                                &uri,
                                role.as_deref(),
                                program.as_deref(),
                                status.as_deref(),
                            )
                            .await?
                    }
                    AgentsCmd::Delete { uri } => client.delete_agent(&uri).await?,
                },
            };
            println!("{}", serde_json::to_string_pretty(&out)?);
            Ok(ExitCode::SUCCESS)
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
