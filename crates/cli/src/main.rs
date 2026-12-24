mod args;
mod client;
mod config;
mod demo;
mod display;
mod doctor;
mod error;
mod export;
mod local;
mod platform;

use args::{Cli, Command};
use config::{legacy_source, read_config};
use display::{
    format_diff_output, format_limits_table, format_merge_result, format_monitor_table,
    format_threads_table, merge_has_conflict,
};
use error::CliResult;
use export::write_private_file;
use local::{gc_orphan_worktrees, local_config, local_store, print_stats};
use platform::{print_plist, print_tunnel};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};
use t3_core::Store;
use t3_store::SqliteStore;

fn main() -> ExitCode {
    let cli = <Cli as clap::Parser>::parse();
    let mut builder = match &cli.command {
        Command::Serve(_)
        | Command::Demo {
            no_serve: false, ..
        } => tokio::runtime::Builder::new_multi_thread(),
        _ => tokio::runtime::Builder::new_current_thread(),
    };
    let result = builder
        .enable_all()
        .build()
        .map_err(error::CliError::from)
        .and_then(|runtime| runtime.block_on(run(cli)));
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("t3d: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> CliResult<ExitCode> {
    match cli.command {
        Command::Serve(args) => {
            tracing_subscriber::fmt()
                .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
                .with_writer(std::io::stderr)
                .init();
            t3_server::serve(args.into_config()?).await?;
        }
        Command::Mcp {
            url,
            token,
            thread_id,
        } => client::run_stdio_bridge(&url, &token, thread_id).await?,
        Command::Status { url } => {
            let health = client::health(&url).await?;
            println!("{}", serde_json::to_string_pretty(&health)?);
            if health["ok"] != Value::Bool(true) {
                return Ok(ExitCode::FAILURE);
            }
        }
        Command::Threads {
            url,
            token,
            archived,
            limit,
            json,
        } => {
            let threads = client::list_threads(&url, token.as_deref(), archived, limit).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&threads)?);
            } else {
                print!("{}", format_threads_table(&threads));
            }
        }
        Command::Send {
            thread_id,
            prompt,
            url,
            token,
            behavior,
            json,
        } => {
            let result = client::send_message(
                &url,
                token.as_deref(),
                thread_id,
                &prompt,
                behavior.as_deref(),
            )
            .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                let run_id = result["run_id"].as_str().unwrap_or("-");
                println!("Run {run_id} queued on thread {thread_id}");
            }
        }
        Command::Interrupt {
            thread_id,
            url,
            token,
        } => {
            client::interrupt_thread(&url, token.as_deref(), thread_id).await?;
            println!("Interrupted thread {thread_id}");
        }
        Command::Limits {
            url,
            token,
            refresh,
            json,
        } => {
            let limits = client::usage_limits(&url, token.as_deref(), refresh).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&limits)?);
            } else {
                print!("{}", format_limits_table(&limits));
            }
        }
        Command::Diff {
            thread_id,
            url,
            token,
            no_ignore_whitespace,
            patch,
            json,
        } => {
            let diff =
                client::get_thread_diff(&url, token.as_deref(), thread_id, !no_ignore_whitespace)
                    .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&diff)?);
            } else {
                print!("{}", format_diff_output(&diff, patch));
            }
        }
        Command::Merge {
            parent_id,
            child_id,
            url,
            token,
            message,
            no_cleanup,
            json,
        } => {
            let result = client::merge_child_worktree(
                &url,
                token.as_deref(),
                parent_id,
                child_id,
                message.as_deref(),
                !no_cleanup,
            )
            .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                print!("{}", format_merge_result(&result));
            }
            if merge_has_conflict(&result) {
                return Ok(ExitCode::FAILURE);
            }
        }
        Command::Monitor { url, token, json } => {
            let snapshot = client::get_monitor(&url, token.as_deref()).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snapshot)?);
            } else {
                print!("{}", format_monitor_table(&snapshot));
            }
        }
        Command::Export {
            thread_id,
            url,
            token,
            limit,
            output,
            json,
        } => {
            let rendered = if json {
                let detail =
                    client::get_thread_detail(&url, token.as_deref(), thread_id, limit).await?;
                format!("{}\n", serde_json::to_string_pretty(&detail)?)
            } else {
                client::export_thread_markdown(&url, token.as_deref(), thread_id).await?
            };
            if let Some(path) = output {
                write_private_file(&path, rendered.as_bytes())?;
                println!("Exported thread {thread_id} to {}", path.display());
            } else {
                print!("{rendered}");
            }
        }
        Command::Stats { data_dir } => {
            let cfg = local_config(data_dir);
            let store = local_store(Some(cfg.data_dir.clone()))?;
            let (models, db) =
                tokio::try_join!(t3_server::orchestration_stats(&cfg), store.db_stats())?;
            print_stats(&models, &db);
        }
        Command::Gc { apply, data_dir } => {
            let cfg = local_config(data_dir);
            let store = SqliteStore::open_for_gc(&cfg.db_path(), cfg.storage.clone(), apply)?;
            let report = store.gc_storage(&cfg.attachments_dir(), apply).await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            gc_orphan_worktrees(&store, &cfg.worktrees_dir(), apply).await;
        }
        Command::ImportProjects { from, data_dir } => {
            let cfg = local_config(data_dir);
            let from = legacy_source(from, &cfg.db_path())?;
            let count = local_store(Some(cfg.data_dir))?
                .import_projects_from_t3_sqlite(&from)
                .await?;
            println!("Imported {count} project(s).");
        }
        Command::ImportHistory { from, data_dir } => {
            let cfg = local_config(data_dir);
            let from = legacy_source(from, &cfg.db_path())?;
            let report = local_store(Some(cfg.data_dir))?
                .import_history_from_t3_sqlite(&from)
                .await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Command::AuditPrivacy { config } => {
            let report = t3_server::audit_privacy(&read_config(config.as_deref())?);
            println!("{}", serde_json::to_string_pretty(&report)?);
            if !report.passed {
                return Ok(ExitCode::FAILURE);
            }
        }
        Command::CfTunnel { hostname, port } => print_tunnel(&hostname, port)?,
        Command::LaunchdPlist { port, config } => print_plist(port, config)?,
        Command::Doctor {
            config,
            data_dir,
            json,
        } => return doctor::run_doctor(config.as_deref(), data_dir, json).await,
        Command::Demo {
            host,
            port,
            keep_dir,
            no_serve,
        } => return demo::run_demo(host, port, keep_dir, no_serve).await,
        Command::Acp {
            provider,
            config,
            task,
            instructions,
        } => {
            tracing_subscriber::fmt()
                .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
                .with_writer(std::io::stderr)
                .init();
            let provider = match provider.as_str() {
                "gemini-web" => t3_core::ProviderId::GeminiWeb,
                _ => t3_core::ProviderId::GeminiApp,
            };
            t3_server::acp::serve(
                read_config(config.as_deref())?,
                provider,
                task,
                instructions,
            )
            .await?;
        }
        Command::Gemini {
            prepare_pool,
            prompt,
            prompt_file,
            model,
            effort,
            conversation,
            cua_bin,
            config,
            json,
            task,
            folder,
            mcp_github,
            no_auto_approve,
        } => {
            run_gemini(GeminiCliArgs {
                prepare_pool,
                prompt,
                prompt_file,
                model,
                effort,
                conversation,
                cua_bin,
                config_path: config,
                json,
                task,
                folder,
                mcp_github,
                no_auto_approve,
            })
            .await?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

struct GeminiCliArgs {
    prepare_pool: Option<u8>,
    prompt: Option<String>,
    prompt_file: Option<PathBuf>,
    model: String,
    effort: Option<String>,
    conversation: Option<String>,
    cua_bin: Option<PathBuf>,
    config_path: Option<PathBuf>,
    json: bool,
    task: bool,
    folder: Option<PathBuf>,
    mcp_github: bool,
    no_auto_approve: bool,
}

async fn run_gemini(args: GeminiCliArgs) -> CliResult<()> {
    let bin = match args.cua_bin {
        Some(path) => path,
        None => read_config(args.config_path.as_deref())?
            .resolved_cua_bin()
            .ok_or_else(|| {
                error::CliError::Config(
                    "SwiftCUA `cua` binary was not found; pass --cua-bin or configure cua_bin"
                        .into(),
                )
            })?,
    };
    if !bin.is_file() {
        return Err(error::CliError::Config(format!(
            "SwiftCUA `cua` binary does not exist at {}",
            bin.display()
        )));
    }
    if let Some(count) = args.prepare_pool {
        t3_server::gemini_app::prepare_pool(&bin, count, &args.model, args.effort.as_deref())
            .await?;
        return Ok(());
    }
    let prompt_text = resolve_gemini_prompt(args.prompt, args.prompt_file.as_deref())?;
    let resp = t3_server::gemini_app::ask_direct(t3_server::gemini_app::GeminiCliRequest {
        cua_bin: &bin,
        prompt: &prompt_text,
        model: Some(&args.model),
        effort: args.effort.as_deref(),
        conversation: args.conversation.as_deref(),
        task: args.task || args.folder.is_some() || args.mcp_github,
        folder: args.folder.as_deref(),
        mcp_github: args.mcp_github,
        auto_approve: !args.no_auto_approve,
    })
    .await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        println!("{}", resp.answer);
    }
    Ok(())
}

fn resolve_gemini_prompt(prompt: Option<String>, prompt_file: Option<&Path>) -> CliResult<String> {
    use std::io::Read;
    let text = match (prompt, prompt_file) {
        (Some(_), Some(_)) => {
            return Err(error::CliError::Config(
                "pass either a positional prompt or --prompt-file, not both".into(),
            ));
        }
        (None, None) => {
            return Err(error::CliError::Config(
                "missing prompt; pass a positional prompt or --prompt-file".into(),
            ));
        }
        (Some(text), None) => text,
        (None, Some(path)) if path == Path::new("-") => {
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf)?;
            buf
        }
        (None, Some(path)) => std::fs::read_to_string(path)?,
    };
    if text.trim().is_empty() {
        return Err(error::CliError::Config("prompt cannot be empty".into()));
    }
    Ok(text)
}

#[cfg(test)]
mod tests;
