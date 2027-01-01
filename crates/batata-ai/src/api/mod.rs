//! HTTP API handlers for AI routes (MCP, A2A, Prompts, Skills, and AgentSpecs)

pub mod a2a;
pub(crate) mod admin_form;
pub mod agent;
pub mod agent_client;
pub mod agentspec;
pub mod capability;
pub mod mcp;
pub mod mcp_client;
pub(crate) mod mcp_detail;
pub mod pipeline;
pub mod prompt;
pub mod search;
pub mod skill;
pub mod skills_registry;
