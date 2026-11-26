use std::fs;
use std::path::Path;

use maestro_core::{AgentKind, ErrorCode, MaestroError, Result};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct FixtureManifest {
    #[serde(default)]
    pub fixture: Vec<FixtureEntry>,
}

impl FixtureManifest {
    pub fn get(&self, id: &str) -> Option<&FixtureEntry> {
        self.fixture.iter().find(|entry| entry.id == id)
    }

    pub fn entries(&self) -> &[FixtureEntry] {
        &self.fixture
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct FixtureEntry {
    pub id: String,
    pub stdout: String,
    #[serde(default)]
    pub stderr: Option<String>,
    pub agent: AgentKind,
    #[serde(default)]
    pub cli_version: Option<String>,
    #[serde(default)]
    pub requested_model: Option<String>,
    pub exit_code: i32,
    #[serde(default)]
    pub synthetic: bool,
    #[serde(default)]
    pub derived_from: Option<String>,
    #[serde(default)]
    pub changes: Option<String>,
}

pub fn load_manifest(root: &Path) -> Result<FixtureManifest> {
    let manifest_path = if root.is_file() {
        root.to_path_buf()
    } else {
        root.join("manifest.toml")
    };

    let raw = fs::read_to_string(&manifest_path).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "failed to read fixture manifest '{}': {err}",
                manifest_path.display()
            ),
        )
    })?;

    toml::from_str::<FixtureManifest>(&raw).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "failed to parse fixture manifest '{}': {err}",
                manifest_path.display()
            ),
        )
    })
}
