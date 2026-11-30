//! 100% ToS-compliant Antigravity IDE connector & optional `agy` CLI adapter.
//!
//! Generates standard `.agents/mcp_config.json` and `codex mcp add` wiring so users
//! connect their own authenticated Antigravity / Codex sessions via official MCP.
//! Never reads, extracts, or forwards OAuth tokens.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use chrono::Utc;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{Mutex, mpsc, oneshot};

use lokiro_core::{AgentProvider, AgentTransport, LokiroError, LokiroResult, TaskNode};

use crate::adapter::{
    AdapterEvent, BoxFuture, ExecutionContext, ExecutionOutcome, RuntimeAdapter, RuntimeHealth,
    detect_local_runtimes, find_binary_in_path,
};

/// Generates compliant MCP configuration, CLI registration commands, and worker prompt instructions.
#[derive(Debug, Default, Clone, Copy)]
pub struct AntigravityConnector;

impl AntigravityConnector {
    /// Returns the local Streamable HTTP MCP endpoint URL for `port`.
    pub fn mcp_url(port: u16) -> String {
        format!("http://127.0.0.1:{port}/mcp")
    }

    /// Generates the compliant `.agents/mcp_config.json` JSON object:
    /// `{ "mcpServers": { "lokiro": { "serverUrl": "http://127.0.0.1:<port>/mcp" } } }`.
    pub fn render_mcp_config(port: u16) -> Value {
        json!({
            "mcpServers": {
                "lokiro": {
                    "serverUrl": Self::mcp_url(port)
                }
            }
        })
    }

    /// Safely merges the `lokiro` server entry into an existing `.agents/mcp_config.json` document,
    /// preserving any unrelated `mcpServers` entries or top-level keys.
    pub fn merge_mcp_config(existing_json: Option<&str>, port: u16) -> LokiroResult<Value> {
        let mut root = match existing_json {
            Some(raw) if !raw.trim().is_empty() => serde_json::from_str::<Value>(raw).map_err(|err| {
                LokiroError::Validation(format!(
                    "existing .agents/mcp_config.json is invalid JSON: {err}"
                ))
            })?,
            _ => Value::Object(Map::new()),
        };

        let root_obj = root.as_object_mut().ok_or_else(|| {
            LokiroError::Validation(
                ".agents/mcp_config.json root must be a JSON object".to_string(),
            )
        })?;

        let servers_val = root_obj
            .entry("mcpServers".to_string())
            .or_insert_with(|| Value::Object(Map::new()));

        let servers_obj = servers_val.as_object_mut().ok_or_else(|| {
            LokiroError::Validation("mcpServers field in mcp_config.json must be an object".into())
        })?;

        servers_obj.insert(
            "lokiro".to_string(),
            json!({
                "serverUrl": Self::mcp_url(port)
            }),
        );

        Ok(root)
    }

    /// Writes (or merges into) `<workspace_root>/.agents/mcp_config.json` and returns its path.
    pub async fn write_mcp_config(workspace_root: &Path, port: u16) -> LokiroResult<PathBuf> {
        let agents_dir = workspace_root.join(".agents");
        tokio::fs::create_dir_all(&agents_dir).await.map_err(|err| {
            LokiroError::Runtime(format!(
                "failed to create {}: {err}",
                agents_dir.display()
            ))
        })?;

        let config_path = agents_dir.join("mcp_config.json");
        let existing = match tokio::fs::read_to_string(&config_path).await {
            Ok(content) => Some(content),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => {
                return Err(LokiroError::Runtime(format!(
                    "failed to read {}: {err}",
                    config_path.display()
                )));
            }
        };

        let merged = Self::merge_mcp_config(existing.as_deref(), port)?;
        let pretty = serde_json::to_string_pretty(&merged).map_err(|err| {
            LokiroError::Internal(format!("failed to serialize mcp_config.json: {err}"))
        })?;

        tokio::fs::write(&config_path, format!("{pretty}\n"))
            .await
            .map_err(|err| {
                LokiroError::Runtime(format!(
                    "failed to write {}: {err}",
                    config_path.display()
                ))
            })?;

        Ok(config_path)
    }

