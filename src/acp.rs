//! Gemini driver over Google Antigravity's Agent Client Protocol (`agy acp --sandbox`).
//! Streams live text chunks, tool steps, model choices, and interactive permission requests
//! over JSON-RPC stdio, keeping session-scoped MCP access and workspace sandboxing intact.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use base64::Engine;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::agents::{AgentMode, ModelOption};
use crate::chats::StepRecord;
use crate::home::Extra;
use crate::runs::{DriverEvent, PermissionDecision, Question, Tree, doing, normalize_tool};

static CACHED_MODELS: OnceLock<Mutex<Option<Vec<ModelOption>>>> = OnceLock::new();

pub fn cached_models() -> Option<Vec<ModelOption>> {
    let lock = CACHED_MODELS.get_or_init(|| Mutex::new(None));
    lock.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn store_models(models: Vec<ModelOption>) {
    if models.is_empty() {
        return;
    }
    let lock = CACHED_MODELS.get_or_init(|| Mutex::new(None));
    *lock.lock().unwrap_or_else(PoisonError::into_inner) = Some(models);
}

/// Resolves the git common directory (works for both standard `.git/` directories and git worktrees).
pub async fn git_common_dir(folder: &Path) -> Option<PathBuf> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(folder).args(["rev-parse", "--git-common-dir"]);
    cmd.stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    if let Ok(out) = cmd.output().await
        && out.status.success()
    {
        let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !raw.is_empty() {
            let p = Path::new(&raw);
            let resolved = if p.is_absolute() { p.to_path_buf() } else { folder.join(p) };
            if resolved.is_dir() {
                return Some(resolved);
            }
        }
    }
    let dot_git = folder.join(".git");
    dot_git.is_dir().then_some(dot_git)
}

pub struct AcpTurn<'a> {
    pub exe: &'a Path,
    pub path_env: &'a OsStr,
    pub kanzo_exe: &'a Path,
    pub home_dir: &'a Path,
    pub images_dir: &'a Path,
    pub folder: &'a Path,
    /// The project's other folders.
    pub extras: &'a [Extra],
    pub session_id: Option<&'a str>,
    pub mode: AgentMode,
    pub model: Option<&'a str>,
    pub allow_git_dir: bool,
    pub prompt: &'a str,
    pub images: &'a [String],
    pub events: mpsc::UnboundedSender<DriverEvent>,
    pub stop: CancellationToken,
}

