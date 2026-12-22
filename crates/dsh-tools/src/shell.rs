use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use dsh_core::{DshError, PermissionMode, Result, ToolDefinition};
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::file_tools::ensure_not_cancelled;
use crate::util::{required_non_blank, tool_err};
use crate::{Tool, ToolContext};

const MAX_CAPTURE_WAIT: Duration = Duration::from_secs(5);
const KILL_WAIT: Duration = Duration::from_secs(2);

pub(crate) fn is_secret_env(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper == "DEEPSEEK_API_KEY"
        || upper.contains("TOKEN")
        || upper.contains("SECRET")
        || upper.contains("PASSWORD")
        || upper.starts_with("AWS_")
        || upper.starts_with("OPENAI_")
        || upper.starts_with("ANTHROPIC_")
}

fn find_program(names: &[&str]) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        for name in names {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(windows)]
fn find_powershell() -> Option<PathBuf> {
    find_program(&["pwsh.exe"])
        .or_else(|| find_program(&["powershell.exe"]))
        .or_else(|| {
            std::env::var_os("SystemRoot")
                .map(|root| {
                    PathBuf::from(root)
                        .join("System32")
                        .join("WindowsPowerShell")
                        .join("v1.0")
                        .join("powershell.exe")
                })
                .filter(|path| path.is_file())
        })
}

#[cfg(windows)]
fn build_shell_command(command: &str) -> Result<Command> {
    let executable = find_powershell().ok_or_else(|| {
        tool_err("no PowerShell executable (`pwsh` or `powershell`) was found on PATH")
    })?;
    let mut cmd = Command::new(executable);
    cmd.args(["-NoProfile", "-Command", command]);
    Ok(cmd)
}

#[cfg(not(windows))]
fn build_shell_command(command: &str) -> Result<Command> {
    if let Some(executable) = find_program(&["bash"]) {
        let mut cmd = Command::new(executable);
        cmd.args(["-lc", command]);
        return Ok(cmd);
    }
    if let Some(executable) = find_program(&["sh"]) {
        let mut cmd = Command::new(executable);
        cmd.args(["-c", command]);
        return Ok(cmd);
    }
    Err(tool_err(
        "no POSIX shell (`bash` or `sh`) was found on PATH",
    ))
}

#[derive(Default)]
struct Captured {
    bytes: Vec<u8>,
    truncated: bool,
}

async fn read_limited<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    cap: usize,
) -> std::io::Result<Captured> {
    let cap = cap.max(1);
    let mut captured = Captured::default();
    let mut buffer = [0u8; 8192];
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        captured.bytes.extend_from_slice(&buffer[..read]);
        if captured.bytes.len() > cap {
            let excess = captured.bytes.len() - cap;
            captured.bytes.drain(..excess);
            captured.truncated = true;
        }
    }
    Ok(captured)
}

async fn join_captured(
    mut handle: tokio::task::JoinHandle<std::io::Result<Captured>>,
    wait: Duration,
) -> Captured {
    match tokio::time::timeout(wait, &mut handle).await {
        Ok(Ok(Ok(captured))) => captured,
        _ => {
            handle.abort();
            Captured::default()
        }
    }
}

