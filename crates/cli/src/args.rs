use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;
use uuid::Uuid;

pub(super) const DEFAULT_URL: &str = "http://127.0.0.1:3774";

#[derive(Parser)]
#[command(
    version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("T3_BUILD_REVISION"), ")"),
    about = "Run and manage a local t3code-rs server"
)]
pub(super) struct Cli {
    #[command(subcommand)]
    pub(super) command: Command,
}

#[derive(Subcommand)]
pub(super) enum Command {
    /// Start the HTTP, WebSocket, and MCP server.
    Serve(ServeArgs),
    /// Forward newline-delimited MCP JSON-RPC between stdio and the server.
    Mcp {
        #[arg(long, env = "T3_SERVER_URL", default_value = DEFAULT_URL)]
        url: String,
        #[arg(long, env = "T3_MCP_TOKEN", hide_env_values = true)]
        token: String,
        #[arg(long, env = "T3_THREAD_ID")]
        thread_id: Option<Uuid>,
    },
    /// Query the server's health endpoint.
    Status {
        #[arg(long, default_value = DEFAULT_URL)]
        url: String,
    },
    /// List threads from a running server.
    Threads {
        #[arg(long, default_value = "http://127.0.0.1:3774")]
        url: String,
        #[arg(long, env = "T3_BEARER_TOKEN", hide_env_values = true)]
        token: Option<String>,
        #[arg(long)]
        archived: bool,
        #[arg(long, default_value_t = 30)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Send a prompt message to a thread.
    Send {
        thread_id: Uuid,
        prompt: String,
        #[arg(long, default_value = "http://127.0.0.1:3774")]
        url: String,
        #[arg(long, env = "T3_BEARER_TOKEN", hide_env_values = true)]
        token: Option<String>,
        #[arg(long)]
        behavior: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Interrupt an active run on a thread.
    Interrupt {
        thread_id: Uuid,
        #[arg(long, default_value = "http://127.0.0.1:3774")]
        url: String,
        #[arg(long, env = "T3_BEARER_TOKEN", hide_env_values = true)]
        token: Option<String>,
    },
    /// Query provider usage limits from a running server.
    Limits {
        #[arg(long, default_value = "http://127.0.0.1:3774")]
        url: String,
        #[arg(long, env = "T3_BEARER_TOKEN", hide_env_values = true)]
        token: Option<String>,
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        json: bool,
    },
    /// Show changed files and optional unified patches for a thread workspace.
    Diff {
        thread_id: Uuid,
        #[arg(long, default_value = DEFAULT_URL)]
        url: String,
        #[arg(long, env = "T3_BEARER_TOKEN", hide_env_values = true)]
        token: Option<String>,
        /// Include whitespace-only changes in the diff.
        #[arg(long)]
        no_ignore_whitespace: bool,
        /// Print unified patch hunks below the changed files table.
        #[arg(long)]
        patch: bool,
        #[arg(long)]
        json: bool,
    },
    /// Merge a child worktree thread into its parent thread.
    Merge {
        parent_id: Uuid,
        child_id: Uuid,
        #[arg(long, default_value = DEFAULT_URL)]
        url: String,
        #[arg(long, env = "T3_BEARER_TOKEN", hide_env_values = true)]
        token: Option<String>,
        /// Optional commit message for the merge.
        #[arg(long)]
        message: Option<String>,
        /// Retain the child worktree and branch after merging.
        #[arg(long)]
        no_cleanup: bool,
        #[arg(long)]
        json: bool,
    },
    /// Show active runs, pending approval requests, queued threads, and active shells.
    Monitor {
        #[arg(long, default_value = DEFAULT_URL)]
        url: String,
        #[arg(long, env = "T3_BEARER_TOKEN", hide_env_values = true)]
        token: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Export a thread transcript as Markdown (or raw JSON with --json).
    Export {
        thread_id: Uuid,
        #[arg(long, default_value = DEFAULT_URL)]
        url: String,
        #[arg(long, env = "T3_BEARER_TOKEN", hide_env_values = true)]
        token: Option<String>,
        #[arg(long, default_value_t = 500)]
        limit: usize,
        #[arg(long, short = 'o')]
        output: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Print local orchestration and storage statistics.
    Stats {
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
    /// Report orphan storage, or remove it and compact the database with --apply.
    Gc {
        /// Remove unreferenced storage. Stop the server first.
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
    /// Read only project records from a legacy T3 SQLite database.
    ImportProjects {
        #[arg(long)]
        from: Option<PathBuf>,
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
    /// Import history from a read-only legacy T3 SQLite database.
    ImportHistory {
        #[arg(long)]
        from: Option<PathBuf>,
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
    /// Print the configured privacy policy and validation result as JSON.
    AuditPrivacy {
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Print Cloudflare tunnel ingress YAML and Access policy setup.
    CfTunnel {
        #[arg(long)]
        hostname: String,
        #[arg(long, default_value_t = 3774)]
        port: u16,
    },
    /// Print a macOS LaunchAgent configuration for t3d.
    LaunchdPlist {
        #[arg(long, default_value_t = 3774)]
        port: u16,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Diagnose local environment, git, storage, privacy policy, and provider CLIs.
    Doctor {
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Launch a zero-API-key sandbox with a temporary git diff, Mock thread, and Swarm board.
    Demo {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 3774)]
        port: u16,
        /// Keep the temporary sandbox directory after exiting.
        #[arg(long)]
        keep_dir: bool,
        /// Seed the sandbox and print its summary without starting the HTTP server.
        #[arg(long)]
        no_serve: bool,
    },
    /// Serve one Gemini driver over the Agent Client Protocol on stdin/stdout.
    Acp {
        /// Driver to expose: gemini-web or gemini-app.
        #[arg(value_parser = ["gemini-web", "gemini-app"])]
        provider: String,
        /// Config file path (data_dir, ego-browser and cua binaries).
        #[arg(long)]
        config: Option<PathBuf>,
        /// Run every gemini-app turn in Task mode (files and shell, auto-approved).
        #[arg(long)]
        task: bool,
        /// File whose text is sent with every task.
        #[arg(long, requires = "task")]
        instructions: Option<PathBuf>,
    },
    /// Ask Gemini for Mac directly via deterministic code-based accessibility automation.
    Gemini {
        /// Create fresh, single-use background conversations for upcoming ACP tasks.
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=8), conflicts_with_all = ["prompt","prompt_file","conversation","folder","mcp_github","json"])]
        prepare_pool: Option<u8>,
        /// Prompt text to send (omit when using --prompt-file).
        prompt: Option<String>,
        /// Read prompt text from a file path, or '-' for stdin.
        #[arg(long)]
        prompt_file: Option<PathBuf>,
        /// Gemini model name (hydrogen, argon, neon, auto).
        #[arg(long, default_value = "hydrogen")]
        model: String,
        /// Thinking effort level (low, standard, high, app).
        #[arg(long)]
        effort: Option<String>,
        /// Existing Gemini conversation identifier to continue.
        #[arg(long)]
        conversation: Option<String>,
        /// Path to SwiftCUA `cua` binary (overrides config auto-detection).
        #[arg(long)]
        cua_bin: Option<PathBuf>,
        /// Config file path used to resolve cua_bin when --cua-bin is omitted.
        #[arg(long)]
        config: Option<PathBuf>,
        /// Emit JSON with answer, conversation, model, and effort.
        #[arg(long)]
        json: bool,
        /// Use Gemini Task mode (folder access + sidebar status polling).
        #[arg(long)]
        task: bool,
        /// Folder path to grant access to in Task mode (implies --task).
        #[arg(long)]
        folder: Option<PathBuf>,
        /// Mention @GitHub MCP Server connector in Task mode (implies --task).
        #[arg(long)]
        mcp_github: bool,
        /// Disable automatic approval of permission/execution prompts in Task mode.
        #[arg(long)]
        no_auto_approve: bool,
    },
}

#[derive(Args)]
pub(super) struct ServeArgs {
    #[arg(long)]
    pub(super) config: Option<PathBuf>,
    #[arg(long)]
    pub(super) host: Option<String>,
    #[arg(long)]
    pub(super) port: Option<u16>,
    #[arg(long)]
    pub(super) data_dir: Option<PathBuf>,
    #[arg(long, value_enum)]
    pub(super) auth: Option<AuthMode>,
    #[arg(long, env = "T3_BEARER_TOKEN", hide_env_values = true)]
    pub(super) bearer_token: Option<String>,
    #[arg(long)]
    pub(super) cf_team_domain: Option<String>,
    #[arg(long)]
    pub(super) cf_audience: Option<String>,
    #[arg(long)]
    pub(super) cf_allowed_email: Vec<String>,
    #[arg(long)]
    pub(super) tailscale_login: Vec<String>,
    #[arg(long)]
    pub(super) enable_mock: bool,
    /// Local task-board helper executable. It receives `list --json`.
    #[arg(long, env = "T3_TASK_BOARD_HELPER")]
    pub(super) task_board_helper: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum AuthMode {
    LocalOnly,
    Bearer,
    Tailscale,
    CloudflareAccess,
}