pub async fn run_turn(turn: AcpTurn<'_>) -> Result<String, String> {
    let _ = std::fs::create_dir_all(turn.images_dir);
    let mut cmd = Command::new(turn.exe);
    cmd.arg("acp").arg("--sandbox");
    cmd.arg("--add-dir").arg(turn.images_dir);
    if turn.allow_git_dir
        && let Some(git_dir) = git_common_dir(turn.folder).await
    {
        cmd.arg("--add-dir").arg(git_dir);
    }
    for extra in turn.extras {
        cmd.arg("--add-dir").arg(&extra.folder);
        if turn.allow_git_dir
            && let Some(git_dir) = git_common_dir(&extra.folder).await
        {
            cmd.arg("--add-dir").arg(git_dir);
        }
    }
    cmd.env("PATH", turn.path_env);
    cmd.env("KANZO_HOME", turn.home_dir);
    cmd.env("KANZO_NO_DELETE", "1");
    cmd.current_dir(turn.folder).kill_on_drop(true);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    #[cfg(unix)]
    cmd.process_group(0);

    let mut tree = Tree(cmd.spawn().map_err(|e| format!("cannot start `agy acp`: {e}"))?);
    let (mut stdin, stdout) = (tree.0.stdin.take().expect("piped"), tree.0.stdout.take().expect("piped"));
    let mut stderr = tree.0.stderr.take().expect("piped");
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf).await;
        String::from_utf8_lossy(&buf).trim().to_string()
    });

    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            let line = format!("{msg}\n");
            if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                break;
            }
        }
    });

    let send_rpc = |msg: Value| -> Result<(), String> {
        tx.send(msg).map_err(|_| "agy acp closed stdin unexpectedly".to_string())
    };

    send_rpc(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {}
        }
    }))?;

    let mcp_servers = json!([{
        "name": "kanzo",
        "command": turn.kanzo_exe,
        "args": ["--home", turn.home_dir, "mcp"],
        "env": [
            { "name": "KANZO_HOME", "value": turn.home_dir },
            { "name": "KANZO_NO_DELETE", "value": "1" }
        ]
    }]);

    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    let mut active_session: Option<String> = None;
    let mut prompt_sent = false;
    let mut streamed = String::new();
    let mut saw_tool_since_text = false;
    let mut req_counter: u64 = 1000;
    let user_denied = Arc::new(AtomicBool::new(false));
    let mut plan_artifact: Option<PathBuf> = None;

    loop {
        line.clear();
        let n = tokio::select! {
            _ = turn.stop.cancelled() => return Err("stopped".into()),
            read = reader.read_until(b'\n', &mut line) => read.map_err(|e| e.to_string())?,
        };
        if n == 0 {
            let err = stderr_task.await.unwrap_or_default();
            if !streamed.trim().is_empty() {
                return Ok(streamed);
            }
            return Err(if err.is_empty() { "Gemini ended without an answer".into() } else { err });
        }
        let Ok(m) = serde_json::from_slice::<Value>(&line) else { continue };

        // 1. Handshake & session setup responses
        if m.get("id") == Some(&json!(1)) {
            if let Some(err) = rpc_error(&m) {
                return Err(format!("agy acp initialize failed: {err}"));
            }
            if let Some(existing) = turn.session_id.filter(|s| !s.is_empty()) {
                send_rpc(json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "session/load",
                    "params": {
                        "sessionId": existing,
                        "cwd": turn.folder,
                        "mcpServers": mcp_servers
                    }
                }))?;
            } else {
                send_rpc(json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "session/new",
                    "params": {
                        "cwd": turn.folder,
                        "mcpServers": mcp_servers
                    }
                }))?;
            }
            continue;
        }

        if m.get("id") == Some(&json!(2)) && rpc_error(&m).is_some() {
            // Saved session is gone; start a fresh one transparently.
            send_rpc(json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "session/new",
                "params": {
                    "cwd": turn.folder,
                    "mcpServers": mcp_servers
                }
            }))?;
            continue;
        }

        if m.get("id") == Some(&json!(2)) || m.get("id") == Some(&json!(3)) {
            if let Some(err) = rpc_error(&m) {
                return Err(format!("cannot start Gemini session: {err}"));
            }
            let sid = m["result"]["sessionId"]
                .as_str()
                .or(turn.session_id)
                .ok_or_else(|| "agy acp returned no sessionId".to_string())?
                .to_string();
            let available_models = parse_models(&m["result"]["models"]["availableModels"]);
            if !available_models.is_empty() {
                store_models(available_models.clone());
                let _ = turn.events.send(DriverEvent::ModelsUpdated);
            }
            let _ = turn.events.send(DriverEvent::SessionId(sid.clone()));
            active_session = Some(sid.clone());

            send_rpc(json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "session/set_mode",
                "params": {
                    "sessionId": sid,
                    "modeId": turn.mode.as_str()
                }
            }))?;

            if let Some(wanted) = turn.model.map(str::trim).filter(|s| !s.is_empty()) {
                let model_id = resolve_model_id(wanted, &available_models);
                send_rpc(json!({
                    "jsonrpc": "2.0",
                    "id": 5,
                    "method": "session/set_model",
                    "params": {
                        "sessionId": sid,
                        "modelId": model_id
                    }
                }))?;
            } else {
                prompt_sent = true;
                send_prompt(send_rpc, &sid, turn.prompt, turn.images_dir, turn.images)?;
            }
            continue;
        }

        if m.get("id") == Some(&json!(5)) {
            // Even if a custom model wasn't recognized, proceed with the session's active model.
            if let Some(sid) = &active_session {
                prompt_sent = true;
                send_prompt(send_rpc, sid, turn.prompt, turn.images_dir, turn.images)?;
            }
            continue;
        }

        // Prompt completion response (`id == 10`)
        if m.get("id") == Some(&json!(10)) {
            if let Some(err) = rpc_error(&m) {
                return Err(err);
            }
            if !streamed.trim().is_empty() {
                return Ok(streamed);
            }
            if let Some(artifact) = plan_artifact.as_ref().and_then(|p| std::fs::read_to_string(p).ok())
                && !artifact.trim().is_empty()
            {
                return Ok(artifact);
            }
            if user_denied.load(Ordering::Relaxed) || m["result"]["stopReason"].as_str() == Some("cancelled") {
                return Ok("*(Action denied — send a message to steer how Gemini should proceed.)*".into());
            }
            return Err("Gemini ended without an answer".into());
        }

        // 2. Server -> Client calls (`session/request_permission`)
        if m["method"].as_str() == Some("session/request_permission") {
            let rpc_id = m["id"].clone();
            handle_permission_request(
                rpc_id,
                &m["params"],
                &mut req_counter,
                &turn.events,
                tx.clone(),
                turn.stop.clone(),
                user_denied.clone(),
            );
            continue;
        }

        // 3. Server -> Client streaming notifications (`session/update`)
        if m["method"].as_str() == Some("session/update") {
            // `session/load` replays prior turns via `session/update` before returning; ignore
            // everything until we actually send this turn's `session/prompt`.
            if !prompt_sent {
                continue;
            }
            let update = &m["params"]["update"];
            match update["sessionUpdate"].as_str().unwrap_or_default() {
                "session_info_update" => {
                    if let Some(title) = update["title"].as_str().filter(|t| !t.trim().is_empty()) {
                        let _ = turn.events.send(DriverEvent::AutoTitle(title.trim().to_string()));
                    }
                }
                "agent_message_chunk" => {
                    if let Some(chunk) = update["content"]["text"].as_str().filter(|s| !s.is_empty()) {
                        let mut piece = String::new();
                        if saw_tool_since_text && !streamed.is_empty() && !streamed.ends_with('\n') {
                            piece.push_str("\n\n");
                        }
                        saw_tool_since_text = false;
                        piece.push_str(chunk);
                        streamed.push_str(&piece);
                        let _ = turn.events.send(DriverEvent::TextDelta(piece));
                    }
                }
                "tool_call" | "tool_call_update" => {
                    saw_tool_since_text = true;
                    let raw_name = update["name"].as_str().unwrap_or_default();
                    let raw_args = if update["args"].is_object() { &update["args"] } else { &update["rawInput"] };
                    let (tool_name, args) = normalize_tool(raw_name, raw_args);
                    if matches!(tool_name, "write_file" | "edit_file")
                        && let Some(p) = args["Path"].as_str().or_else(|| args["file_path"].as_str())
                        && p.ends_with(".md")
                        && p.contains("brain")
                    {
                        plan_artifact = Some(PathBuf::from(p));
                    }
                    if tool_name == "refine_task" {
                        let _ = turn.events.send(DriverEvent::Refining);
                    }
                    if tool_name == "update_task" && args["status"].as_str() == Some("review") {
                        let _ = turn.events.send(DriverEvent::MovedToReview);
                    }
                    let id = update["toolCallId"].as_str().filter(|s| !s.is_empty()).map(String::from).unwrap_or_else(
                        || {
                            req_counter += 1;
                            format!("step-{req_counter}")
                        },
                    );
                    let status = match update["status"].as_str().unwrap_or("in_progress") {
                        "completed" => "completed",
                        "failed" | "error" | "cancelled" => "failed",
                        _ => "in_progress",
                    };
                    let label = doing(tool_name, args);
                    let detail = update["title"].as_str().filter(|t| !t.is_empty() && *t != label).map(String::from);
                    let _ = turn.events.send(DriverEvent::Step(StepRecord {
                        id,
                        tool: tool_name.to_string(),
                        label,
                        detail,
                        status: status.into(),
                    }));
                }
                _ => {}
            }
        }
    }
}