    /// Returns the official Codex CLI MCP registration command for Lokiro.
    pub fn codex_mcp_add_command(port: u16) -> String {
        format!("codex mcp add lokiro --url {}", Self::mcp_url(port))
    }

    /// Renders Antigravity worker prompt instructions bound to the workspace and task contract.
    pub fn render_worker_instructions(workspace_id: &str, task: &TaskNode, port: u16) -> String {
        let write_scope = if task.write_scope.is_empty() {
            "(none declared)".to_string()
        } else {
            task.write_scope.join(", ")
        };

        format!(
            "You are collaborating inside Lokiro Workspace `{workspace_id}` via the `lokiro` MCP server ({mcp_url}).\n\
             \n\
             Assigned Task:\n\
             - Task ID: `{task_id}`\n\
             - Title: {title}\n\
             - Isolation Mode: {isolation:?}\n\
             - Declared Write Scope: {write_scope}\n\
             \n\
             Required MCP Protocol Workflow:\n\
             1. Call `agent_register` (provider: `antigravity`, transport: `mcp_streamable_http`) if not yet registered.\n\
             2. Call `context_get_packet` for `task_id = \"{task_id}\"` to load pinned Master Context docs and upstream handoffs.\n\
             3. Call `task_claim` for `task_id = \"{task_id}\"` and acquire any needed file leases via `lease_acquire`.\n\
             4. Use `peer_discover` and `discussion_post` / `discussion_read` strictly within your compiled visibility scope.\n\
             5. Never edit files outside your declared write scope; propose Master Context changes only via `context_propose_patch`.\n\
             6. Report progress via `task_report_progress` and finish by calling `task_submit_handoff`.\n\
             \n\
             Task Description:\n\
             {description}",
            mcp_url = Self::mcp_url(port),
            task_id = task.id,
            title = task.title,
            isolation = task.isolation_mode,
            description = task.description,
        )
    }
}

/// Optional Antigravity CLI adapter (`agy -p <prompt> --output-format stream-json`).
#[derive(Debug, Clone)]
pub struct AntigravityCliAdapter {
    agy_bin: String,
    cancellations: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
}

impl Default for AntigravityCliAdapter {
    fn default() -> Self {
        Self::new("agy")
    }
}

impl AntigravityCliAdapter {
    pub fn new(agy_bin: impl Into<String>) -> Self {
        Self {
            agy_bin: agy_bin.into(),
            cancellations: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Returns `true` if the `agy` binary is discoverable on `PATH`.
    pub fn is_available(&self) -> bool {
        if self.agy_bin.contains('/') || self.agy_bin.contains('\\') {
            Path::new(&self.agy_bin).is_file()
        } else {
            find_binary_in_path(&self.agy_bin).is_some()
        }
    }

    /// Builds arguments for `agy -p <prompt> --output-format stream-json`.
    pub fn build_args(ctx: &ExecutionContext) -> Vec<String> {
        vec![
            "-p".to_string(),
            ctx.prompt.clone(),
            "--output-format".to_string(),
            "stream-json".to_string(),
        ]
    }

    /// Parses one NDJSON line emitted by `agy -p ... --output-format stream-json`.
    pub fn parse_ndjson_line(step_id: &str, line: &str) -> Option<AdapterEvent> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }

        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return Some(AdapterEvent::OutputDelta {
                step_id: step_id.to_string(),
                stream: "stdout".to_string(),
                text: trimmed.to_string(),
            });
        };

        let kind = val
            .get("type")
            .or_else(|| val.get("event"))
            .and_then(Value::as_str)
            .unwrap_or("");

