use anyhow::Result;
mod domain;
pub use domain::DomainConnectivity;
mod project_selection;
mod shared_selection;
use project_selection::RoleProject;
use std::sync::Arc;
use terraphim_config::{Config, ConfigBuilder, ConfigId, ConfigState};
use terraphim_persistence::Persistable;
use terraphim_service::TerraphimService;
#[cfg(feature = "llm")]
use terraphim_service::llm::{ChatOptions, build_llm_from_role};
use terraphim_settings::{DeviceSettings, Error as DeviceSettingsError};
use terraphim_types::{Document, Layer, NormalizedTermValue, RoleName, SearchQuery, Thesaurus};
use tokio::sync::Mutex;

#[derive(Clone)]
pub struct TuiService {
    config_state: ConfigState,
    service: Arc<Mutex<TerraphimService>>,
}

impl TuiService {
    /// Initialize a new TUI service with embedded configuration.
    ///
    /// Config loading priority:
    /// 1. `config_path` (--config CLI flag) -- always loads from JSON, no persistence
    /// 2. `role_config` in settings.toml -- bootstrap-then-persistence (first run loads
    ///    JSON and saves to persistence; subsequent runs use persistence so CLI changes stick)
    /// 3. Persistence layer (SQLite)
    /// 4. Embedded defaults (hardcoded roles)
    ///
    /// If `no_project_config` is false, project-level `.terraphim/config.json` is discovered
    /// and merged on top of the loaded configuration.
    pub async fn new(config_path: Option<String>, no_project_config: bool) -> Result<Self> {
        let config = Self::load_config(config_path, no_project_config).await?;
        Self::from_config(config).await
    }

    /// Load the effective configuration without building a `ConfigState`.
    ///
    /// `ConfigState::new` builds the thesaurus and rolegraph, which profiling showed to be
    /// ~63% of CLI startup (it parses a full markdown AST per knowledge-graph file, twice).
    /// Commands that only read configuration -- `config show`, `roles list` -- do not need
    /// any of that, so they load the config through here and skip it. Refs #120.
    ///
    /// Resolution order is identical to `new`; only the `ConfigState` build is omitted.
    pub async fn load_config(
        config_path: Option<String>,
        no_project_config: bool,
    ) -> Result<Config> {
        let project = (!no_project_config).then(RoleProject::discover).flatten();
        let personal = config_path.is_none();
        let mut config = Self::load_personal_config(config_path, project.as_ref()).await?;
        if personal {
            Self::apply_shared_selection(&mut config);
        }
        if let Some(project) = project {
            project.merge(&mut config);
            if personal {
                project.apply_selection(&mut config).await?;
            }
        }
        Ok(config)
    }

    /// The host's role selection is shared with the other Terraphim processes
    /// through the selection store (ADR-3756 revision 2). It overrides the
    /// role stored in the persisted configuration when it names one of its
    /// roles. A missing selection is seeded once from the persisted
    /// configuration's role. An unreadable or unwritable selection is logged
    /// and skipped, so it never stops the agent from starting; writing a
    /// selection reports it as an error.
    fn apply_shared_selection(config: &mut Config) {
        match shared_selection::role() {
            Ok(Some(role)) => {
                let role = RoleName::new(&role);
                if config.roles.contains_key(&role) {
                    config.selected_role = role;
                } else {
                    log::warn!(
                        "the shared selection names role `{role}`, which this configuration does not define; keeping `{}`",
                        config.selected_role
                    );
                }
            }
            Ok(None) => {
                if let Err(e) = shared_selection::set_role(config.selected_role.as_str()) {
                    log::warn!("cannot seed the shared role selection: {e}");
                }
            }
            Err(e) => log::warn!("{e}; using the configuration's selected role"),
        }
    }

    async fn load_personal_config(
        config_path: Option<String>,
        project: Option<&RoleProject>,
    ) -> Result<Config> {
        // Initialize logging. We install the agent's own filtered logger
        // (rather than `terraphim_service::logging`) so that the benign
        // thesaurus-not-found `ERROR` logged by `ensure_thesaurus_loaded`
        // is suppressed while every other line is preserved. See
        // `crate::logging` and terraphim/terraphim-clients#48.
        crate::logging::init_logging();

        log::info!("Initializing TUI service");

        // Priority 1: --config CLI flag (always loads from JSON, no persistence check)
        if let Some(ref path) = config_path {
            log::info!("Loading config from --config flag: '{}'", path);
            match Config::load_from_json_file(path) {
                Ok(config) => return Ok(config),
                Err(e) => {
                    return Err(anyhow::anyhow!(
                        "Failed to load config from '{}': {:?}",
                        path,
                        e
                    ));
                }
            }
        }

        // Load device settings, falling back to embedded defaults when running in sandboxes/tests
        let device_settings = match DeviceSettings::load_from_env_and_file(None) {
            Ok(settings) => settings,
            Err(DeviceSettingsError::IoError(err))
                if err.kind() == std::io::ErrorKind::NotFound =>
            {
                log::warn!(
                    "Device settings not found ({}); using embedded defaults",
                    err
                );
                DeviceSettings::default_embedded()
            }
            Err(err) => {
                log::error!("Failed to load device settings: {err:?}");
                return Err(err.into());
            }
        };
        // At info, as terraphim_persistence logged it when it opened storage
        // eagerly: storage is lazy from 3.0.0 and may not open at all.
        log::info!("Loaded settings: {:?}", device_settings);

        // Priority 2: role_config in settings.toml (bootstrap-then-persistence)
        if let Some(ref role_config_path) = device_settings.role_config {
            log::info!("Found role_config in settings.toml: '{}'", role_config_path);
            return Self::load_config_with_role_config(role_config_path, &device_settings, project)
                .await;
        }

        // Priority 3 & 4: Persistence -> embedded defaults (existing behavior)
        log::debug!("No role_config specified, using persistence/embedded defaults");
        let config = match ConfigBuilder::new_with_id(ConfigId::Embedded).build() {
            Ok(mut config) => match config.load().await {
                Ok(config) => {
                    log::debug!("Loaded existing embedded configuration from persistence");
                    config
                }
                Err(_) => {
                    log::debug!("No saved config found, using default embedded");
                    return Self::load_config_embedded_defaults();
                }
            },
            Err(e) => {
                log::warn!("Failed to build config: {:?}, using default", e);
                return Self::load_config_embedded_defaults();
            }
        };

        Ok(config)
    }

