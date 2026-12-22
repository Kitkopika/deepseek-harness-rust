use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use dsh_core::{DshPaths, PromptInput, Result};
use dsh_server::{serve_backend, Backend, TurnRunner};
use tauri::{WebviewUrl, WebviewWindowBuilder};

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

fn start_backend() -> std::result::Result<String, String> {
    let (tx, rx) = std::sync::mpsc::channel::<std::result::Result<String, String>>();
    std::thread::Builder::new()
        .name("dsh-rust-backend".into())
        .spawn(move || {
            let result = (|| -> Result<()> {
                let tx_async = tx.clone();
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                    .map_err(dsh_core::DshError::Io)?;
                runtime.block_on(async move {
                    let paths = DshPaths::from_env();
                    let profile = std::env::var("DSH_PROFILE").unwrap_or_else(|_| "desktop".into());
                    let backend = Arc::new(Backend::new(paths.clone(), profile.clone())?);
                    if let Err(err) = backend.ensure_default_workspace() {
                        tracing::warn!(error = %err, "default workspace initialization failed");
                    }
                    let engine = Arc::new(dsh_agent::AgentEngine::new(
                        paths,
                        &profile,
                        backend.sessions.clone(),
                        backend.bus.clone(),
                    )?);
                    let _ = engine.register_configured_mcp().await;
                    backend.set_runner(Arc::new(EngineRunner(engine)));
                    let running = serve_backend(backend, "127.0.0.1", 0).await?;
                    let url = running.login_url.clone();
                    let _ = tx_async.send(Ok(url));
                    std::future::pending::<()>().await;
                    Ok(())
                })
            })();
            if let Err(err) = result {
                let _ = tx.send(Err(err.to_string()));
            }
        })
        .map_err(|e| format!("spawn backend thread: {e}"))?;
    rx.recv_timeout(Duration::from_secs(30))
        .map_err(|e| format!("backend startup timed out: {e}"))?
}

pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let url = start_backend().map_err(|e| -> Box<dyn std::error::Error> { e.into() })?;
            let parsed: tauri::Url = url.parse().map_err(|e| -> Box<dyn std::error::Error> {
                format!("invalid backend URL: {e}").into()
            })?;
            let webview_data = DshPaths::from_env().home().join("webview");
            std::fs::create_dir_all(&webview_data)?;
            WebviewWindowBuilder::new(app, "main", WebviewUrl::External(parsed))
                .title("DeepSeek Harness")
                .inner_size(1440.0, 900.0)
                .min_inner_size(960.0, 640.0)
                .data_directory(webview_data)
                .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running DeepSeek Harness");
}