        match kind {
            "assistant" | "message" | "delta" | "text" | "content_block_delta" => {
                let text = extract_agy_text(&val);
                Some(AdapterEvent::OutputDelta {
                    step_id: step_id.to_string(),
                    stream: "assistant".to_string(),
                    text,
                })
            }
            "tool_use" | "tool_call" => {
                let tool_name = val
                    .get("name")
                    .or_else(|| val.get("tool"))
                    .and_then(Value::as_str)
                    .unwrap_or("agy_tool")
                    .to_string();
                let arguments = val
                    .get("input")
                    .or_else(|| val.get("arguments"))
                    .cloned()
                    .unwrap_or(Value::Null);
                Some(AdapterEvent::ToolCall {
                    step_id: step_id.to_string(),
                    tool_name,
                    arguments,
                })
            }
            "result" | "done" | "completed" => Some(AdapterEvent::Completed {
                step_id: step_id.to_string(),
                summary: extract_agy_text(&val),
                raw_output: Some(val),
            }),
            "error" => {
                let msg = val
                    .get("error")
                    .and_then(|e| e.get("message").and_then(Value::as_str).or_else(|| e.as_str()))
                    .or_else(|| val.get("message").and_then(Value::as_str))
                    .unwrap_or("agy CLI execution failed")
                    .to_string();
                Some(AdapterEvent::Failed {
                    step_id: step_id.to_string(),
                    error: msg,
                })
            }
            _ => {
                let text = extract_agy_text(&val);
                if !text.is_empty() {
                    Some(AdapterEvent::OutputDelta {
                        step_id: step_id.to_string(),
                        stream: "assistant".to_string(),
                        text,
                    })
                } else {
                    Some(AdapterEvent::Progress {
                        step_id: step_id.to_string(),
                        percent: None,
                        message: if kind.is_empty() {
                            trimmed.to_string()
                        } else {
                            kind.to_string()
                        },
                    })
                }
            }
        }
    }
}

