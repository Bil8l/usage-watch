pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod copilot;
pub mod cursor;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredLocalAccount {
    pub provider_type: String,
    pub account_key: String,
    pub email: Option<String>,
    pub label: String,
    pub source_label: String,
}