    /// Load config using bootstrap-then-persistence strategy.
    ///
    /// Tries persistence first (preserves runtime changes). If no persisted config,
    /// loads from the JSON file (bootstrap) and the config will be saved to persistence
    /// on next `save_config()` call.
    async fn load_config_with_role_config(
        role_config_path: &str,
        device_settings: &DeviceSettings,
        project: Option<&RoleProject>,
    ) -> Result<Config> {
        // Try persistence first (preserves runtime changes like `config set`)
        if let Ok(mut empty_config) = ConfigBuilder::new_with_id(ConfigId::Embedded).build()
            && let Ok(persisted) = empty_config.load().await
            && !persisted.roles.is_empty()
        {
            log::info!(
                "Loaded {} role(s) from persistence (role_config bootstrap already done)",
                persisted.roles.len()
            );
            return Ok(persisted);
        }

        // No persisted config -- bootstrap from JSON file
        log::info!(
            "No persisted config found, bootstrapping from role_config: '{}'",
            role_config_path
        );
        match Config::load_from_json_file(role_config_path) {
            Ok(mut config) => {
                // Apply default_role override from settings.toml
                if let Some(ref default_role) = device_settings.default_role {
                    let role_name = RoleName::new(default_role);
                    if config.roles.contains_key(&role_name) {
                        log::info!(
                            "Setting selected role to '{}' from settings.toml default_role",
                            default_role
                        );
                        config.selected_role = role_name.clone();
                        config.default_role = role_name;
                    } else {
                        log::warn!(
                            "default_role '{}' not found in role_config; available: {:?}",
                            default_role,
                            config
                                .roles
                                .keys()
                                .map(|k| k.to_string())
                                .collect::<Vec<_>>()
                        );
                    }
                }

                // Older agents saved the effective (project-merged) config under its input
                // ID. Compare both forms, but write only the unmerged personal profile.
                if config.id != ConfigId::Embedded {
                    let mut effective = config.clone();
                    if let Some(project) = project {
                        project.merge(&mut effective);
                    }
                    if let Some(selected) =
                        Self::legacy_bootstrap_selection(&config, &effective).await
                    {
                        if config.roles.contains_key(&selected) {
                            config.selected_role = selected;
                        } else if let Some(project) = project {
                            project.remember(Some(selected)).await?;
                        }
                    }
                    config.id = ConfigId::Embedded;
                }

                if let Err(e) = config.save().await {
                    log::warn!("Failed to save bootstrapped config to persistence: {:?}", e);
                }

                Ok(config)
            }
            Err(e) => {
                log::error!(
                    "Failed to load role_config '{}': {:?}. Falling back to embedded defaults.",
                    role_config_path,
                    e
                );
                Self::load_config_embedded_defaults()
            }
        }
    }

    /// Recover only the selected role from a previous bootstrap saved under its input ID.
    /// The normal Persistable loader can delete incompatible records. Use read-only access
    /// here because the legacy key may belong to a separate Server or Desktop installation.
    async fn legacy_bootstrap_selection(
        bootstrap: &Config,
        effective: &Config,
    ) -> Option<RoleName> {
        let storage = bootstrap.storage().await.ok()?;
        let key = bootstrap.get_key();
        // Fastest profile first, ties by name: the order the old code sorted
        // the operators into.
        for (_, store, _) in storage.profiles() {
            let Ok(bytes) = store.read(&key).await else {
                continue;
            };
            // 3.0 stores values as written: there is no compression to undo
            // (terraphim-store-migrate decompressed any 1.x value).
            let Ok(legacy) = serde_json::from_slice::<Config>(&bytes) else {
                continue;
            };
            // All fields other than the selection must identify the same bootstrap.
            let Config {
                id,
                roles,
                default_role,
                global_shortcut,
                selected_role,
            } = legacy;
            let matches_profile = |candidate: &Config| {
                id == candidate.id
                    && roles == candidate.roles
                    && default_role == candidate.default_role
                    && global_shortcut == candidate.global_shortcut
            };
            return (roles.contains_key(&selected_role)
                && (matches_profile(bootstrap) || matches_profile(effective)))
            .then_some(selected_role);
        }
        None
    }