fn send_prompt(
    send_rpc: impl Fn(Value) -> Result<(), String>,
    session_id: &str,
    prompt: &str,
    images_dir: &Path,
    images: &[String],
) -> Result<(), String> {
    let mut blocks = Vec::new();
    let mut attached_paths = Vec::new();
    for file in images {
        let path = images_dir.join(file);
        if let Ok(bytes) = std::fs::read(&path) {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            blocks.push(json!({
                "type": "image",
                "data": b64,
                "mimeType": mime_of(file)
            }));
            attached_paths.push(path.display().to_string());
        }
    }
    let mut text = prompt.to_string();
    if !attached_paths.is_empty() {
        text.push_str("\n\nAttached image files: ");
        text.push_str(&attached_paths.join(", "));
    }
    blocks.push(json!({ "type": "text", "text": text }));
    send_rpc(json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "session/prompt",
        "params": {
            "sessionId": session_id,
            "prompt": blocks
        }
    }))
}

fn handle_permission_request(
    rpc_id: Value,
    params: &Value,
    counter: &mut u64,
    events: &mpsc::UnboundedSender<DriverEvent>,
    tx: mpsc::UnboundedSender<Value>,
    stop: CancellationToken,
    user_denied: Arc<AtomicBool>,
) {
    let tc = &params["toolCall"];
    let raw_name = tc["name"].as_str().unwrap_or_default();
    let raw_args = if tc["args"].is_object() { &tc["args"] } else { &tc["rawInput"] };
    let (tool_name, args) = normalize_tool(raw_name, raw_args);

    let options = params["options"].as_array().cloned().unwrap_or_default();
    let find_opt = |kinds: &[&str], fallback: &str| -> Option<(String, String)> {
        options.iter().find(|o| o["kind"].as_str().is_some_and(|k| kinds.contains(&k))).and_then(|o| {
            Some((o["optionId"].as_str()?.to_string(), o["name"].as_str().unwrap_or(fallback).to_string()))
        })
    };
    let allow_id = find_opt(&["allow_once"], "Allow").map(|(id, _)| id).unwrap_or_else(|| "allow".into());
    let always_opt = find_opt(&["allow_always", "allow_session"], "Always allow");
    let deny_id =
        find_opt(&["reject_once", "reject_always"], "Deny").map(|(id, _)| id).unwrap_or_else(|| "deny".into());

    // Kanzo's own safe board tools (get/list/refine/update/create) never need to bother the user, matching Claude.
    if crate::runs::BOARD_TOOLS.contains(&tool_name) {
        let _ = tx.send(json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": { "outcome": { "outcome": "selected", "optionId": allow_id } }
        }));
        return;
    }

    let known = ["CommandLine", "command", "Path", "AbsolutePath", "file_path", "url"]
        .iter()
        .find_map(|f| args[*f].as_str())
        .or_else(|| tc["title"].as_str());
    let what = known.map_or_else(|| args.to_string(), String::from);
    let about = ["toolSummary", "description"].iter().find_map(|f| args[*f].as_str()).unwrap_or_default().to_string();

    *counter += 1;
    let q_id = format!("acp-{}", *counter);
    let question = Question {
        id: q_id,
        tool: tool_name.to_string(),
        what,
        about,
        always: always_opt.as_ref().map(|(_, label)| label.clone()),
    };

    let (respond, rx) = oneshot::channel::<PermissionDecision>();
    let _ = events.send(DriverEvent::AskPermission { question, respond });

    tokio::spawn(async move {
        let outcome = tokio::select! {
            _ = stop.cancelled() => json!({ "outcome": "cancelled" }),
            ans = rx => match ans {
                Ok(dec) if dec.allow => {
                    let chosen = if dec.always {
                        always_opt.map(|(id, _)| id).unwrap_or(allow_id)
                    } else {
                        allow_id
                    };
                    json!({ "outcome": "selected", "optionId": chosen })
                }
                _ => {
                    user_denied.store(true, Ordering::Relaxed);
                    json!({ "outcome": "selected", "optionId": deny_id })
                }
            }
        };
        let _ = tx.send(json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": { "outcome": outcome }
        }));
    });
}

