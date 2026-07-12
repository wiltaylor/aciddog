use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VaultScope {
    Global,
    Workspace,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Read,
    Write,
}

impl Access {
    pub fn can_write(&self) -> bool {
        matches!(self, Self::Write)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultMeta {
    pub id: String,
    pub name: String,
    pub scope: VaultScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub path: String,
}

impl VaultMeta {
    pub fn selector(&self) -> String {
        match self.scope {
            VaultScope::Global => format!("global/{}", self.name),
            VaultScope::Workspace => format!("workspace/{}", self.name),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Grant {
    pub vault_id: String,
    pub access: Access,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Capability {
    pub token: String,
    pub agent: String,
    pub workspace: String,
    pub grants: Vec<Grant>,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    pub name: String,
    pub content: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Link {
    pub source: String,
    pub target: String,
    pub relation: String,
}