async fn kill_tree(child: &mut tokio::process::Child, pid: Option<u32>) {
    #[cfg(windows)]
    if let Some(pid) = pid {
        let mut kill = Command::new("taskkill");
        kill.args(["/PID", &pid.to_string(), "/T", "/F"]);
        kill.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = kill.status().await;
    }
    #[cfg(unix)]
    if let Some(pid) = pid {
        // SAFETY: kill(2) only reads integer arguments; a negative pid targets the child's process group.
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
    let _ = child.start_kill();
    let _ = tokio::time::timeout(KILL_WAIT, child.wait()).await;
}

fn render_output(
    stdout: Captured,
    stderr: Captured,
    markers: &[String],
    max_bytes: usize,
) -> String {
    let max_bytes = max_bytes.max(1);
    let out = String::from_utf8_lossy(&stdout.bytes).into_owned();
    let err = String::from_utf8_lossy(&stderr.bytes).into_owned();
    let mut section = String::new();
    if !out.is_empty() {
        section.push_str(&out);
        if stdout.truncated {
            section.push_str(&format!(
                "\n[stdout truncated; showing last {} bytes]",
                stdout.bytes.len()
            ));
        }
    }
    if !err.is_empty() {
        if !section.is_empty() && !section.ends_with('\n') {
            section.push('\n');
        }
        section.push_str("[stderr]\n");
        section.push_str(&err);
        if stderr.truncated {
            section.push_str(&format!(
                "\n[stderr truncated; showing last {} bytes]",
                stderr.bytes.len()
            ));
        }
    }
    if section.is_empty() {
        section.push_str("(no output)");
    }
    let mut suffix = String::new();
    for marker in markers {
        suffix.push('\n');
        suffix.push_str(marker);
    }
    let full = format!("{section}{suffix}");
    if full.len() <= max_bytes {
        return full;
    }
    let note = "[output truncated]\n";
    if max_bytes > suffix.len() + note.len() {
        let body_budget = max_bytes - suffix.len() - note.len();
        let kept = crate::util::tail_bytes(&section, body_budget);
        format!("{note}{kept}{suffix}")
    } else {
        crate::util::tail_bytes(&full, max_bytes).to_string()
    }
}

enum Stop {
    Exited(std::io::Result<std::process::ExitStatus>),
    TimedOut,
    Cancelled,
}

async fn run_shell(command_text: &str, ctx: &ToolContext) -> Result<String> {
    ensure_not_cancelled(ctx)?;
    let mut command = build_shell_command(command_text)?;
    command
        .current_dir(&ctx.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (name, _) in std::env::vars_os() {
        if is_secret_env(&name.to_string_lossy()) {
            command.env_remove(name);
        }
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        command.process_group(0);
    }

    let mut child = command
        .spawn()
        .map_err(|error| tool_err(format!("failed to start shell: {error}")))?;
    let pid = child.id();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| tool_err("failed to capture stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| tool_err("failed to capture stderr"))?;
    let cap = ctx.policy.max_output_bytes.max(1);
    let stdout_task = tokio::spawn(read_limited(stdout, cap));
    let stderr_task = tokio::spawn(read_limited(stderr, cap));
    let timeout_secs = ctx.policy.command_timeout_secs;
    let timeout = (timeout_secs > 0).then(|| Duration::from_secs(timeout_secs));

    let stop = if let Some(duration) = timeout {
        tokio::select! {
            result = child.wait() => Stop::Exited(result),
            _ = tokio::time::sleep(duration) => Stop::TimedOut,
            _ = ctx.cancel.cancelled() => Stop::Cancelled,
        }
    } else {
        tokio::select! {
            result = child.wait() => Stop::Exited(result),
            _ = ctx.cancel.cancelled() => Stop::Cancelled,
        }
    };

    let (stdout_captured, stderr_captured) = match stop {
        Stop::Exited(status) => {
            let out = join_captured(stdout_task, MAX_CAPTURE_WAIT).await;
            let err = join_captured(stderr_task, MAX_CAPTURE_WAIT).await;
            let status =
                status.map_err(|error| tool_err(format!("failed to wait for shell: {error}")))?;
            let code = status.code();
            let markers: Vec<String> = match code {
                Some(0) => Vec::new(),
                Some(code) => vec![format!("[exit code: {code}]")],
                None => vec!["[killed by signal]".to_string()],
            };
            return Ok(render_output(out, err, &markers, cap));
        }
        Stop::TimedOut => {
            kill_tree(&mut child, pid).await;
            let out = join_captured(stdout_task, KILL_WAIT).await;
            let err = join_captured(stderr_task, KILL_WAIT).await;
            (out, err)
        }
        Stop::Cancelled => {
            kill_tree(&mut child, pid).await;
            let out = join_captured(stdout_task, KILL_WAIT).await;
            let err = join_captured(stderr_task, KILL_WAIT).await;
            let _ = render_output(out, err, &[], cap);
            return Err(DshError::Cancelled("shell command cancelled".into()));
        }
    };

    let marker = format!("[timed out after {timeout_secs}s]");
    let rendered = render_output(stdout_captured, stderr_captured, &[marker], cap);
    Err(tool_err(format!(
        "command timed out after {timeout_secs}s and its process tree was killed\n{rendered}"
    )))
}

fn shell_definition(name: &str) -> ToolDefinition {
    ToolDefinition {
        name: name.into(),
        description: "Execute a shell command and return its stdout/stderr. On Windows the command runs in PowerShell (`pwsh -NoProfile -Command`, falling back to `powershell -NoProfile -Command`); on POSIX it runs in a login shell (`bash -lc`, falling back to `sh -c`). Each call starts a fresh shell process in the workspace directory. Output is capped and keeps its tail; secret environment variables are removed; nonzero exits are reported as `[exit code: N]` markers.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "description": { "type": "string", "description": "Clear, concise description of what this command does in active voice, 5-10 words." },
                "command": { "type": "string", "description": "The shell command to execute." }
            },
            "required": ["description", "command"]
        }),
    }
}

async fn execute_shell(args: Value, ctx: &ToolContext) -> Result<String> {
    ensure_not_cancelled(ctx)?;
    if ctx.policy.mode == PermissionMode::ReadOnly {
        return Err(DshError::Permission(
            "shell commands are not available in read-only mode".into(),
        ));
    }
    let _description = required_non_blank(&args, "description")?;
    let command = required_non_blank(&args, "command")?;
    run_shell(&command, ctx).await
}

pub struct PwshTool;

#[async_trait]
impl Tool for PwshTool {
    fn definition(&self) -> ToolDefinition {
        shell_definition("pwsh")
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<String> {
        execute_shell(args, ctx).await
    }
}

pub struct BashTool;

#[async_trait]
impl Tool for BashTool {
    fn definition(&self) -> ToolDefinition {
        shell_definition("bash")
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<String> {
        execute_shell(args, ctx).await
    }
}