fn parse_models(v: &Value) -> Vec<ModelOption> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item["modelId"].as_str()?.trim();
            let name = item["name"].as_str().unwrap_or(id).trim();
            (!id.is_empty()).then(|| ModelOption { id: id.into(), name: name.into() })
        })
        .collect()
}

fn resolve_model_id(wanted: &str, available: &[ModelOption]) -> String {
    if let Some(m) = available.iter().find(|m| m.id.eq_ignore_ascii_case(wanted) || m.name.eq_ignore_ascii_case(wanted))
    {
        return m.id.clone();
    }
    wanted.to_string()
}

fn rpc_error(m: &Value) -> Option<String> {
    let err = m.get("error")?;
    if err.is_null() {
        return None;
    }
    err["message"].as_str().map(String::from).or_else(|| Some(err.to_string()))
}

fn mime_of(file: &str) -> &'static str {
    let ext = file.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        _ => "image/png",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_model_by_id_or_display_name() {
        let models = parse_models(&json!([
            { "modelId": "gemini-4-neon-medium", "name": "Gemini Neon (Medium)" },
            { "modelId": "gemini-4-carbon-high", "name": "Gemini Carbon (High)" }
        ]));
        assert_eq!(models.len(), 2);
        assert_eq!(resolve_model_id("Gemini Neon (Medium)", &models), "gemini-4-neon-medium");
        assert_eq!(resolve_model_id("gemini-4-carbon-high", &models), "gemini-4-carbon-high");
        assert_eq!(resolve_model_id("custom-model", &models), "custom-model");
    }
}
