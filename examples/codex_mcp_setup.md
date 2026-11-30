# Codex & Antigravity MCP Setup for Lokiro

Lokiro connects external interactive agent sessions (`Codex`, `Antigravity IDE`, and CLI runners) using standard, ToS-compliant MCP transports (`Streamable HTTP` and `stdio`).

## 1. Start the Lokiro Control Plane

```bash
lokiro serve --port 7420 --db .lokiro/lokiro.db --web-dir web/dist
```

## 2. Register Lokiro with Codex CLI

Run the official Codex CLI registration command:

```bash
codex mcp add lokiro --url http://127.0.0.1:7420/mcp
```

Or use the stdio bridge when launching from a local workspace:

```bash
codex mcp add lokiro -- lokiro mcp-stdio --hub http://127.0.0.1:7420 --db .lokiro/lokiro.db
```

Verify registration:

```bash
codex mcp list
```

## 3. Configure Antigravity IDE (`.agents/mcp_config.json`)

Generate or safely merge `.agents/mcp_config.json` into your workspace:

```bash
lokiro init-connectors --workspace . --port 7420
```

This creates `.agents/mcp_config.json` matching [`examples/antigravity.mcp_config.json`](antigravity.mcp_config.json).

## 4. Recommended Agent Execution Flow

1. `agent_register` — register the session (`provider`, `transport`, `capabilities`)
2. `context_get_packet` — load pinned Master Context docs and upstream handoff slices
3. `task_list_ready` / `task_claim_next` — atomically claim a ready wave task
4. `lease_acquire` — acquire glob file leases when running in `shared_lock` mode
5. `peer_discover` & `discussion_post` — coordinate within compiled visibility bounds
6. `context_propose_patch` — propose Master Context updates for HITL review
7. `task_submit_handoff` — submit completion summary and unlock downstream waves
