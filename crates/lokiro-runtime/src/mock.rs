//! Deterministic in-process `MockAgentAdapter` for CI, unit tests, and 1-click live demos.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::mpsc;

use lokiro_core::{AgentProvider, AgentTransport, LokiroError, LokiroResult};

use crate::adapter::{
    AdapterEvent, BoxFuture, ExecutionContext, ExecutionOutcome, RuntimeAdapter, RuntimeHealth,
    detect_local_runtimes,
};
use crate::leases::LeaseEvaluator;

/// Optional file write simulated by [`MockAgentAdapter`] inside `ctx.working_dir`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MockFileWrite {
    pub relative_path: String,
    pub content: String,
}

/// Callback hooks allowing orchestrators or tests to observe/intercept mock lifecycle steps.
pub trait MockRuntimeCallbacks: Send + Sync {
    fn on_register(&self, _workspace_id: &str, _agent_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        Box::pin(async { Ok(()) })
    }

    fn on_claim(&self, _task_id: &str, _agent_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        Box::pin(async { Ok(()) })
    }

    fn on_peer_discover(
        &self,
        _task_id: &str,
        _agent_id: &str,
    ) -> BoxFuture<'_, LokiroResult<Vec<String>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn on_discussion_post(
        &self,
        _task_id: &str,
        _agent_id: &str,
        _message: &str,
    ) -> BoxFuture<'_, LokiroResult<()>> {
        Box::pin(async { Ok(()) })
    }

    fn on_handoff(
        &self,
        _task_id: &str,
        _agent_id: &str,
        _summary: &str,
    ) -> BoxFuture<'_, LokiroResult<()>> {
        Box::pin(async { Ok(()) })
    }
}

/// Default no-op implementation of [`MockRuntimeCallbacks`].
#[derive(Debug, Default)]
pub struct NoopMockCallbacks;

impl MockRuntimeCallbacks for NoopMockCallbacks {}

/// Deterministic configuration for [`MockAgentAdapter`].
#[derive(Debug, Clone)]
pub struct MockAgentConfig {
    pub step_delay: Duration,
    pub file_write: Option<MockFileWrite>,
    pub discussion_message: Option<String>,
    pub handoff_summary: Option<String>,
    pub simulate_failure: Option<String>,
}

impl Default for MockAgentConfig {
    fn default() -> Self {
        Self {
            step_delay: Duration::from_millis(5),
            file_write: None,
            discussion_message: None,
            handoff_summary: None,
            simulate_failure: None,
        }
    }
}

/// Deterministic in-process adapter simulating full Lokiro task lifecycle & optional worktree writes.
#[derive(Clone)]
pub struct MockAgentAdapter {
    config: MockAgentConfig,
    callbacks: Arc<dyn MockRuntimeCallbacks>,
}

impl std::fmt::Debug for MockAgentAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockAgentAdapter")
            .field("config", &self.config)
            .finish()
    }
}

impl Default for MockAgentAdapter {
    fn default() -> Self {
        Self::new(MockAgentConfig::default())
    }
}

impl MockAgentAdapter {
    pub fn new(config: MockAgentConfig) -> Self {
        Self {
            config,
            callbacks: Arc::new(NoopMockCallbacks),
        }
    }

    pub fn with_callbacks(mut self, callbacks: Arc<dyn MockRuntimeCallbacks>) -> Self {
        self.callbacks = callbacks;
        self
    }

    async fn tick(&self) {
        if !self.config.step_delay.is_zero() {
            tokio::time::sleep(self.config.step_delay).await;
        }
    }
}

