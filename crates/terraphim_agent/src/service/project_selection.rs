use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use terraphim_config::{Config, ConfigBuilder, project::ProjectConfig};
use terraphim_persistence::{Error, Persistable, Result as StorageResult};
use terraphim_settings::DeviceSettings;
use terraphim_types::RoleName;

pub(super) struct RoleProject {
    config: ProjectConfig,
    /// The 1.x persistence key of this project's choice, read once to seed
    /// the shared selection store.
    key: String,
    /// sha256 of the canonical project directory: the project's key in the
    /// shared selection store (ADR-3756 revision 2).
    digest: String,
}

impl RoleProject {
    pub(super) fn discover() -> Option<Self> {
        let directory = terraphim_config::project::discover(None).ok()??;
        let config = ProjectConfig::load_from_dir(&directory)
            .or_else(|_| ProjectConfig::from_file(&directory.join("config.json")))
            .ok()?;
        if config.is_empty() && config.selected_role.is_none() {
            return None;
        }
        let canonical = directory.canonicalize().ok()?;
        let digest = Sha256::digest(canonical.as_os_str().as_encoded_bytes());
        Some(Self {
            config,
            key: format!("agent-project-selection-{digest:x}.json"),
            digest: format!("{digest:x}"),
        })
    }

    pub(super) fn merge(&self, config: &mut Config) {
        let builder =
            ConfigBuilder::from_config(config.clone(), DeviceSettings::new(), PathBuf::new());
        if let Ok(merged) = builder.merge_with(&self.config).build() {
            *config = merged;
        }
    }

    /// The project's choice comes from the shared selection store; a project
    /// with no choice there takes the choice a 1.x agent persisted (and copies
    /// it into the store once), else the project config's `selected_role`.
    pub(super) async fn apply_selection(&self, config: &mut Config) -> Result<()> {
        let shared = match super::shared_selection::project(&self.digest) {
            Ok(choice) => choice,
            Err(e) => {
                log::warn!("{e}; using the project's persisted selection");
                None
            }
        };
        let selected = match shared {
            Some(entry) => entry.map(|r| RoleName::new(&r)),
            None => {
                let mut record = ProjectSelection::new(self.key.clone());
                match record.load().await {
                    Ok(saved) => {
                        let seed = saved.selected_role.as_ref().map(|r| r.as_str());
                        if let Err(e) = super::shared_selection::set_project(&self.digest, seed) {
                            log::warn!(
                                "cannot copy the project selection into the shared selection: {e}"
                            );
                        }
                        saved.selected_role
                    }
                    Err(Error::NotFound(_)) => {
                        self.config.selected_role.as_deref().map(RoleName::new)
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        };
        if let Some(role) = selected.filter(|name| config.roles.contains_key(name)) {
            config.selected_role = role;
        }
        Ok(())
    }

    /// Records the project's choice in the shared selection store. A null
    /// selection follows the host selection after an explicit switch back.
    pub(super) async fn remember(&self, role: Option<RoleName>) -> Result<()> {
        super::shared_selection::set_project(&self.digest, role.as_ref().map(|r| r.as_str()))
    }
}

/// Only a choice is private to a project. Role definitions live in its original config.
#[derive(Serialize, Deserialize)]
struct ProjectSelection {
    key: String,
    selected_role: Option<RoleName>,
}

#[async_trait]
impl Persistable for ProjectSelection {
    fn new(key: String) -> Self {
        Self {
            key,
            selected_role: None,
        }
    }

    fn get_key(&self) -> String {
        self.key.clone()
    }

    async fn load(&mut self) -> StorageResult<Self> {
        let profile = self.storage().await?.fastest();
        self.load_from_profile(&self.key, &profile).await
    }

    async fn save(&self) -> StorageResult<()> {
        self.save_to_all().await
    }

    async fn save_to_one(&self, profile_name: &str) -> StorageResult<()> {
        self.save_to_profile(profile_name).await
    }
}