    /// Initialize service strictly from the embedded default configuration.
    ///
    /// This constructor avoids touching host-specific config/state and is used by tests.
    // Reachable only from the lib target: `tests/tui_service_tests.rs` uses it, the binary
    // no longer does since the embedded-defaults fallback now goes through
    // `load_config_embedded_defaults`. Refs #120.
    pub async fn new_with_embedded_defaults(no_project_config: bool) -> Result<Self> {
        let mut config = Self::load_config_embedded_defaults()?;
        if !no_project_config && let Some(project) = RoleProject::discover() {
            project.merge(&mut config);
        }
        Self::from_config(config).await
    }

    /// Embedded defaults as a plain `Config`, without building a `ConfigState`. Refs #120.
    fn load_config_embedded_defaults() -> Result<Config> {
        let mut config = ConfigBuilder::new_with_id(ConfigId::Embedded)
            .build_default_embedded()
            .build()?;
        // The registry builder still puts the model in flattened extras, which would
        // serialise a second llm_model key and invalidate the saved configuration. Its
        // LLM builder gives that legacy extra precedence over the typed field.
        for role in config.roles.values_mut() {
            if let Some(serde_json::Value::String(model)) = role.extra.remove("llm_model") {
                role.llm_model = Some(model.clone());
                // The fallback Ollama client reads this provider-specific setting.
                role.extra
                    .insert("ollama_model".into(), serde_json::Value::String(model));
            }
        }
        Ok(config)
    }

    /// Selected role, read straight from a `Config`.
    ///
    /// These three mirror the `ConfigState` helpers in `terraphim_command_runtime`, which lock
    /// and read the same fields. They live here rather than in that crate because
    /// `packaged_install_graph_regression` builds terraphim_agent from a packaged tarball, where
    /// `terraphim_command_runtime` resolves from the registry -- adding functions there would
    /// make this crate depend on unpublished API. Refs #120.
    pub fn selected_role_of(config: &Config) -> RoleName {
        config.selected_role.clone()
    }

    /// Build a service that loads only the requested role's thesaurus.
    ///
    /// `new` builds a `ConfigState` covering every configured role -- a
    /// thesaurus and a rolegraph each, which profiling put at ~63% of CLI
    /// startup (Refs #120). Commands that need exactly one role's thesaurus
    /// (`memory retrieve`, which agents invoke in a loop) would otherwise pay
    /// for every role's graph and query none of them (Refs #206).
    ///
    /// This resolves the role from the plain config (exact name, then
    /// shortname case-insensitively -- the same order as
    /// [`TuiService::resolve_role`]), strips the config to that one role, and
    /// builds the service from it. Returns the service and the resolved role.
    pub async fn new_for_single_role(
        config_path: Option<String>,
        role: Option<&str>,
    ) -> Result<(Self, RoleName)> {
        let config = Self::load_config(config_path, false).await?;
        let role_name = match role {
            Some(query) => config
                .roles
                .iter()
                .find(|(name, r)| {
                    name.as_str() == query
                        || r.shortname
                            .as_deref()
                            .map(|s| s.eq_ignore_ascii_case(query))
                            .unwrap_or(false)
                })
                .map(|(name, _)| name.clone())
                .ok_or_else(|| anyhow::anyhow!("Role '{}' not found in config", query))?,
            None => Self::selected_role_of(&config),
        };
        let mut single_role_config = config.clone();
        single_role_config
            .roles
            .retain(|name, _| name == &role_name);
        single_role_config.selected_role = role_name.clone();
        let service = Self::from_config(single_role_config).await?;
        Ok((service, role_name))
    }

    /// See [`TuiService::selected_role_of`].
    pub fn roles_with_info_of(config: &Config) -> Vec<(String, Option<String>)> {
        config
            .roles
            .iter()
            .map(|(name, role)| (name.to_string(), role.shortname.clone()))
            .collect()
    }

    async fn from_config(mut config: Config) -> Result<Self> {
        let config_state = ConfigState::new(&mut config).await?;
        let service = TerraphimService::new(config_state.clone());

        Ok(Self {
            config_state,
            service: Arc::new(Mutex::new(service)),
        })
    }

    /// Get the current configuration
    pub async fn get_config(&self) -> terraphim_config::Config {
        terraphim_command_runtime::get_config(&self.config_state).await
    }

    /// Get the current selected role
    pub async fn get_selected_role(&self) -> RoleName {
        terraphim_command_runtime::get_selected_role(&self.config_state).await
    }

    /// Update the selected role
    pub async fn update_selected_role(
        &self,
        role_name: RoleName,
    ) -> Result<terraphim_config::Config> {
        let service = self.service.lock().await;
        Ok(service.update_selected_role(role_name).await?)
    }