impl RuntimeAdapter for MockAgentAdapter {
    fn name(&self) -> &'static str {
        "mock-agent"
    }

    fn provider(&self) -> AgentProvider {
        AgentProvider::Mock
    }

    fn transport(&self) -> AgentTransport {
        AgentTransport::InProcess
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
            let step_id = ctx.step_id.clone();

            let _ = events
                .send(AdapterEvent::Started {
                    step_id: step_id.clone(),
                    provider: AgentProvider::Mock,
                    transport: AgentTransport::InProcess,
                })
                .await;

            self.callbacks
                .on_register(&ctx.workspace_id, &ctx.agent_id)
                .await?;
            let _ = events
                .send(AdapterEvent::Progress {
                    step_id: step_id.clone(),
                    percent: Some(15),
                    message: format!("agent {} registered", ctx.agent_id),
                })
                .await;

            self.tick().await;
            self.callbacks
                .on_claim(&ctx.task.id, &ctx.agent_id)
                .await?;
            let _ = events
                .send(AdapterEvent::Progress {
                    step_id: step_id.clone(),
                    percent: Some(35),
                    message: format!("claimed task {}", ctx.task.title),
                })
                .await;

            self.tick().await;
            let peers = self
                .callbacks
                .on_peer_discover(&ctx.task.id, &ctx.agent_id)
                .await?;
            let _ = events
                .send(AdapterEvent::Progress {
                    step_id: step_id.clone(),
                    percent: Some(55),
                    message: format!("discovered {} visible peer(s)", peers.len()),
                })
                .await;

            let discussion_msg = self.config.discussion_message.clone().unwrap_or_else(|| {
                format!(
                    "[mock:{}] starting work on '{}' (peers: {})",
                    ctx.agent_id,
                    ctx.task.title,
                    if peers.is_empty() {
                        "none".to_string()
                    } else {
                        peers.join(", ")
                    }
                )
            });
            self.callbacks
                .on_discussion_post(&ctx.task.id, &ctx.agent_id, &discussion_msg)
                .await?;
            let _ = events
                .send(AdapterEvent::Progress {
                    step_id: step_id.clone(),
                    percent: Some(75),
                    message: "posted bounded discussion update".to_string(),
                })
                .await;

            if let Some(err_msg) = &self.config.simulate_failure {
                let _ = events
                    .send(AdapterEvent::Failed {
                        step_id: step_id.clone(),
                        error: err_msg.clone(),
                    })
                    .await;
                return Err(LokiroError::Runtime(err_msg.clone()));
            }

            let mut changed_files = Vec::new();
            let file_write = self.config.file_write.clone().or_else(|| {
                ctx.metadata
                    .get("mock_write_file")
                    .and_then(|v| serde_json::from_value::<MockFileWrite>(v.clone()).ok())
            });

            if let Some(fw) = file_write {
                let rel = LeaseEvaluator::normalize_glob(&fw.relative_path)?;
                let target = write_relative_file(&ctx.working_dir, &rel, &fw.content).await?;
                changed_files.push(rel.clone());
                let _ = events
                    .send(AdapterEvent::Artifact {
                        step_id: step_id.clone(),
                        name: rel.clone(),
                        path: Some(target.to_string_lossy().into_owned()),
                        summary: format!("wrote {} bytes to {}", fw.content.len(), rel),
                    })
                    .await;
            }

            self.tick().await;
            let summary = self.config.handoff_summary.clone().unwrap_or_else(|| {
                format!(
                    "Mock agent '{}' completed task '{}' ({}) cleanly.",
                    ctx.agent_id, ctx.task.title, ctx.task.id
                )
            });

            let _ = events
                .send(AdapterEvent::OutputDelta {
                    step_id: step_id.clone(),
                    stream: "assistant".to_string(),
                    text: summary.clone(),
                })
                .await;

            self.callbacks
                .on_handoff(&ctx.task.id, &ctx.agent_id, &summary)
                .await?;
            let _ = events
                .send(AdapterEvent::Progress {
                    step_id: step_id.clone(),
                    percent: Some(100),
                    message: "handoff submitted".to_string(),
                })
                .await;

            let raw_output = Some(json!({
                "agent_id": ctx.agent_id,
                "task_id": ctx.task.id,
                "peers_discovered": peers,
                "changed_files": changed_files,
            }));

            let _ = events
                .send(AdapterEvent::Completed {
                    step_id: step_id.clone(),
                    summary: summary.clone(),
                    raw_output: raw_output.clone(),
                })
                .await;

            Ok(ExecutionOutcome {
                step_id,
                summary,
                changed_files,
                raw_output,
                completed_at: Utc::now(),
            })
        })
    }
}

async fn write_relative_file(
    working_dir: &Path,
    rel_path: &str,
    content: &str,
) -> LokiroResult<std::path::PathBuf> {
    let target = working_dir.join(rel_path);
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|err| {
            LokiroError::Runtime(format!(
                "failed creating parent directory {}: {err}",
                parent.display()
            ))
        })?;
    }
    tokio::fs::write(&target, content).await.map_err(|err| {
        LokiroError::Runtime(format!(
            "failed writing mock artifact {}: {err}",
            target.display()
        ))
    })?;
    Ok(target)
}
