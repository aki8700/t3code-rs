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
use std::process::ExitCode;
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
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests;