    /// Persist an offline CLI selection without promoting the project's role definitions.
    ///
    /// The personal selection is written to the shared selection store only:
    /// it is no longer saved by rewriting the whole persisted configuration,
    /// which lost concurrent edits of its other fields (ADR-3756 revision 2,
    /// decision Q2). A configuration given by path keeps its own selection.
    pub async fn persist_cli_selection(&self, role: RoleName, personal: bool) -> Result<()> {
        if personal && let Some(project) = RoleProject::discover() {
            anyhow::ensure!(
                self.get_config().await.roles.contains_key(&role),
                "Role `{role}` not found in config"
            );
            let config = Self::load_personal_config(None, None).await?;
            if config.roles.contains_key(&role) {
                shared_selection::set_role(role.as_str())?;
                project.remember(None).await?;
            } else {
                project.remember(Some(role)).await?;
            }
            return Ok(());
        }
        self.update_selected_role(role.clone()).await?;
        if personal {
            shared_selection::set_role(role.as_str())?;
        } else {
            self.save_config().await?;
        }
        Ok(())
    }

    /// List all available roles with their shortnames
    pub async fn list_roles_with_info(&self) -> Vec<(String, Option<String>)> {
        terraphim_command_runtime::list_roles_with_info(&self.config_state).await
    }

    /// Find a role by name or shortname (case-insensitive)
    pub async fn find_role_by_name_or_shortname(&self, query: &str) -> Option<RoleName> {
        terraphim_command_runtime::find_role_by_name_or_shortname(&self.config_state, query).await
    }

    /// Resolve a role string (name or shortname) to a RoleName.
    /// If `role` is None, returns the currently selected role.
    /// If `role` is Some, resolves by exact name first, then shortname (case-insensitive).
    pub async fn resolve_role(&self, role: Option<&str>) -> Result<RoleName> {
        match role {
            Some(r) => self
                .find_role_by_name_or_shortname(r)
                .await
                .ok_or_else(|| anyhow::anyhow!("Role '{}' not found in config", r)),
            None => Ok(self.get_selected_role().await),
        }
    }

    /// Resolve an explicit role or auto-route based on the query.
    ///
    /// If `role` is `Some`, behaves exactly like [`Self::resolve_role`] and returns
    /// `(role_name, None)`. If `role` is `None`, scores every configured role's
    /// rolegraph against `query` via
    /// [`terraphim_service::auto_route::auto_select_role`] and returns
    /// `(picked_role, Some(routing_result))` so callers can emit an explainability
    /// line. The routing decision is never persisted.
    ///
    /// `selected_role` passed to `auto_select_role` is normalised: persisted
    /// `selected_role` is treated as `None` when it does not exist in `config.roles`.
    pub async fn resolve_or_auto_route(
        &self,
        role: Option<&str>,
        query: &str,
    ) -> Result<(
        RoleName,
        Option<terraphim_service::auto_route::AutoRouteResult>,
    )> {
        if let Some(r) = role {
            let resolved = self
                .find_role_by_name_or_shortname(r)
                .await
                .ok_or_else(|| anyhow::anyhow!("Role '{}' not found in config", r))?;
            return Ok((resolved, None));
        }

        // Auto-route. Snapshot the live config (the helper needs Role.haystacks)
        // and normalise selected_role against config.roles before passing it.
        // The router scores against each role's thesaurus-driven Aho-Corasick
        // automaton (built unconditionally by `RoleGraph::new_sync`), so no
        // pre-warm is required -- routing works cold. The previous
        // `ensure_thesaurus_loaded` loop here was redundant once #617 landed
        // and is removed to avoid serialising routing behind the service mutex.
        let config = self.get_config().await;

        let selected = self.get_selected_role().await;
        let selected_normalised = if config.roles.contains_key(&selected) {
            Some(selected)
        } else {
            None
        };
        let ctx = terraphim_service::auto_route::AutoRouteContext::from_env(selected_normalised);
        let result = terraphim_service::auto_route::auto_select_role(
            query,
            &config,
            &self.config_state,
            &ctx,
        )
        .await;
        Ok((result.role.clone(), Some(result)))
    }

    /// Search documents with a specific role
    pub async fn search_with_role(
        &self,
        search_term: &str,
        role: &RoleName,
        limit: Option<usize>,
    ) -> Result<Vec<Document>> {
        let query = SearchQuery {
            search_term: NormalizedTermValue::from(search_term),
            search_terms: None,
            operator: None,
            skip: Some(0),
            limit,
            role: Some(role.clone()),
            layer: Layer::default(),
            include_pinned: false,
            min_quality: None,
        };

        let mut service = self.service.lock().await;
        Ok(service.search(&query).await?)
    }

    /// Search documents using a complete SearchQuery (supports logical operators)
    ///
    /// Quality filtering via `query.min_quality` is applied by the underlying service.
    pub async fn search_with_query(&self, query: &SearchQuery) -> Result<Vec<Document>> {
        let mut service = self.service.lock().await;
        Ok(service.search(query).await?)
    }

    /// Get thesaurus for a specific role
    pub async fn get_thesaurus(&self, role_name: &RoleName) -> Result<Thesaurus> {
        let mut service = self.service.lock().await;
        Ok(service.ensure_thesaurus_loaded(role_name).await?)
    }

