use anyhow::Context;
use async_trait::async_trait;
use clap::{Parser, Subcommand};
use dsh_core::{DshPaths, PromptInput, Result};
use dsh_server::{serve_backend, Backend, ServerOptions, TurnRunner};
use std::sync::Arc;

struct EngineRunner(Arc<dsh_agent::AgentEngine>);

#[async_trait]
impl TurnRunner for EngineRunner {
    async fn run_turn(&self, session_id: &str, prompt: PromptInput) -> Result<()> {
        self.0.run_turn(session_id, prompt).await.map(|_| ())
    }

    fn cancel(&self, session_id: &str) {
        self.0.cancel(session_id);
    }
}

#[derive(Parser)]
#[command(name = "dsh-rs", version, about = "DeepSeek Harness Rust runtime")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serve the preserved web UI with the native Rust backend.
    Web {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 3080)]
        port: u16,
        #[arg(long)]
        no_open: bool,
        #[arg(long, default_value = "desktop")]
        profile: String,
        #[arg(long)]
        home: Option<std::path::PathBuf>,
    },
    /// Run one non-interactive prompt through the Rust agent engine.
    Run {
        prompt: String,
        #[arg(long)]
        cwd: Option<std::path::PathBuf>,
        #[arg(long, default_value = "desktop")]
        profile: String,
        #[arg(long)]
        home: Option<std::path::PathBuf>,
    },
    /// Print runtime and data-directory information.
    Doctor {
        #[arg(long, default_value = "desktop")]
        profile: String,
        #[arg(long)]
        home: Option<std::path::PathBuf>,
    },
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new("info,dsh_server=info,dsh_agent=info")
    });
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    init_tracing();
    let cli = Cli::parse();
    match cli.command {
        Command::Web {
            host,
            port,
            no_open,
            profile,
            home,
        } => {
            let home = home.map(DshPaths::new).unwrap_or_else(DshPaths::from_env);
            let options = ServerOptions {
                host,
                port,
                home: home.clone(),
                profile: profile.clone(),
                open_browser: !no_open,
                init_default_workspace: true,
            };
            let backend = Arc::new(Backend::new(home.clone(), profile.clone())?);
            if let Err(err) = backend.ensure_default_workspace() {
                tracing::warn!(error = %err, "default workspace initialization failed");
            }
            let engine = Arc::new(dsh_agent::AgentEngine::new(
                home,
                &profile,
                backend.sessions.clone(),
                backend.bus.clone(),
            )?);
            let _ = engine.register_configured_mcp().await;
            backend.set_runner(Arc::new(EngineRunner(engine)));
            let running = serve_backend(backend, &options.host, options.port).await?;
            println!("dsh web: {}", running.login_url);
            if !no_open {
                dsh_server::open_in_browser(&running.login_url);
            }
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = async {
                    loop { tokio::time::sleep(std::time::Duration::from_secs(3600)).await; }
                } => {}
            }
            running.shutdown().await;
            Ok(())
        }
        Command::Run {
            prompt,
            cwd,
            profile,
            home,
        } => {
            let paths = home.map(DshPaths::new).unwrap_or_else(DshPaths::from_env);
            dsh_agent::run_headless(paths, &profile, cwd, &prompt).await?;
            Ok(())
        }
        Command::Doctor { profile, home } => {
            let paths = home.map(DshPaths::new).unwrap_or_else(DshPaths::from_env);
            paths.ensure_base().context("create DSH home")?;
            let backend = dsh_server::Backend::new(paths.clone(), profile)?;
            let cfg = backend.app_config();
            let model = &cfg.provider.model;
            let base = &cfg.provider.base_url;
            let configured = cfg.provider.api_key.is_some();
            println!("home: {}", paths.home().display());
            println!("profile: {}", cfg.profile);
            println!("model: {model} @ {base}");
            println!("credential configured: {configured}");
            println!("permission mode: {:?}", cfg.tools.mode);
            Ok(())
        }
    }
}
