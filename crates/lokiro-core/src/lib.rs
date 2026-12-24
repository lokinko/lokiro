//! Core domain models, Master Context slicing, DAG workflow compiler, and policy engine for Lokiro.

pub mod compiler;
pub mod context;
pub mod dialogue;
pub mod model;
pub mod policy;
pub mod priority;
pub mod schedule;
pub mod telemetry;
pub mod todo;
pub mod utils;
pub mod workspace_path;

pub use compiler::{ compile_workflow, compile_workflow_with_docs, normalize_scope_pattern, scopes_overlap };
pub use context::{
    AncestorContextSlice, ContextPacket, ContextSectionTokens, DEFAULT_CONTEXT_TOKEN_BUDGET, SiblingTaskSlice, UpstreamHandoffSlice, build_context_packet, derive_prompt_cache_key, estimate_tokens, render_layered_context_sections, sanitize_context_summary,
    score_doc_relevance, select_relevant_doc_ids, short_sha256, truncate_text_bounded, truncate_to_token_budget,
};
pub use dialogue::*;
pub use model::*;
pub use policy::{ allowed_channels, allowed_peers, can_access_channel, can_direct_message, can_discover, can_post_message, remaining_budget, visibility_entry };
pub use priority::*;
pub use schedule::*;
pub use telemetry::*;
pub use todo::*;
pub use utils::{ read_first_nonempty_json_str, read_nonempty_json_str, sha256_hex, short_id, truncate_chars, truncate_utf8_bytes };
pub use workspace_path::{ default_workspace_name_from_path, normalize_workspace_root_path, workspace_path_key };