    /// Get the role graph top-k concepts for a specific role
    ///
    /// Returns the top-k concepts sorted by rank (number of co-occurrences) in descending order.
    pub async fn get_role_graph_top_k(
        &self,
        role_name: &RoleName,
        top_k: usize,
    ) -> Result<Vec<String>> {
        log::info!("Getting top {} concepts for role {}", top_k, role_name);

        // Get the role graph for this role
        if let Some(rolegraph_sync) = self.config_state.roles.get(role_name) {
            let rolegraph = rolegraph_sync.lock().await;

            // Get nodes and sort by rank (descending)
            let mut nodes: Vec<_> = rolegraph.nodes_map().iter().collect();
            #[allow(clippy::unnecessary_sort_by)]
            nodes.sort_by(|a, b| b.1.rank.cmp(&a.1.rank));

            // Map node IDs to term names and collect top-k
            let top_concepts: Vec<String> = nodes
                .into_iter()
                .take(top_k)
                .filter_map(|(node_id, _node)| {
                    rolegraph
                        .ac_reverse_nterm
                        .get(node_id)
                        .map(|term| term.to_string())
                })
                .collect();

            log::debug!(
                "Found {} concepts for role {} (requested {})",
                top_concepts.len(),
                role_name,
                top_k
            );
            Ok(top_concepts)
        } else {
            log::warn!("Role graph not found for role {}", role_name);
            Ok(Vec::new())
        }
    }

    /// Get the pinned concepts for a specific role
    ///
    /// Returns only the concepts that are marked as pinned in the role graph.
    pub async fn get_role_graph_pinned(&self, role_name: &RoleName) -> Result<Vec<String>> {
        log::info!("Getting pinned concepts for role {}", role_name);

        if let Some(rolegraph_sync) = self.config_state.roles.get(role_name) {
            let rolegraph = rolegraph_sync.lock().await;
            let pinned_ids: std::collections::HashSet<u64> =
                rolegraph.get_pinned_node_ids().iter().copied().collect();

            let pinned_concepts: Vec<String> = rolegraph
                .nodes_map()
                .keys()
                .filter(|node_id| pinned_ids.contains(node_id))
                .filter_map(|node_id| {
                    rolegraph
                        .ac_reverse_nterm
                        .get(node_id)
                        .map(|term| term.to_string())
                })
                .collect();

            log::debug!(
                "Found {} pinned concepts for role {}",
                pinned_concepts.len(),
                role_name
            );
            Ok(pinned_concepts)
        } else {
            log::warn!("Role graph not found for role {}", role_name);
            Ok(Vec::new())
        }
    }

    /// Generate chat response using LLM
    #[cfg(feature = "llm")]
    pub async fn chat(
        &self,
        role_name: &RoleName,
        prompt: &str,
        _model: Option<String>,
    ) -> Result<String> {
        // Get the role configuration
        let config = self.config_state.config.lock().await;
        let role = config
            .roles
            .get(role_name)
            .ok_or_else(|| anyhow::anyhow!("Role '{}' not found in configuration", role_name))?;

        // Build LLM client from role configuration
        let llm_client = build_llm_from_role(role).ok_or_else(|| {
            anyhow::anyhow!(
                "No LLM configured for role '{}'. Add llm_provider, ollama_model, or llm_model to role's extra config.",
                role_name
            )
        })?;

        log::info!(
            "Using LLM provider: {} for role: {}",
            llm_client.name(),
            role_name
        );

        // Build chat messages
        let messages = vec![serde_json::json!({
            "role": "user",
            "content": prompt
        })];

        // Configure chat options
        let opts = ChatOptions {
            max_tokens: Some(1024),
            temperature: Some(0.7),
        };

        // Call the LLM
        let response = llm_client
            .chat_completion(messages, opts)
            .await
            .map_err(|e| anyhow::anyhow!("LLM chat error: {}", e))?;

        Ok(response)
    }

    /// Extract paragraphs from text using thesaurus
    pub async fn extract_paragraphs(
        &self,
        role_name: &RoleName,
        text: &str,
        exclude_term: bool,
    ) -> Result<Vec<(String, String)>> {
        // Get thesaurus for the role
        let thesaurus = self.get_thesaurus(role_name).await?;

        // Use automata to extract paragraphs
        let results = terraphim_automata::matcher::extract_paragraphs_from_automata(
            text,
            &thesaurus,
            !exclude_term, // include_term is opposite of exclude_term
        )?;

        // Drop sub-word matches and label with the surface form actually present.
        Ok(refine_extracted_paragraphs(text, results))
    }

    /// Perform autocomplete search using thesaurus for a role
    #[cfg_attr(not(feature = "repl-mcp"), allow(dead_code))]
    pub async fn autocomplete(
        &self,
        role_name: &RoleName,
        query: &str,
        limit: Option<usize>,
    ) -> Result<Vec<terraphim_automata::AutocompleteResult>> {
        // Get thesaurus for the role
        let thesaurus = self.get_thesaurus(role_name).await?;

        // Build autocomplete index
        let config = Some(terraphim_automata::AutocompleteConfig {
            max_results: limit.unwrap_or(10),
            min_prefix_length: 1,
            case_sensitive: false,
        });

        let index = terraphim_automata::build_autocomplete_index(thesaurus, config)?;

        // Perform search
        Ok(terraphim_automata::autocomplete_search(
            &index, query, limit,
        )?)
    }

    /// Find matches in text using thesaurus
    pub async fn find_matches(
        &self,
        role_name: &RoleName,
        text: &str,
    ) -> Result<Vec<terraphim_automata::Matched>> {
        // Get thesaurus for the role
        let thesaurus = self.get_thesaurus(role_name).await?;

        // Find matches
        Ok(terraphim_automata::find_matches(text, &thesaurus, true)?)
    }

