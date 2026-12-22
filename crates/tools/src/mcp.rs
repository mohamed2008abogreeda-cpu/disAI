//! External MCP server configuration (off by default, PRD section 7.6).

use crate::policy::{ToolCategory, ToolRisk};
use crate::ToolDescriptor;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// External MCP server configuration; ships disabled (`enabled = false`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub id: String,
    pub endpoint: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_mcp_risk")]
    pub default_risk: ToolRisk,
    #[serde(default)]
    pub tools: Vec<McpToolSpec>,
}

const fn default_mcp_risk() -> ToolRisk {
    ToolRisk::Medium
}

/// Tool descriptor advertised by an MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolSpec {
    pub name: String,
    pub description: String,
    pub schema: Value,
    pub risk_override: Option<ToolRisk>,
}

impl McpServerConfig {
    #[must_use]
    pub fn disabled(id: impl Into<String>, endpoint: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            endpoint: endpoint.into(),
            enabled: false,
            default_risk: ToolRisk::Medium,
            tools: Vec::new(),
        }
    }

    /// Converts advertised specs into `ToolDescriptor`s when the server is enabled.
    #[must_use]
    pub fn exported_descriptors(&self) -> Vec<ToolDescriptor> {
        if !self.enabled {
            return Vec::new();
        }
        self.tools
            .iter()
            .map(|spec| ToolDescriptor {
                name: format!("mcp.{}.{}", self.id, spec.name),
                description: spec.description.clone(),
                schema: spec.schema.clone(),
                category: ToolCategory::Mcp,
                risk: spec.risk_override.unwrap_or(self.default_risk),
                required_capabilities: vec!["tools".to_owned()],
                required_discord_perms: Vec::new(),
                keywords: vec![spec.name.clone(), self.id.clone()],
            })
            .collect()
    }
}