impl RuntimeAdapter for AntigravityCliAdapter {
    fn name(&self) -> &'static str {
        "antigravity-cli"
    }

    fn provider(&self) -> AgentProvider {
        AgentProvider::Antigravity
    }

    fn transport(&self) -> AgentTransport {
        AgentTransport::AntigravityCli
    }

    fn health_check(&self) -> BoxFuture<'_, LokiroResult<RuntimeHealth>> {
        Box::pin(async { Ok(detect_local_runtimes().await) })
    }

    fn execute(
        &self,
        ctx: ExecutionContext,
        events: mpsc::Sender<AdapterEvent>,
    ) -> BoxFuture<'_, LokiroResult<ExecutionOutcome>> {
        Box::pin(async move {
            if !self.is_available() {
                return Err(LokiroError::Runtime(format!(
                    "'{}' CLI not found on PATH; use AntigravityConnector (.agents/mcp_config.json) instead",
                    self.agy_bin
                )));
            }

            let step_id = ctx.step_id.clone();
            let args = Self::build_args(&ctx);

            let _ = events
                .send(AdapterEvent::Started {
                    step_id: step_id.clone(),
                    provider: AgentProvider::Antigravity,
                    transport: AgentTransport::AntigravityCli,
                })
                .await;

            let mut child = Command::new(&self.agy_bin)
                .args(&args)
                .current_dir(&ctx.working_dir)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|err| {
                    LokiroError::Runtime(format!("failed to spawn '{}': {err}", self.agy_bin))
                })?;

            let (cancel_tx, mut cancel_rx) = oneshot::channel();
            self.cancellations
                .lock()
                .await
                .insert(step_id.clone(), cancel_tx);

            let stdout = child.stdout.take().ok_or_else(|| {
                LokiroError::Runtime("agy CLI stdout pipe unavailable".to_string())
            })?;
            let stderr = child.stderr.take();
            let stderr_task = stderr.map(|pipe| {
                tokio::spawn(async move {
                    let mut lines = BufReader::new(pipe).lines();
                    let mut buf = Vec::new();
                    while let Ok(Some(line)) = lines.next_line().await {
                        buf.push(line);
                    }
                    buf.join("\n")
                })
            });

            let mut lines = BufReader::new(stdout).lines();
            let mut full_output = String::new();
            let mut final_raw: Option<Value> = None;
            let mut failure: Option<String> = None;

            loop {
                tokio::select! {
                    _ = &mut cancel_rx => {
                        let _ = child.kill().await;
                        self.cancellations.lock().await.remove(&step_id);
                        return Err(LokiroError::Runtime(format!("step {step_id} cancelled")));
                    }
                    next = lines.next_line() => {
                        match next {
                            Ok(Some(line)) => {
                                if let Some(evt) = Self::parse_ndjson_line(&step_id, &line) {
                                    match &evt {
                                        AdapterEvent::OutputDelta { text, .. } => {
                                            full_output.push_str(text);
                                        }
                                        AdapterEvent::Completed { summary, raw_output, .. } => {
                                            if full_output.is_empty() && !summary.is_empty() {
                                                full_output = summary.clone();
                                            }
                                            final_raw = raw_output.clone();
                                        }
                                        AdapterEvent::Failed { error, .. } => {
                                            failure = Some(error.clone());
                                        }
                                        _ => {}
                                    }
                                    let _ = events.send(evt).await;
                                }
                            }
                            Ok(None) => break,
                            Err(err) => {
                                self.cancellations.lock().await.remove(&step_id);
                                return Err(LokiroError::Runtime(format!(
                                    "error reading agy stdout: {err}"
                                )));
                            }
                        }
                    }
                }
            }

            let status = child.wait().await.map_err(|err| {
                LokiroError::Runtime(format!("failed waiting for agy CLI: {err}"))
            })?;
            self.cancellations.lock().await.remove(&step_id);

            let stderr_text = match stderr_task {
                Some(h) => h.await.unwrap_or_default(),
                None => String::new(),
            };

            if let Some(err) = failure {
                return Err(LokiroError::Runtime(err));
            }
            if !status.success() {
                let msg = format!(
                    "agy exited with status {:?}: {}",
                    status.code(),
                    stderr_text.trim()
                );
                let _ = events
                    .send(AdapterEvent::Failed {
                        step_id: step_id.clone(),
                        error: msg.clone(),
                    })
                    .await;
                return Err(LokiroError::Runtime(msg));
            }

            let summary = if full_output.trim().is_empty() {
                format!("agy completed task {}", ctx.task.id)
            } else {
                full_output
            };

            let _ = events
                .send(AdapterEvent::Completed {
                    step_id: step_id.clone(),
                    summary: summary.clone(),
                    raw_output: final_raw.clone(),
                })
                .await;

            Ok(ExecutionOutcome {
                step_id,
                summary,
                changed_files: Vec::new(),
                raw_output: final_raw,
                completed_at: Utc::now(),
            })
        })
    }

    fn cancel(&self, step_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let step_id = step_id.to_string();
        Box::pin(async move {
            if let Some(tx) = self.cancellations.lock().await.remove(&step_id) {
                let _ = tx.send(());
            }
            Ok(())
        })
    }
}

fn extract_agy_text(val: &Value) -> String {
    if let Some(s) = val
        .get("text")
        .or_else(|| val.get("result"))
        .or_else(|| val.get("delta").and_then(|d| d.get("text")))
        .or_else(|| val.get("message").and_then(|m| m.get("text")))
        .and_then(Value::as_str)
    {
        return s.to_string();
    }

    if let Some(content) = val
        .get("message")
        .and_then(|m| m.get("content"))
        .or_else(|| val.get("content"))
        .and_then(Value::as_array)
    {
        let joined: String = content
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("");
        if !joined.is_empty() {
            return joined;
        }
    }

    String::new()
}