    /// Replace matches in text with links using thesaurus
    #[cfg_attr(not(feature = "repl-mcp"), allow(dead_code))]
    pub async fn replace_matches(
        &self,
        role_name: &RoleName,
        text: &str,
        link_type: terraphim_automata::LinkType,
    ) -> Result<String> {
        // Get thesaurus for the role
        let thesaurus = self.get_thesaurus(role_name).await?;

        // Replace matches
        let result = terraphim_automata::replace_matches(text, &thesaurus, link_type)?;
        Ok(String::from_utf8(result).unwrap_or_else(|_| text.to_string()))
    }

    /// Summarize content using available AI services
    #[cfg(feature = "llm")]
    pub async fn summarize(&self, role_name: &RoleName, content: &str) -> Result<String> {
        // For now, use the chat method with a summarization prompt
        let prompt = format!("Please summarize the following content:\n\n{}", content);
        self.chat(role_name, &prompt, None).await
    }

    /// Save configuration changes
    pub async fn save_config(&self) -> Result<()> {
        let config = self.config_state.config.lock().await;
        config.save().await?;
        Ok(())
    }

    /// Reload configuration from a JSON file and save to persistence.
    ///
    /// Used by `config reload` to re-read the role_config JSON file.
    pub async fn reload_from_json(&self, path: &str) -> Result<usize> {
        let mut new_config = Config::load_from_json_file(path)?;
        new_config.id = ConfigId::Embedded;
        let role_count = new_config.roles.len();
        // A reload takes the selection from the file too, and the host's
        // shared selection follows it (ADR-3756 revision 2).
        let selected = new_config.selected_role.as_str().to_string();

        // Update in-memory config
        {
            let mut config = self.config_state.config.lock().await;
            *config = new_config;
        }

        // Save to persistence
        self.save_config().await?;
        shared_selection::set_role(&selected)?;

        Ok(role_count)
    }

    /// Check if all matched terms in text are connected by a single path in the knowledge graph
    pub async fn check_connectivity(
        &self,
        role_name: &RoleName,
        text: &str,
    ) -> Result<ConnectivityResult> {
        // Get the RoleGraphSync from config_state.roles
        let rolegraph_sync = self
            .config_state
            .roles
            .get(role_name)
            .ok_or_else(|| anyhow::anyhow!("RoleGraph not loaded for role '{}'", role_name))?;

        // Lock the RoleGraph and check connectivity
        let rolegraph = rolegraph_sync.lock().await;

        // Find matched terms for reporting
        let matched_node_ids = rolegraph.find_matching_node_ids(text);

        if matched_node_ids.is_empty() {
            return Ok(ConnectivityResult {
                connected: true, // Trivially connected if no terms
                matched_terms: vec![],
                message: format!(
                    "No terms from role '{}' knowledge graph found in the provided text.",
                    role_name
                ),
            });
        }

        // Get term names for the matched node IDs
        let matched_terms: Vec<String> = matched_node_ids
            .iter()
            .filter_map(|node_id| {
                rolegraph
                    .ac_reverse_nterm
                    .get(node_id)
                    .map(|nterm| nterm.to_string())
            })
            .collect();

        // Check actual graph connectivity
        let is_connected = rolegraph.is_all_terms_connected_by_path(text);

        let message = if is_connected {
            "All matched terms are connected by a single path in the knowledge graph.".to_string()
        } else {
            "The matched terms are NOT all connected by a single path.".to_string()
        };

        Ok(ConnectivityResult {
            connected: is_connected,
            matched_terms,
            message,
        })
    }

    /// Perform fuzzy autocomplete search
    pub async fn fuzzy_suggest(
        &self,
        role_name: &RoleName,
        query: &str,
        threshold: f64,
        limit: Option<usize>,
    ) -> Result<Vec<FuzzySuggestion>> {
        // Get thesaurus for the role
        let thesaurus = self.get_thesaurus(role_name).await?;

        // Build autocomplete index
        let config = Some(terraphim_automata::AutocompleteConfig {
            max_results: limit.unwrap_or(10),
            min_prefix_length: 1,
            case_sensitive: false,
        });

        let index = terraphim_automata::build_autocomplete_index(thesaurus, config)?;

        // Perform fuzzy search
        let results =
            terraphim_automata::fuzzy_autocomplete_search(&index, query, threshold, limit)?;

        // Convert to FuzzySuggestion
        Ok(results
            .into_iter()
            .map(|r| FuzzySuggestion {
                term: r.term,
                similarity: r.score,
            })
            .collect())
    }

    /// Validate text against a named checklist
    pub async fn validate_checklist(
        &self,
        role_name: &RoleName,
        checklist_name: &str,
        text: &str,
    ) -> Result<ChecklistResult> {
        let checklist = crate::checklists::get(checklist_name).ok_or_else(|| {
            anyhow::anyhow!(
                "Unknown checklist '{}'. Available: {:?}",
                checklist_name,
                crate::checklists::names()
            )
        })?;

        let matches = self.find_matches(role_name, text).await?;
        let matched_terms: std::collections::HashSet<String> =
            matches.iter().map(|m| m.term.to_lowercase()).collect();

        // Two admissible proofs that a category is addressed, because one is not enough:
        // the graph only carries a pattern for 7 of the 28 shipped terms, and matching is
        // leftmost-longest, so a text can match a *fragment* of a term ("check" inside
        // "security check") that never equals the term itself.
        //   1. a thesaurus pattern equal to one of the category's terms matched, or
        //   2. one of the category's terms appears in the text as a whole-word phrase.
        // Without (2) "Ran a security check on the endpoint." scores 0/5 for a checklist
        // that lists `security check`, which is what issue #475 reported.
        let thesaurus = self.get_thesaurus(role_name).await?;
        let patterns: std::collections::HashSet<String> = thesaurus
            .keys()
            .map(|k| k.as_str().to_lowercase())
            .collect();

        let mut satisfied = Vec::new();
        let mut missing = Vec::new();
        let mut evidence = std::collections::BTreeMap::new();
        let mut no_concept_backing = Vec::new();

        for category in &checklist.categories {
            if !category.terms.iter().any(|t| patterns.contains(t)) {
                no_concept_backing.push(category.name.clone());
            }

            if let Some(term) = category.terms.iter().find(|t| matched_terms.contains(*t)) {
                evidence.insert(category.name.clone(), format!("concept:{term}"));
                satisfied.push(category.name.clone());
            } else if let Some(term) = category
                .terms
                .iter()
                .find(|t| crate::checklists::contains_phrase(text, t))
            {
                evidence.insert(category.name.clone(), format!("phrase:{term}"));
                satisfied.push(category.name.clone());
            } else {
                missing.push(category.name.clone());
            }
        }

        // `unreachable` is a claim about credit, so it is computed after the proofs and
        // can only ever name a category that nothing credited. Graph coverage is a
        // separate question — `no_concept_backing` — because a category can lack a
        // thesaurus pattern and still be reached by a literal mention. Reporting one as
        // the other made the JSON say both "satisfied" and "unreachable" about the same
        // category (terraphim-clients#512).
        let unreachable: Vec<String> = missing
            .iter()
            .filter(|name| no_concept_backing.contains(name))
            .cloned()
            .collect();

        let total_items = satisfied.len() + missing.len();
        Ok(ChecklistResult {
            checklist_name: checklist.name.clone(),
            passed: missing.is_empty(),
            total_items,
            satisfied,
            missing,
            evidence,
            unreachable,
            no_concept_backing,
        })
    }

    /// Add a new role to the configuration
    ///
    /// This adds the role to the existing config and saves it.
    /// If a role with the same name exists, it will be replaced.
    pub async fn add_role(&self, role: terraphim_config::Role) -> Result<()> {
        {
            let mut config = self.config_state.config.lock().await;
            let role_name = role.name.clone();
            config.roles.insert(role_name.clone(), role);
            log::info!("Added role '{}' to configuration", role_name);
        }
        self.save_config().await?;
        Ok(())
    }

    /// Set the configuration to use a single role
    ///
    /// This replaces the current config with a new one containing only this role,
    /// and sets it as the selected role.
    pub async fn set_role(&self, role: terraphim_config::Role) -> Result<()> {
        {
            let mut config = self.config_state.config.lock().await;
            let role_name = role.name.clone();
            config.roles.clear();
            config.roles.insert(role_name.clone(), role);
            config.selected_role = role_name.clone();
            log::info!(
                "Set configuration to role '{}' (cleared other roles)",
                role_name
            );
        }
        self.save_config().await?;
        Ok(())
    }
}

/// Result of connectivity check
#[derive(Debug, Clone, serde::Serialize)]
pub struct ConnectivityResult {
    pub connected: bool,
    pub matched_terms: Vec<String>,
    pub message: String,
}

/// Fuzzy suggestion result
#[derive(Debug, Clone, serde::Serialize)]
pub struct FuzzySuggestion {
    pub term: String,
    pub similarity: f64,
}

/// Names accepted by `validate --checklist`, sorted for stable error messages.
///
/// The definitions live in `data/checklists/*.toml`; this stays as a re-export so the
/// CLI validates against exactly the data the service reads.
pub fn checklist_names() -> Vec<String> {
    crate::checklists::names()
}

/// Checklist validation result
#[derive(Debug, Clone, serde::Serialize)]
pub struct ChecklistResult {
    pub checklist_name: String,
    pub passed: bool,
    pub total_items: usize,
    pub satisfied: Vec<String>,
    pub missing: Vec<String>,
    /// Why each satisfied category was credited: `concept:<pattern>` when the knowledge
    /// graph matched a term, `phrase:<term>` when the text contained it literally.
    pub evidence: std::collections::BTreeMap<String, String>,
    /// Categories no thesaurus pattern can express. Their absence from `satisfied` is a
    /// property of the graph, not of the text - reporting them as merely "missing" tells
    /// the reader to edit prose that cannot ever satisfy the check.
    pub unreachable: Vec<String>,
    /// Categories with no thesaurus pattern at all — the graph cannot express them, so
    /// only a literal mention can credit them. Disjoint from `unreachable`, which is
    /// about credit rather than coverage.
    pub no_concept_backing: Vec<String>,
}

/// Returns `true` when a thesaurus term occupying the byte span
/// `[start, end)` of `text` sits on word boundaries, i.e. it is not glued to
/// surrounding alphanumeric (or `_`) characters.
///
/// Short thesaurus terms (e.g. the two-letter abbreviation `lp`) otherwise
/// match *inside* larger words via Aho-Corasick (`lp` inside `aLPha`), which
/// produces phantom concept labels and paragraph slices that begin mid-word.
/// Filtering on word boundaries keeps only genuine standalone matches.
fn is_word_boundary_match(text: &str, start: usize, end: usize) -> bool {
    let is_word_char = |c: char| c.is_alphanumeric() || c == '_';

    let left_ok = match text.get(..start).and_then(|s| s.chars().next_back()) {
        Some(c) => !is_word_char(c),
        None => true, // start of text
    };
    let right_ok = match text.get(end..).and_then(|s| s.chars().next()) {
        Some(c) => !is_word_char(c),
        None => true, // end of text
    };

    left_ok && right_ok
}

/// Post-process raw automata extraction results so the `extract` command only
/// reports genuine matches.
///
/// Two defects are corrected here (see issue #46):
/// 1. Phantom term labels — the surface form that actually appears in `text`
///    (`Matched.term`) is reported instead of the concept expansion
///    (`normalized_term.value`), which may be a phrase absent from the input.
/// 2. Mid-word start offsets — sub-word matches are dropped via
///    [`is_word_boundary_match`], so surviving paragraphs begin at a clean
///    word boundary.
fn refine_extracted_paragraphs(
    text: &str,
    raw: Vec<(terraphim_automata::Matched, String)>,
) -> Vec<(String, String)> {
    raw.into_iter()
        .filter_map(|(matched, paragraph)| match matched.pos {
            Some((start, end)) if is_word_boundary_match(text, start, end) => {
                Some((matched.term, paragraph))
            }
            Some(_) => None, // sub-word match: phantom label / mid-word offset
            None => Some((matched.term, paragraph)),
        })
        .collect()
}

#[cfg(test)]
mod extract_word_boundary_tests {
    use super::*;
    use terraphim_automata::matcher::extract_paragraphs_from_automata;
    use terraphim_types::{NormalizedTerm, NormalizedTermValue, Thesaurus};

    #[test]
    fn standalone_word_is_a_boundary_match() {
        let text = "Alpha line about config and pipeline.";
        // "config" occupies a clean span flanked by spaces.
        let start = text.find("config").unwrap();
        assert!(is_word_boundary_match(text, start, start + "config".len()));
    }

    #[test]
    fn subword_match_is_rejected() {
        let text = "Alpha line about config.";
        // "lp" inside "aLPha" — preceded by 'A', followed by 'h'.
        let start = text.find("lpha").unwrap();
        assert!(!is_word_boundary_match(text, start, start + 2));
        // "li" inside "line" — at a left boundary but followed by 'n'.
        let li = text.find("line").unwrap();
        assert!(!is_word_boundary_match(text, li, li + 2));
    }

    #[test]
    fn match_at_text_edges_is_a_boundary_match() {
        let text = "config";
        assert!(is_word_boundary_match(text, 0, text.len()));
    }

    /// Regression test for issue #46: a thesaurus whose two-letter abbreviations
    /// expand to multi-word concepts must not emit phantom labels or mid-word
    /// paragraph starts. Uses the real automata extraction path (no mocks).
    #[test]
    fn refine_drops_phantom_and_midword_matches() {
        let mut thesaurus = Thesaurus::new("test".to_string());
        // Abbreviations that match inside words: "lp" in "alpha", "li" in "line".
        thesaurus.insert(
            NormalizedTermValue::from("lp"),
            NormalizedTerm::new(1, NormalizedTermValue::from("learning path")),
        );
        thesaurus.insert(
            NormalizedTermValue::from("li"),
            NormalizedTerm::new(2, NormalizedTermValue::from("learning intent")),
        );
        // Genuine standalone terms.
        for (i, term) in ["config", "pipeline", "bun", "orchestrator"]
            .iter()
            .enumerate()
        {
            thesaurus.insert(
                NormalizedTermValue::from(*term),
                NormalizedTerm::new(10 + i as u64, NormalizedTermValue::from(*term)),
            );
        }

        let text = "Alpha line about config and pipeline. Beta line mentions bun and orchestrator. Gamma unrelated text here.";
        let raw = extract_paragraphs_from_automata(text, &thesaurus, true).unwrap();
        let refined = refine_extracted_paragraphs(text, raw);

        let labels: Vec<&str> = refined.iter().map(|(t, _)| t.as_str()).collect();
        // Only genuine surface forms survive — no phantom concept labels.
        assert!(
            !labels.contains(&"learning path"),
            "phantom label present: {labels:?}"
        );
        assert!(
            !labels.contains(&"learning intent"),
            "phantom label present: {labels:?}"
        );
        for expected in ["config", "pipeline", "bun", "orchestrator"] {
            assert!(
                labels.contains(&expected),
                "missing real term {expected}: {labels:?}"
            );
        }

        // Every surviving paragraph starts at a word boundary (never mid-word).
        for (term, paragraph) in &refined {
            assert!(
                !paragraph.starts_with("lpha") && !paragraph.starts_with("ine"),
                "paragraph for {term:?} starts mid-word: {paragraph:?}"
            );
        }
    }
}
