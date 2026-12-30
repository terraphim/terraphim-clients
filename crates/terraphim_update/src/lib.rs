//! Shared auto-update functionality for Terraphim AI binaries
//!
//! This crate provides a unified interface for self-updating Terraphim CLI tools.
//! It uses a strict release manifest by default and GitHub Releases as fallback.

// The workspace is a forbid-soundness project: no `unsafe` in the library or
// binary target of this crate (terraphim-clients#447, #310). The integration
// tests under `tests/` are separate crates and keep their own, listed
// exceptions - see the `no_new_unsafe_sites` guard.
#![forbid(unsafe_code)]

pub mod config;
pub mod downloader;
pub mod manifest;
pub mod notification;
pub mod platform;
pub mod policy;
pub mod rollback;
pub mod scheduler;
pub mod signature;
pub mod state;

use anyhow::{Context, Result, anyhow};
use base64::Engine;
use self_update::cargo_crate_version;
use self_update::version::bump_is_greater;
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use tracing::{error, info, warn};

// Re-export the backend types for ergonomic access from binaries, e.g.
// `terraphim_update::UpdateBackend` rather than `...::manifest::UpdateBackend`.
pub use manifest::{ManifestConfig, ManifestError, ReleaseManifest, UpdateBackend};

/// GitHub owner of the repository that publishes Terraphim release assets.
pub const DEFAULT_REPO_OWNER: &str = "terraphim";
/// GitHub repository that publishes Terraphim release assets.
pub const DEFAULT_REPO_NAME: &str = "terraphim-clients";

/// Resolve a GitHub API token from the environment: `GITHUB_TOKEN`, then
/// `GH_TOKEN` (the variable the `gh` CLI uses). Blank values count as unset.
pub fn github_token_from_env() -> Option<String> {
    first_token([
        std::env::var("GITHUB_TOKEN").ok(),
        std::env::var("GH_TOKEN").ok(),
    ])
}

/// First candidate that is non-empty after trimming, trimmed.
fn first_token<const N: usize>(candidates: [Option<String>; N]) -> Option<String> {
    candidates
        .into_iter()
        .flatten()
        .map(|token| token.trim().to_string())
        .find(|token| !token.is_empty())
}

/// The archive `{bin_name}-{version}-{target}` for the first of `targets` that
/// the release has.
fn select_archive<'a>(
    assets: &'a [self_update::ReleaseAsset],
    bin_name: &str,
    targets: &[String],
) -> Option<&'a self_update::ReleaseAsset> {
    let extension = if cfg!(windows) { "zip" } else { "tar.gz" };
    targets.iter().find_map(|target| {
        assets.iter().find(|asset| {
            asset
                .name()
                .strip_prefix(&format!("{bin_name}-"))
                .and_then(|rest| rest.strip_suffix(&format!("-{target}.{extension}")))
                .is_some_and(|version| semver::Version::parse(version).is_ok())
        })
    })
}

/// Where and how to reach GitHub Releases.
///
/// Every `self_update` GitHub builder is created through
/// [`GitHubSource::builder`], so the repository and auth token cannot drift
/// between call sites (terraphim-ai#3428: `update` used to drop the token and
/// fail with 403 while `check-update` succeeded).
#[derive(Clone)]
struct GitHubSource {
    repo_owner: String,
    repo_name: String,
    auth_token: Option<String>,
    /// API base URL override; `None` means `https://api.github.com`.
    api_url: Option<String>,
}

impl GitHubSource {
    fn from_config(config: &UpdaterConfig) -> Self {
        Self {
            repo_owner: config.repo_owner.clone(),
            repo_name: config.repo_name.clone(),
            auth_token: config.auth_token.clone(),
            api_url: config.github_api_url.clone(),
        }
    }

    /// The default release repository, authenticated from the environment.
    fn from_env() -> Self {
        Self {
            repo_owner: DEFAULT_REPO_OWNER.to_string(),
            repo_name: DEFAULT_REPO_NAME.to_string(),
            auth_token: github_token_from_env(),
            api_url: None,
        }
    }

    /// A `self_update` GitHub builder with repository, binary name, version,
    /// auth token, API URL and install path applied. An update through it takes
    /// only an archive of this program for this host, and runs the new program
    /// before it replaces the installed one.
    fn builder(
        &self,
        bin_name: &str,
        current_version: &str,
    ) -> Result<self_update::backends::github::UpdateBuilder> {
        // Install path keeps the original (possibly underscored) name
        let install_path = platform::get_binary_path(bin_name)?;
        self.builder_for(bin_name, current_version, Path::new(&install_path))
    }

    fn builder_for(
        &self,
        bin_name: &str,
        current_version: &str,
        install_path: &Path,
    ) -> Result<self_update::backends::github::UpdateBuilder> {
        // self_update's own client, on a builder that also trusts the bundled
        // Mozilla roots, so that it works without a system CA store.
        let http = terraphim_types::http_client::blocking_client_builder()
            .http2_adaptive_window(true)
            .build()?;
        let mut builder = self_update::backends::github::Update::configure();
        builder.reqwest_client(http);
        builder.repo_owner(&self.repo_owner);
        builder.repo_name(&self.repo_name);
        // Release assets use hyphenated names (terraphim_agent -> terraphim-agent)
        let release_name = bin_name.replace('_', "-");
        builder.bin_name(&release_name);
        builder.current_version(current_version);
        if let Some(token) = &self.auth_token {
            builder.auth_token(token);
        }
        if let Some(url) = &self.api_url {
            builder.api_base_url(url);
        }
        builder.bin_install_path(install_path);
        // By default self_update takes the first asset with the target in its
        // name. A release holds several programs, so that can be another
        // program, or a GNU build for a MUSL program.
        builder.asset_matcher(move |assets| {
            select_archive(assets, &release_name, &manifest::current_target_triples()).cloned()
        });
        let install_path = install_path.to_path_buf();
        builder.verify_binary(move |program| {
            TerraphimUpdater::ensure_program_starts_beside(&install_path, program)
                .map_err(|e| self_update::Error::verification_rejected(e.to_string()))
        });
        Ok(builder)
    }

    /// Operator-facing message for a GitHub API error. Only suggests setting
    /// a token when none was sent.
    fn describe_error(&self, error: &str) -> String {
        if !error.contains("403") {
            return error.to_string();
        }
        if self.auth_token.is_some() {
            format!(
                "GitHub API returned 403 although an auth token was sent (rate limit reached, or the token is invalid or lacks access). Error: {}",
                error
            )
        } else {
            format!(
                "GitHub API rate limit exceeded. Set GITHUB_TOKEN (or GH_TOKEN) for authenticated access (higher rate limit). Error: {}",
                error
            )
        }
    }
}

/// Represents the status of an update operation
#[derive(Debug, Clone)]
pub enum UpdateStatus {
    /// No update available - already running latest version
    UpToDate(String),
    /// Update available and successfully installed
    Updated {
        from_version: String,
        to_version: String,
    },
    /// Update available but not installed
    Available {
        current_version: String,
        latest_version: String,
    },
    /// Update failed with error
    Failed(String),
    /// The running binary is managed by a system package manager; self-update
    /// is refused as a no-op and the operator should use the manager's own
    /// update command instead (Gitea #247). Distinct from `Failed`: this is
    /// the deterministic, correct answer for a package-managed install, not
    /// an error.
    PackageManaged {
        manager: policy::PackageManager,
        update_command: String,
    },
}

/// Compare two version strings to determine if the first is newer than the second
/// Static version that can be called from blocking contexts
/// Uses semver crate for proper semantic versioning comparison
fn is_newer_version_static(version1: &str, version2: &str) -> Result<bool, anyhow::Error> {
    use semver::Version;

    let v1 = Version::parse(version1.trim_start_matches('v'))
        .map_err(|e| anyhow::anyhow!("Invalid version '{}': {}", version1, e))?;

    let v2 = Version::parse(version2.trim_start_matches('v'))
        .map_err(|e| anyhow::anyhow!("Invalid version '{}': {}", version2, e))?;

    Ok(v1 > v2)
}

/// Log an [`UpdateStatus`] at the appropriate level (shared by backends).
fn log_status(status: &UpdateStatus) {
    match status {
        UpdateStatus::Available {
            current_version,
            latest_version,
        } => info!(
            "Update available: {} -> {}",
            current_version, latest_version
        ),
        UpdateStatus::UpToDate(version) => info!("Already up to date: {}", version),
        UpdateStatus::Updated {
            from_version,
            to_version,
        } => info!(
            "Successfully updated from {} to {}",
            from_version, to_version
        ),
        UpdateStatus::Failed(error) => error!("Update check failed: {}", error),
        UpdateStatus::PackageManaged {
            manager,
            update_command,
        } => info!(
            "Package-managed install ({}); run `{}` to update",
            manager.name(),
            update_command
        ),
    }
}

impl fmt::Display for UpdateStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UpdateStatus::UpToDate(version) => {
                write!(f, "[OK] Already running latest version: {}", version)
            }
            UpdateStatus::Updated {
                from_version,
                to_version,
            } => {
                write!(f, "Updated: from {} to {}", from_version, to_version)
            }
            UpdateStatus::Available {
                current_version,
                latest_version,
            } => {
                write!(
                    f,
                    "Update available: {} → {}",
                    current_version, latest_version
                )
            }
            UpdateStatus::Failed(error) => {
                write!(f, "[ERROR] Update failed: {}", error)
            }
            UpdateStatus::PackageManaged {
                manager,
                update_command,
            } => {
                write!(
                    f,
                    "[OK] Managed by {}; run `{}` to update",
                    manager.name(),
                    update_command
                )
            }
        }
    }
}

/// Configuration for the updater
#[derive(Debug, Clone)]
pub struct UpdaterConfig {
    /// Name of the binary (e.g., "terraphim_server")
    pub bin_name: String,
    /// GitHub repository owner (used by the GitHub fallback backend)
    pub repo_owner: String,
    /// GitHub repository name (used by the GitHub fallback backend)
    pub repo_name: String,
    /// Current version of the binary
    pub current_version: String,
    /// Whether to show download progress
    pub show_progress: bool,
    /// Distribution backend to use. Defaults to [`manifest::UpdateBackend::R2`].
    pub backend: manifest::UpdateBackend,
    /// Configuration for the manifest (R2) backend.
    pub manifest: manifest::ManifestConfig,
    /// Optional GitHub auth token, forwarded to the GitHub fallback backend to
    /// avoid rate limiting. Picked up from `GITHUB_TOKEN` or `GH_TOKEN` by
    /// [`Self::new`].
    pub auth_token: Option<String>,
    /// Whether R2 transport and manifest failures may fall back to GitHub.
    /// Defaults to `true`; disable this for mirror-only or air-gapped use.
    pub github_fallback: bool,
    /// GitHub API base URL for the fallback backend's release lookups; `None`
    /// means `https://api.github.com`. Only API calls use it: the verified
    /// update still downloads assets from `https://github.com/.../releases/download`.
    pub github_api_url: Option<String>,
    /// Runtime update policy (Gitea #247): whether self-update is safe, or
    /// whether the running binary is package-managed and self-update must be
    /// refused. Resolved via [`policy::detect_update_policy_default`] by
    /// [`Self::new`]; override with [`Self::with_policy`] for injection
    /// (tests, or a call site that needs an explicit policy).
    pub policy: policy::UpdatePolicy,
}

impl UpdaterConfig {
    /// Create a new updater config for Terraphim AI binaries.
    ///
    /// Defaults: backend = R2, repo = `terraphim/terraphim-clients`, manifest
    /// base url = `https://downloads.terraphim.ai`. The backend and base url
    /// can be overridden at runtime via the `TERRAPHIM_UPDATE_BACKEND`
    /// (`r2`|`github`) and `TERRAPHIM_UPDATE_BASE_URL` env vars, and the
    /// GitHub fallback picks up `GITHUB_TOKEN` (or `GH_TOKEN`) automatically.
    ///
    /// **IMPORTANT**: The default version returned by this constructor is the
    /// version of the `terraphim_update` library crate, NOT the version of the
    /// binary being updated. Always chain `.with_version()` when creating the
    /// config from a binary:
    ///
    /// ```rust
    /// use terraphim_update::UpdaterConfig;
    ///
    /// let config = UpdaterConfig::new("terraphim-agent")
    ///     .with_version(env!("CARGO_PKG_VERSION"));
    /// ```
    pub fn new(bin_name: impl Into<String>) -> Self {
        let bin = bin_name.into();
        let backend = std::env::var("TERRAPHIM_UPDATE_BACKEND")
            .ok()
            .and_then(|v| match v.trim().to_ascii_lowercase().as_str() {
                "github" => Some(manifest::UpdateBackend::GitHub),
                "r2" => Some(manifest::UpdateBackend::R2),
                _ => None,
            })
            .unwrap_or_default();
        let manifest = match std::env::var("TERRAPHIM_UPDATE_BASE_URL") {
            Ok(url) if !url.trim().is_empty() => {
                manifest::ManifestConfig::new(&bin).with_base_url(url.trim())
            }
            _ => manifest::ManifestConfig::new(&bin),
        };
        let policy = policy::detect_update_policy_default();
        Self {
            bin_name: bin,
            repo_owner: DEFAULT_REPO_OWNER.to_string(),
            repo_name: DEFAULT_REPO_NAME.to_string(),
            current_version: cargo_crate_version!().to_string(),
            show_progress: true,
            backend,
            manifest,
            auth_token: github_token_from_env(),
            github_fallback: true,
            github_api_url: None,
            policy,
        }
    }

    /// Set the current version of the binary being updated.
    ///
    /// This should be called with `env!("CARGO_PKG_VERSION")` from the binary
    /// crate to ensure the updater reports the correct version.
    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        self.current_version = version.into();
        self
    }

    /// Enable or disable progress display.
    pub fn with_progress(mut self, show: bool) -> Self {
        self.show_progress = show;
        self
    }

    /// Override the distribution backend (default R2).
    pub fn with_backend(mut self, backend: manifest::UpdateBackend) -> Self {
        self.backend = backend;
        self
    }

    /// Override the manifest base URL (e.g. for a staging bucket).
    pub fn with_manifest_base_url(mut self, url: impl Into<String>) -> Self {
        self.manifest = self.manifest.with_base_url(url);
        self
    }

    /// Enable or disable GitHub fallback after an R2 transport or manifest failure.
    pub fn with_github_fallback(mut self, enabled: bool) -> Self {
        self.github_fallback = enabled;
        self
    }

    /// Explicitly set the GitHub auth token for the fallback backend.
    pub fn with_auth_token(mut self, token: impl Into<String>) -> Self {
        let t = token.into();
        self.auth_token = if t.is_empty() { None } else { Some(t) };
        self
    }

    /// Override the GitHub API base URL used for release lookups (see
    /// [`Self::github_api_url`]; asset downloads are unaffected).
    pub fn with_github_api_url(mut self, url: impl Into<String>) -> Self {
        self.github_api_url = Some(url.into());
        self
    }

    /// Explicitly inject the update policy, overriding the automatic
    /// [`policy::detect_update_policy_default`] resolution done by
    /// [`Self::new`]. Used by production call sites that need to
    /// short-circuit before constructing a `Runtime`, and by tests that want
    /// to exercise [`TerraphimUpdater`] under a specific policy without
    /// relying on real `/usr` state.
    pub fn with_policy(mut self, policy: policy::UpdatePolicy) -> Self {
        self.policy = policy;
        self
    }
}

/// Updater client for Terraphim AI binaries
pub struct TerraphimUpdater {
    config: UpdaterConfig,
}

impl TerraphimUpdater {
    /// Create a new updater instance
    pub fn new(config: UpdaterConfig) -> Self {
        Self { config }
    }

    fn managed_status(&self) -> Option<UpdateStatus> {
        Self::managed_status_with_detector(
            &self.config.policy,
            policy::detect_update_policy_default,
        )
    }

    fn managed_status_with_detector(
        configured_policy: &policy::UpdatePolicy,
        detect_policy: impl FnOnce() -> policy::UpdatePolicy,
    ) -> Option<UpdateStatus> {
        let resolved_policy = match configured_policy {
            policy::UpdatePolicy::PackageManaged { .. } => configured_policy.clone(),
            policy::UpdatePolicy::SelfManaged => detect_policy(),
        };

        match resolved_policy {
            policy::UpdatePolicy::PackageManaged {
                manager,
                update_command,
            } => Some(UpdateStatus::PackageManaged {
                manager,
                update_command,
            }),
            policy::UpdatePolicy::SelfManaged => None,
        }
    }

    /// Check if an update is available without installing.
    ///
    /// Dispatches to the configured [`UpdateBackend`]: R2 (manifest) by
    /// default, GitHub as an enabled-by-default fallback. Disable fallback with
    /// [`UpdaterConfig::with_github_fallback`]. Validated integrity failures
    /// during install remain definitive.
    pub async fn check_update(&self) -> Result<UpdateStatus> {
        if let Some(status) = self.managed_status() {
            return Ok(status);
        }
        info!(
            "Checking for updates: {} v{} (backend: {:?})",
            self.config.bin_name, self.config.current_version, self.config.backend
        );
        match self.config.backend {
            UpdateBackend::R2 => match self.check_update_r2().await {
                Ok(status) => Ok(status),
                Err(error) if self.config.github_fallback => {
                    warn!("R2 update check failed ({error}); falling back to GitHub backend");
                    self.check_update_github().await
                }
                Err(error) => Ok(UpdateStatus::Failed(format!(
                    "R2 update check failed and GitHub fallback is disabled: {error}"
                ))),
            },
            UpdateBackend::GitHub => self.check_update_github().await,
        }
    }

    /// Check for an update via the R2 manifest backend.
    ///
    /// Fetches `{base_url}/{bin}/stable-v2.json`, compares the manifest version
    /// against the current version using semver. No secrets, no per-IP rate
    /// limit.
    pub async fn check_update_r2(&self) -> Result<UpdateStatus> {
        if let Some(status) = self.managed_status() {
            return Ok(status);
        }
        let cfg = self.config.manifest.clone();
        let current_version = self.config.current_version.clone();
        let bin_name = self.config.bin_name.clone();

        let result = tokio::task::spawn_blocking(move || -> Result<UpdateStatus> {
            let manifest = manifest::fetch_manifest(&cfg)?;
            Ok(
                match is_newer_version_static(&manifest.version, &current_version) {
                    Ok(true) => UpdateStatus::Available {
                        current_version: current_version.clone(),
                        latest_version: manifest.version,
                    },
                    Ok(false) => UpdateStatus::UpToDate(current_version),
                    Err(e) => UpdateStatus::Failed(format!("version compare for {bin_name}: {e}")),
                },
            )
        })
        .await;

        match result {
            Ok(Ok(status)) => {
                log_status(&status);
                Ok(status)
            }
            Ok(Err(error)) => Err(error),
            Err(error) => {
                error!("Failed to spawn blocking task: {}", error);
                Err(anyhow!("R2 update check task failed: {error}"))
            }
        }
    }

    /// Install the latest version via the R2 manifest backend.
    ///
    /// Flow: fetch manifest -> semver compare -> resolve asset URL ->
    /// download (retry) -> verify zipsign Ed25519 signature -> install to
    /// `current_exe().parent()`.
    ///
    /// # Return contract (drives GitHub fallback)
    /// - `Ok(Updated)` / `Ok(UpToDate)` — success
    /// - `Ok(Failed)` — **definitive** failure (signature rejected, version
    ///   compare error). Caller must NOT fall back: a signature rejection is a
    ///   security signal, not a transport failure.
    /// - `Err` — transport/manifest failure (network, parse). Caller SHOULD
    ///   fall back to the GitHub backend.
    pub async fn update_r2(&self) -> Result<UpdateStatus> {
        if let Some(status) = self.managed_status() {
            return Ok(status);
        }
        let cfg = self.config.manifest.clone();
        let current_version = self.config.current_version.clone();
        let bin_name = self.config.bin_name.clone();
        let show_progress = self.config.show_progress;

        let result = tokio::task::spawn_blocking(move || -> Result<UpdateStatus> {
            // 1. Fetch manifest. Err propagates so the caller can fall back.
            let release = manifest::fetch_manifest(&cfg)?;

            // 2. Version compare. A parse error here is definitive (Ok(Failed)).
            let newer = match is_newer_version_static(&release.version, &current_version) {
                Ok(v) => v,
                Err(e) => {
                    return Ok(UpdateStatus::Failed(format!(
                        "version compare for {bin_name}: {e}"
                    )));
                }
            };
            if !newer {
                return Ok(UpdateStatus::UpToDate(current_version));
            }

            // 3. Resolve the asset URL for the current target triple. An
            //    absent asset is definitive (the manifest is wrong, not the
            //    transport) -> Ok(Failed), do not fall back.
            let asset = match manifest::resolve_asset(&release, &cfg) {
                Ok(asset) => asset,
                Err(e) => {
                    return Ok(UpdateStatus::Failed(format!(
                        "no asset for current target: {e}"
                    )));
                }
            };
            let asset_url = asset.url.clone();
            info!("Downloading {} from R2", asset_url);

            // 4. Download to a temp file named after the original asset so
            //    zipsign's filename-based context matches what was used at
            //    sign time (a random NamedTempFile name would never match).
            let filename = asset_url
                .rsplit_once('/')
                .map(|(_, name)| name)
                .filter(|n| !n.is_empty())
                .unwrap_or("archive.tar.gz");
            let staging_dir = tempfile::tempdir()?;
            let archive_path = staging_dir.path().join(filename);
            let dl_cfg = downloader::DownloadConfig {
                show_progress,
                ..Default::default()
            };
            if let Err(e) = downloader::download_with_retry(&asset_url, &archive_path, Some(dl_cfg))
            {
                // Transport failure -> Err so the caller can fall back.
                return Err(anyhow!("download failed: {e}"));
            }

            // 5. Verify exact final-byte integrity before parsing a signature
            //    or touching the installed binary.
            let downloaded_size = fs::metadata(&archive_path)?.len();
            if downloaded_size != asset.size {
                return Ok(UpdateStatus::Failed(format!(
                    "download size mismatch: expected {}, got {}",
                    asset.size, downloaded_size
                )));
            }
            let mut archive = fs::File::open(&archive_path)?;
            let mut hasher = Sha256::new();
            let mut buffer = [0_u8; 64 * 1024];
            loop {
                let read = archive.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
            }
            let downloaded_sha256 = format!("{:x}", hasher.finalize());
            if downloaded_sha256 != asset.sha256 {
                return Ok(UpdateStatus::Failed(format!(
                    "download checksum mismatch: expected {}, got {}",
                    asset.sha256, downloaded_sha256
                )));
            }

            // 6. Verify the zipsign Ed25519 signature using the named path
            //    (context = archive filename, matching sign time).
            let vr = signature::verify_archive_signature(&archive_path, None)?;
            match vr {
                signature::VerificationResult::Valid => {
                    info!("Signature verification passed for R2 archive");
                }
                signature::VerificationResult::MissingSignature => {
                    return Ok(UpdateStatus::Failed(
                        "unsigned archive rejected — all releases are signed".to_string(),
                    ));
                }
                signature::VerificationResult::Invalid { reason } => {
                    return Ok(UpdateStatus::Failed(format!(
                        "signature rejected: {reason}"
                    )));
                }
                signature::VerificationResult::Error(msg) => {
                    return Ok(UpdateStatus::Failed(format!(
                        "signature verify error: {msg}"
                    )));
                }
            }

            // 7. Install (extract + chmod + atomic rename) to current_exe().parent().
            if let policy::UpdatePolicy::PackageManaged {
                manager,
                update_command,
            } = policy::detect_update_policy_default()
            {
                return Ok(UpdateStatus::PackageManaged {
                    manager,
                    update_command,
                });
            }
            //    A failure here is definitive: GitHub has the same archive.
            if let Err(e) = Self::install_verified_archive(&archive_path, &bin_name) {
                return Ok(UpdateStatus::Failed(format!("install failed: {e}")));
            }
            Ok(UpdateStatus::Updated {
                from_version: current_version,
                to_version: release.version,
            })
        })
        .await;

        match result {
            Ok(update_result) => update_result,
            Err(e) => Err(anyhow!("R2 update task failed: {e}")),
        }
    }

    fn evaluate_version(latest_version: &str, current_version: &str) -> Result<UpdateStatus> {
        match is_newer_version_static(latest_version, current_version) {
            Ok(true) => Ok(UpdateStatus::Available {
                current_version: current_version.to_string(),
                latest_version: latest_version.to_string(),
            }),
            Ok(false) => Ok(UpdateStatus::UpToDate(current_version.to_string())),
            Err(error) => Err(error),
        }
    }

    /// Check for an update via the GitHub Releases backend (fallback).
    async fn check_update_github(&self) -> Result<UpdateStatus> {
        if let Some(status) = self.managed_status() {
            return Ok(status);
        }
        info!(
            "Checking for updates via GitHub: {}/{}",
            self.config.repo_owner, self.config.repo_name
        );

        // Clone data for the blocking task
        let source = GitHubSource::from_config(&self.config);
        let bin_name = self.config.bin_name.clone();
        let current_version = self.config.current_version.clone();
        let show_progress = self.config.show_progress;

        // Move self_update operations to a blocking task to avoid runtime conflicts
        let result = tokio::task::spawn_blocking(move || {
            // Check if update is available
            let mut builder = source.builder(&bin_name, &current_version)?;
            builder.show_download_progress(show_progress);

            match builder.build() {
                Ok(updater) => {
                    // This will check without updating
                    match updater.get_latest_release() {
                        Ok(releases) => match releases.latest() {
                            Some(release) => {
                                Self::evaluate_version(release.version(), &current_version)
                            }
                            None => Ok(UpdateStatus::Failed("No release found".to_string())),
                        },
                        Err(e) => {
                            let err_msg = e.to_string();
                            if err_msg.contains("403") {
                                Ok(UpdateStatus::Failed(source.describe_error(&err_msg)))
                            } else {
                                Ok(UpdateStatus::Failed(format!("Check failed: {}", err_msg)))
                            }
                        }
                    }
                }
                Err(e) => Ok(UpdateStatus::Failed(format!("Configuration error: {}", e))),
            }
        })
        .await;

        match result {
            Ok(update_result) => {
                match update_result {
                    Ok(status) => {
                        // Log the result for debugging
                        match &status {
                            UpdateStatus::Available {
                                current_version,
                                latest_version,
                            } => {
                                info!(
                                    "Update available: {} -> {}",
                                    current_version, latest_version
                                );
                            }
                            UpdateStatus::UpToDate(version) => {
                                info!("Already up to date: {}", version);
                            }
                            UpdateStatus::Updated {
                                from_version,
                                to_version,
                            } => {
                                info!(
                                    "Successfully updated from {} to {}",
                                    from_version, to_version
                                );
                            }
                            UpdateStatus::Failed(error) => {
                                error!("Update check failed: {}", error);
                            }
                            // Unreachable here: this backend-dispatch path is
                            // never entered when the policy is
                            // PackageManaged (short-circuited in
                            // `check_update`/`update`/`check_and_update`).
                            UpdateStatus::PackageManaged { .. } => {}
                        }
                        Ok(status)
                    }
                    Err(e) => {
                        error!("Blocking task failed: {}", e);
                        Ok(UpdateStatus::Failed(format!("Blocking task error: {}", e)))
                    }
                }
            }
            Err(e) => {
                error!("Failed to spawn blocking task: {}", e);
                Ok(UpdateStatus::Failed(format!("Task spawn error: {}", e)))
            }
        }
    }

    /// Update the binary to the latest version.
    ///
    /// Dispatches by backend. On the R2 backend, a transport/manifest failure
    /// (`Err`) falls back to GitHub when [`UpdaterConfig::github_fallback`] is
    /// enabled; a definitive failure (`Ok(Failed)`, e.g. signature rejection)
    /// does **not** fall back.
    pub async fn update(&self) -> Result<UpdateStatus> {
        if let Some(status) = self.managed_status() {
            return Ok(status);
        }
        match self.config.backend {
            UpdateBackend::R2 => match self.update_r2().await {
                Ok(status) => Ok(status),
                Err(e) if self.config.github_fallback => {
                    warn!("R2 update failed ({e}); falling back to GitHub backend");
                    self.update_github().await
                }
                Err(error) => Ok(UpdateStatus::Failed(format!(
                    "R2 update failed and GitHub fallback is disabled: {error}"
                ))),
            },
            UpdateBackend::GitHub => self.update_github().await,
        }
    }

    /// Update the binary via the GitHub Releases backend.
    async fn update_github(&self) -> Result<UpdateStatus> {
        if let Some(status) = self.managed_status() {
            return Ok(status);
        }
        info!(
            "Updating {} from version {} via GitHub",
            self.config.bin_name, self.config.current_version
        );

        // Clone data for the blocking task
        let source = GitHubSource::from_config(&self.config);
        let bin_name = self.config.bin_name.clone();
        let current_version = self.config.current_version.clone();
        let show_progress = self.config.show_progress;

        // Decode every trusted embedded public key for signature verification
        // (key-rotation aware: an archive signed with any trusted key passes).
        let mut verifying_keys: Vec<[u8; 32]> = Vec::new();
        for key_str in signature::get_embedded_public_keys() {
            let key_bytes = base64::engine::general_purpose::STANDARD
                .decode(key_str)
                .context("Failed to decode public key base64")?;
            if key_bytes.len() != 32 {
                return Err(anyhow!(
                    "Invalid public key length: {} bytes (expected 32)",
                    key_bytes.len()
                ));
            }
            let mut key_array = [0u8; 32];
            key_array.copy_from_slice(&key_bytes);
            verifying_keys.push(key_array);
        }
        if verifying_keys.is_empty() {
            return Err(anyhow!(
                "No trusted public keys configured for verification"
            ));
        }

        // Move self_update operations to a blocking task to avoid runtime conflicts
        let result = tokio::task::spawn_blocking(move || {
            // Build the updater with signature verification enabled
            let mut builder = source.builder(&bin_name, &current_version)?;
            builder.show_download_progress(show_progress);
            builder.verifying_keys(verifying_keys.clone()); // Enable signature verification

            match builder.build() {
                Ok(updater) => match updater.update() {
                    Ok(status) => match status {
                        self_update::VersionStatus::UpToDate(version) => {
                            Ok::<UpdateStatus, anyhow::Error>(UpdateStatus::UpToDate(version))
                        }
                        self_update::VersionStatus::Updated(version) => {
                            Ok::<UpdateStatus, anyhow::Error>(UpdateStatus::Updated {
                                from_version: current_version,
                                to_version: version,
                            })
                        }
                        other => Ok::<UpdateStatus, anyhow::Error>(UpdateStatus::Failed(format!(
                            "Unexpected updater status: {}",
                            other
                        ))),
                    },
                    Err(e) => Ok(UpdateStatus::Failed(format!("Update failed: {}", e))),
                },
                Err(e) => Ok(UpdateStatus::Failed(format!("Configuration error: {}", e))),
            }
        })
        .await;

        match result {
            Ok(update_result) => {
                match update_result {
                    Ok(status) => {
                        // Log the result for debugging
                        match &status {
                            UpdateStatus::Updated {
                                from_version,
                                to_version,
                            } => {
                                info!(
                                    "Successfully updated from {} to {}",
                                    from_version, to_version
                                );
                            }
                            UpdateStatus::UpToDate(version) => {
                                info!("Already up to date: {}", version);
                            }
                            UpdateStatus::Available {
                                current_version,
                                latest_version,
                            } => {
                                info!(
                                    "Update available: {} -> {}",
                                    current_version, latest_version
                                );
                            }
                            UpdateStatus::Failed(error) => {
                                error!("Update failed: {}", error);
                            }
                            // Unreachable here: this backend-dispatch path is
                            // never entered when the policy is
                            // PackageManaged (short-circuited in
                            // `check_update`/`update`/`check_and_update`).
                            UpdateStatus::PackageManaged { .. } => {}
                        }
                        Ok(status)
                    }
                    Err(e) => {
                        error!("Blocking task failed: {}", e);
                        Ok(UpdateStatus::Failed(format!("Blocking task error: {}", e)))
                    }
                }
            }
            Err(e) => {
                error!("Failed to spawn blocking task: {}", e);
                Ok(UpdateStatus::Failed(format!("Task spawn error: {}", e)))
            }
        }
    }

    /// Update the binary with signature verification
    ///
    /// This method implements a manual download, verify, and install flow
    /// to ensure that only signed and verified binaries are installed.
    ///
    /// # Returns
    /// * `Ok(UpdateStatus)` - Status of the update operation
    /// * `Err(anyhow::Error)` - Error if update fails
    ///
    /// # Process
    /// 1. Get latest release info from GitHub
    /// 2. Download the release archive to a temp location
    /// 3. Verify the Ed25519 signature using zipsign-api
    /// 4. Install if valid, reject if invalid/missing signature
    ///
    /// # Security
    /// - Rejects updates with invalid signatures
    /// - Rejects updates with missing signatures
    /// - Only installs verified binaries
    pub async fn update_with_verification(&self) -> Result<UpdateStatus> {
        if let Some(status) = self.managed_status() {
            return Ok(status);
        }
        info!(
            "Updating {} from version {} with signature verification",
            self.config.bin_name, self.config.current_version
        );

        // Clone data for the blocking task
        let source = GitHubSource::from_config(&self.config);
        let bin_name = self.config.bin_name.clone();
        let current_version = self.config.current_version.clone();
        let show_progress = self.config.show_progress;

        // Move self_update operations to a blocking task
        let result = tokio::task::spawn_blocking(move || {
            Self::update_with_verification_blocking(
                &source,
                &bin_name,
                &current_version,
                show_progress,
            )
        })
        .await;

        match result {
            Ok(Ok(update_status)) => {
                match &update_status {
                    UpdateStatus::Updated {
                        from_version,
                        to_version,
                    } => {
                        info!(
                            "Successfully updated from {} to {} with verified signature",
                            from_version, to_version
                        );
                    }
                    UpdateStatus::UpToDate(version) => {
                        info!("Already up to date: {}", version);
                    }
                    UpdateStatus::Failed(error) => {
                        error!("Update with verification failed: {}", error);
                    }
                    _ => {}
                }
                Ok(update_status)
            }
            Ok(Err(e)) => {
                error!("Blocking task returned error: {}", e);
                Ok(UpdateStatus::Failed(format!("Update error: {}", e)))
            }
            Err(e) => {
                error!("Blocking task failed: {}", e);
                Ok(UpdateStatus::Failed(format!("Task spawn error: {}", e)))
            }
        }
    }

    /// Blocking version of update_with_verification for use in spawn_blocking
    fn update_with_verification_blocking(
        source: &GitHubSource,
        bin_name: &str,
        current_version: &str,
        show_progress: bool,
    ) -> Result<UpdateStatus> {
        info!(
            "Starting verified update flow for {} v{}",
            bin_name, current_version
        );

        // Step 1: Get latest release info from GitHub
        let release = match Self::get_latest_release_info(source, bin_name, current_version) {
            Ok(release) => release,
            Err(e) => {
                return Ok(UpdateStatus::Failed(format!(
                    "Failed to get release info: {}",
                    source.describe_error(&e.to_string())
                )));
            }
        };

        let latest_version = release.version().to_string();

        // Step 2: Download archive to temp location
        let (_temp_dir, archive_path) = match Self::download_release_archive(
            &source.repo_owner,
            &source.repo_name,
            bin_name,
            &latest_version,
            show_progress,
        ) {
            Ok(archive) => archive,
            Err(e) => {
                return Ok(UpdateStatus::Failed(format!(
                    "Failed to download archive: {}",
                    e
                )));
            }
        };

        // Step 3: Verify signature BEFORE installation
        info!("Verifying signature for archive {:?}", archive_path);
        let verification_result =
            match crate::signature::verify_archive_signature(&archive_path, None) {
                Ok(result) => result,
                Err(e) => return Ok(UpdateStatus::Failed(format!("Verification error: {}", e))),
            };

        match verification_result {
            crate::signature::VerificationResult::Valid => {
                info!("Signature verification passed - proceeding with installation");
            }
            crate::signature::VerificationResult::Invalid { reason } => {
                let error_msg = format!("Signature verification failed: {}", reason);
                error!("{}", error_msg);
                return Ok(UpdateStatus::Failed(error_msg));
            }
            crate::signature::VerificationResult::MissingSignature => {
                return Ok(UpdateStatus::Failed(
                    "unsigned archive rejected — all releases are signed".to_string(),
                ));
            }
            crate::signature::VerificationResult::Error(msg) => {
                let error_msg = format!("Verification error: {}", msg);
                error!("{}", error_msg);
                return Ok(UpdateStatus::Failed(error_msg));
            }
        }

        // Step 4: Install the verified archive
        if let policy::UpdatePolicy::PackageManaged {
            manager,
            update_command,
        } = policy::detect_update_policy_default()
        {
            return Ok(UpdateStatus::PackageManaged {
                manager,
                update_command,
            });
        }
        match Self::install_verified_archive(&archive_path, bin_name) {
            Ok(_) => {
                info!("Successfully installed verified update");
                Ok(UpdateStatus::Updated {
                    from_version: current_version.to_string(),
                    to_version: latest_version.clone(),
                })
            }
            Err(e) => Ok(UpdateStatus::Failed(format!("Installation failed: {}", e))),
        }
    }

    /// Get latest release info from GitHub
    fn get_latest_release_info(
        source: &GitHubSource,
        bin_name: &str,
        current_version: &str,
    ) -> Result<self_update::update::Release> {
        info!(
            "Fetching latest release info for {}/{}",
            source.repo_owner, source.repo_name
        );

        let updater = source.builder(bin_name, current_version)?.build()?;

        let releases = updater.get_latest_release()?;
        let release = releases
            .latest()
            .cloned()
            .ok_or_else(|| anyhow!("No release found"))?;

        // Check if the latest version is actually newer
        #[allow(clippy::needless_borrow)]
        if !bump_is_greater(&current_version, release.version())? {
            return Err(anyhow!(
                "Current version {} is up to date with {}",
                current_version,
                release.version()
            ));
        }

        info!("Latest version: {}", release.version());
        Ok(release)
    }

    /// Download release archive to a temporary file with fallback support
    ///
    /// Tries the targets of [`manifest::current_target_triples`] in order.
    fn download_release_archive(
        repo_owner: &str,
        repo_name: &str,
        bin_name: &str,
        version: &str,
        show_progress: bool,
    ) -> Result<(TempDir, PathBuf)> {
        // Normalize binary name (replace underscores with hyphens for GitHub releases)
        let bin_name_in_asset = bin_name.replace('_', "-");

        // Determine current platform and get list of targets to try (for fallback)
        let targets = manifest::current_target_triples();

        // Try each target in order
        let mut last_error = None;

        for target in targets {
            // Try both raw binary and archive formats
            let asset_names = Self::get_asset_names(&bin_name_in_asset, &target, version);

            for asset_name in asset_names {
                // Construct download URL
                let version_tag = if version.starts_with('v') {
                    version.to_string()
                } else {
                    format!("v{}", version)
                };
                let download_url = format!(
                    "https://github.com/{}/{}/releases/download/{}/{}",
                    repo_owner, repo_name, version_tag, asset_name
                );

                info!("Trying to download from: {}", download_url);

                // zipsign uses the filename as signature context, so preserve
                // the release asset filename instead of using a random temp name.
                let temp_dir = tempfile::tempdir()?;
                let archive_path = temp_dir.path().join(&asset_name);
                let download_config = crate::downloader::DownloadConfig {
                    show_progress,
                    ..Default::default()
                };

                match crate::downloader::download_with_retry(
                    &download_url,
                    &archive_path,
                    Some(download_config),
                ) {
                    Ok(_) => {
                        info!(
                            "Successfully downloaded {} to: {:?}",
                            asset_name, archive_path
                        );
                        return Ok((temp_dir, archive_path));
                    }
                    Err(e) => {
                        info!("Failed to download {}: {}", asset_name, e);
                        last_error = Some((asset_name, e));
                        // Continue to next asset/target
                    }
                }
            }
        }

        // All attempts failed
        let error_msg = if let Some((asset_name, e)) = last_error {
            format!(
                "Failed to download any asset. Last attempt '{}'. Error: {}. Available assets can be listed at: https://github.com/{}/{}/releases/tag/{}",
                asset_name, e, repo_owner, repo_name, version
            )
        } else {
            format!(
                "Failed to determine assets to download. Available assets can be listed at: https://github.com/{}/{}/releases/tag/{}",
                repo_owner, repo_name, version
            )
        };

        Err(anyhow!("{}", error_msg))
    }

    /// Get asset names to try for a given target
    /// Returns asset names in order of preference (archives with signatures first, then raw binaries)
    fn get_asset_names(bin_name: &str, target: &str, version: &str) -> Vec<String> {
        let mut assets = Vec::new();

        // Archive name with version comes FIRST (terraphim-agent-1.16.31-x86_64-unknown-linux-gnu.tar.gz)
        // Archives are signed and preferred for security verification
        let version_clean = version.trim_start_matches('v');
        let archive_name = format!("{}-{}-{}.tar.gz", bin_name, version_clean, target);
        assets.push(archive_name);

        // Raw binary name second (terraphim-agent-x86_64-unknown-linux-gnu)
        // Raw binaries may not have embedded signatures
        // Note: raw binaries are prefixed with the binary name in our releases
        let raw_name = if cfg!(windows) {
            format!("{}-{}.exe", bin_name, target)
        } else {
            format!("{}-{}", bin_name, target)
        };
        assets.push(raw_name);

        // Also try zip for Windows
        if cfg!(windows) {
            let zip_name = format!("{}-{}-{}.zip", bin_name, version_clean, target);
            assets.push(zip_name);
        }

        assets
    }

    /// Install a verified archive to the current binary location
    fn install_verified_archive(archive_path: &Path, bin_name: &str) -> Result<()> {
        info!("Installing verified archive {:?}", archive_path);

        // Get current executable path
        let current_exe = std::env::current_exe()?;
        if matches!(
            policy::detect_update_policy(&current_exe),
            policy::UpdatePolicy::PackageManaged { .. }
        ) {
            return Err(anyhow!(
                "{} is managed by a system package manager; refusing self-update install",
                bin_name
            ));
        }
        let install_dir = current_exe
            .parent()
            .ok_or_else(|| anyhow!("Cannot determine install directory"))?;

        Self::install_archive_into(archive_path, install_dir, bin_name)
    }

    /// Extract the archive next to the installed program, check that the new
    /// program starts, and move it into place.
    fn install_archive_into(archive_path: &Path, install_dir: &Path, bin_name: &str) -> Result<()> {
        info!("Installing to directory: {:?}", install_dir);

        // Stage the extraction into a temp dir *inside* install_dir so the
        // final move is a same-filesystem `rename(2)`: atomic, and able to
        // replace a binary that is currently executing. (Directly overwriting
        // the running exe fails with ETXTBSY on Linux.)
        let staging = tempfile::tempdir_in(install_dir).or_else(|_| tempfile::tempdir())?;
        let staging_path = staging.path();

        // Detect whether the downloaded file is an archive or a raw binary.
        let file_magic = std::fs::File::open(archive_path)?;
        let first_bytes = Self::read_file_magic(&file_magic)?;

        if Self::is_archive(&first_bytes) {
            info!("Detected archive format, extracting...");
            if cfg!(windows) {
                Self::extract_zip(archive_path, staging_path)?;
            } else {
                Self::extract_tarball(archive_path, staging_path, bin_name)?;
            }
        } else {
            info!("Detected raw binary, copying directly...");
            let normalized_bin_name = bin_name.replace('_', "-");
            std::fs::copy(archive_path, staging_path.join(&normalized_bin_name))?;
            if normalized_bin_name != bin_name {
                std::fs::copy(archive_path, staging_path.join(bin_name))?;
            }
        }

        // Atomically rename each staged binary over its destination.
        Self::promote_staged_binaries(staging_path, install_dir, bin_name)?;

        Ok(())
    }

    /// Run the new program once before it replaces the installed one. A build
    /// that cannot start on this host, for example because the glibc is too
    /// old, would leave the user with a program that cannot update itself.
    fn ensure_program_starts(program: &Path) -> Result<()> {
        let output = std::process::Command::new(program)
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| {
                anyhow!("the new program does not start here, the installed one stays: {e}")
            })?;
        if !output.status.success() {
            return Err(anyhow!(
                "the new program does not start here, the installed one stays ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(())
    }

    /// [`Self::ensure_program_starts`] for a program outside the install
    /// directory. It runs a copy beside the installed program, because no
    /// program starts from a temporary directory that is mounted `noexec`.
    fn ensure_program_starts_beside(installed: &Path, program: &Path) -> Result<()> {
        let install_dir = installed
            .parent()
            .ok_or_else(|| anyhow!("Cannot determine install directory"))?;
        let name = program
            .file_name()
            .ok_or_else(|| anyhow!("the new program has no file name"))?;
        let cannot_write = |e| anyhow!("cannot write to {}: {e}", install_dir.display());
        let staging = tempfile::tempdir_in(install_dir).map_err(cannot_write)?;
        let staged = staging.path().join(name);
        fs::copy(program, &staged).map_err(cannot_write)?;
        Self::ensure_program_starts(&staged)
    }

    /// Move staged binaries from `staging` into `install_dir` via atomic
    /// `rename`, handling the "replace currently-running executable" case.
    #[cfg(unix)]
    fn promote_staged_binaries(staging: &Path, install_dir: &Path, bin_name: &str) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        for name in [bin_name.to_string(), bin_name.replace('_', "-")] {
            let staged = staging.join(&name);
            if !staged.exists() {
                continue;
            }
            // chmod 0755 before promoting.
            let mut perms = fs::metadata(&staged)?.permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&staged, perms)?;
            Self::ensure_program_starts(&staged)?;
            let dst = install_dir.join(&name);
            std::fs::rename(&staged, &dst)
                .map_err(|e| anyhow!("rename {staged:?} -> {dst:?} failed: {e}"))?;
            info!("Installed (atomic rename): {:?}", dst);
        }
        Ok(())
    }

    /// Windows variant: rename fails if the destination exists, so remove-then
    /// -rename, falling back to copy+delete.
    #[cfg(not(unix))]
    fn promote_staged_binaries(staging: &Path, install_dir: &Path, bin_name: &str) -> Result<()> {
        for name in [bin_name.to_string(), bin_name.replace('_', "-")] {
            let staged = staging.join(&name);
            if !staged.exists() {
                continue;
            }
            Self::ensure_program_starts(&staged)?;
            let dst = install_dir.join(&name);
            let _ = std::fs::remove_file(&dst);
            std::fs::rename(&staged, &dst).or_else(|_| {
                std::fs::copy(&staged, &dst)?;
                std::fs::remove_file(&staged)
            })?;
            info!("Installed: {:?}", dst);
        }
        Ok(())
    }

    /// Read first few bytes of a file to detect format
    fn read_file_magic(file: &std::fs::File) -> Result<Vec<u8>> {
        use std::io::Read;
        let mut buffer = [0u8; 16];
        let mut handle = file.try_clone()?;
        handle.read_exact(&mut buffer)?;
        Ok(buffer.to_vec())
    }

    /// Check if bytes indicate an archive format
    fn is_archive(bytes: &[u8]) -> bool {
        // ZIP magic number: PK\x03\x04
        if bytes.starts_with(&[0x50, 0x4B, 0x03, 0x04]) {
            return true;
        }

        // gzip magic number: \x1f\x8b
        if bytes.starts_with(&[0x1F, 0x8B]) {
            return true;
        }

        false
    }

    /// Extract a ZIP archive to the target directory
    fn extract_zip(archive_path: &Path, target_dir: &Path) -> Result<()> {
        use zip::ZipArchive;

        let file = fs::File::open(archive_path)?;
        let mut archive = ZipArchive::new(file)?;

        for i in 0..archive.len() {
            let mut file = archive.by_index(i)?;
            let name = file.name()?.to_string();
            let is_directory = name.ends_with('/');

            // The path the entry is written to must stay inside the target
            // directory. `mangled_name` only sanitises the characters of the
            // file name - a `../../etc/passwd` entry still escapes the target
            // when it is joined onto it - so the archive's own
            // traversal-safe name is used, and an entry without one is skipped.
            let Some(safe_name) = file.enclosed_name() else {
                warn!(
                    "Skipping '{name}' in {}: the path escapes the target directory",
                    archive_path.display()
                );
                continue;
            };
            let outpath = target_dir.join(safe_name);

            if is_directory {
                fs::create_dir_all(&outpath)?;
            } else {
                if let Some(parent) = outpath.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut outfile = fs::File::create(&outpath)?;
                std::io::copy(&mut file, &mut outfile)?;
            }
        }

        Ok(())
    }

    /// Extract a tar.gz archive to the target directory
    fn extract_tarball(archive_path: &Path, target_dir: &Path, bin_name: &str) -> Result<()> {
        use flate2::read::GzDecoder;
        use tar::Archive;

        let file = fs::File::open(archive_path)?;
        let decoder = GzDecoder::new(file);
        let mut archive = Archive::new(decoder);

        // Extract the binary from the archive
        // The binary should be at the root of the archive
        for entry in archive.entries()? {
            let mut entry = entry?;
            let path = entry.path()?;

            // Only extract the main binary, not directory structure
            if let Some(file_name) = path.file_name()
                && file_name.to_str() == Some(bin_name)
            {
                let outpath = target_dir.join(bin_name);
                let mut outfile = fs::File::create(&outpath)?;
                std::io::copy(&mut entry, &mut outfile)?;
                info!("Extracted binary to {:?}", outpath);
                break;
            }
        }

        Ok(())
    }

    /// Check for update and install if available with signature verification.
    ///
    /// Dispatches by backend. The R2 path checks the manifest, then installs
    /// via `update_r2()`, with GitHub fallback controlled by
    /// [`UpdaterConfig::github_fallback`].
    pub async fn check_and_update(&self) -> Result<UpdateStatus> {
        if let Some(status) = self.managed_status() {
            return Ok(status);
        }
        match self.config.backend {
            UpdateBackend::R2 => self.check_and_update_r2().await,
            UpdateBackend::GitHub => self.check_and_update_github().await,
        }
    }

    /// `check_and_update` for the R2 backend: manifest check then R2 install,
    /// with optional GitHub fallback on transport failure.
    async fn check_and_update_r2(&self) -> Result<UpdateStatus> {
        match self.check_update_r2().await {
            Err(error) if self.config.github_fallback => {
                warn!("R2 update check failed ({error}); falling back to GitHub backend");
                self.check_and_update_github().await
            }
            Err(error) => Ok(UpdateStatus::Failed(format!(
                "R2 update check failed and GitHub fallback is disabled: {error}"
            ))),
            Ok(UpdateStatus::Available {
                current_version,
                latest_version,
            }) => {
                info!(
                    "Update available: {} -> {}, installing...",
                    current_version, latest_version
                );
                match self.update_r2().await {
                    Ok(status) => Ok(status),
                    Err(e) if self.config.github_fallback => {
                        warn!("R2 install failed ({e}); falling back to GitHub backend");
                        self.update_github().await
                    }
                    Err(error) => Ok(UpdateStatus::Failed(format!(
                        "R2 update failed and GitHub fallback is disabled: {error}"
                    ))),
                }
            }
            Ok(status) => Ok(status),
        }
    }

    /// `check_and_update` for the GitHub backend (pre-existing behaviour).
    async fn check_and_update_github(&self) -> Result<UpdateStatus> {
        match self.check_update_github().await? {
            UpdateStatus::Available {
                current_version,
                latest_version,
            } => {
                info!(
                    "Update available: {} -> {}, installing...",
                    current_version, latest_version
                );
                self.update_with_verification().await
            }
            status => Ok(status),
        }
    }
}

/// Convenience function to create an updater and check for updates
pub async fn check_for_updates(bin_name: impl Into<String>) -> Result<UpdateStatus> {
    let config = UpdaterConfig::new(bin_name);
    let updater = TerraphimUpdater::new(config);
    updater.check_update().await
}

/// Convenience function to create an updater and install updates
pub async fn update_binary(bin_name: impl Into<String>) -> Result<UpdateStatus> {
    let config = UpdaterConfig::new(bin_name);
    let updater = TerraphimUpdater::new(config);
    updater.check_and_update().await
}

/// Convenience function with progress disabled (useful for automated environments)
pub async fn update_binary_silent(bin_name: impl Into<String>) -> Result<UpdateStatus> {
    let config = UpdaterConfig::new(bin_name).with_progress(false);
    let updater = TerraphimUpdater::new(config);
    updater.check_and_update().await
}

/// Check for updates automatically using self_update backend
///
/// This is a simplified function that leverages self_update's GitHub backend
/// to check for available updates without installing them.
///
/// # Arguments
/// * `bin_name` - Name of the binary (e.g., "terraphim")
/// * `current_version` - Current version of the binary (e.g., "1.0.0")
///
/// # Returns
/// * `Ok(UpdateStatus)` - Status indicating if an update is available
/// * `Err(anyhow::Error)` - Error if the check fails
///
/// # Example
/// ```no_run
/// use terraphim_update::check_for_updates_auto;
///
/// async {
///     let status = check_for_updates_auto("terraphim", "1.0.0").await?;
///     println!("Update status: {}", status);
///     Ok::<(), anyhow::Error>(())
/// };
/// ```
pub async fn check_for_updates_auto(bin_name: &str, current_version: &str) -> Result<UpdateStatus> {
    check_for_updates_auto_with_policy(
        bin_name,
        current_version,
        &policy::detect_update_policy_default(),
    )
    .await
}

/// Same as [`check_for_updates_auto`], but with an explicit, injected
/// [`policy::UpdatePolicy`] (Gitea #247). `check_for_updates_auto` delegates
/// here after resolving the real policy; this is the seam tests use to
/// exercise the `PackageManaged` short-circuit -- before any
/// `spawn_blocking`, `platform::get_binary_path` (which can create
/// `~/.local/bin`), or self_update GitHub network call -- without touching
/// real `/usr` state.
///
/// Every caller of `check_for_updates_auto` (REPL `/update check`,
/// `terraphim-cli check-update`, [`check_for_updates_startup`], and the
/// update scheduler's periodic check in [`start_update_scheduler`]) is
/// covered transitively by this guard.
pub async fn check_for_updates_auto_with_policy(
    bin_name: &str,
    current_version: &str,
    policy: &policy::UpdatePolicy,
) -> Result<UpdateStatus> {
    check_for_updates_auto_with_detector(
        bin_name,
        current_version,
        policy,
        policy::detect_update_policy_default,
        GitHubSource::from_env(),
    )
    .await
}

/// Internal detector seam used to re-check package-manager ownership directly
/// before dispatching any network work.
async fn check_for_updates_auto_with_detector<D>(
    bin_name: &str,
    current_version: &str,
    policy: &policy::UpdatePolicy,
    detect_policy: D,
    source: GitHubSource,
) -> Result<UpdateStatus>
where
    D: FnOnce() -> policy::UpdatePolicy,
{
    if let policy::UpdatePolicy::PackageManaged {
        manager,
        update_command,
    } = policy
    {
        info!(
            "Package-managed install ({}); skipping update check for {} v{}",
            manager.name(),
            bin_name,
            current_version
        );
        return Ok(UpdateStatus::PackageManaged {
            manager: *manager,
            update_command: update_command.clone(),
        });
    }

    if let policy::UpdatePolicy::PackageManaged {
        manager,
        update_command,
    } = detect_policy()
    {
        info!(
            "Package-managed install ({}); skipping update check for {} v{}",
            manager.name(),
            bin_name,
            current_version
        );
        return Ok(UpdateStatus::PackageManaged {
            manager,
            update_command,
        });
    }

    info!("Checking for updates: {} v{}", bin_name, current_version);

    let bin_name = bin_name.to_string();
    let current_version = current_version.to_string();

    let result = tokio::task::spawn_blocking(move || {
        match source.builder(&bin_name, &current_version)?.build() {
            Ok(updater) => match updater.get_latest_release() {
                Ok(releases) => {
                    let latest_version = releases
                        .latest()
                        .map(|release| release.version().to_string())
                        .ok_or_else(|| anyhow!("No release found"))?;

                    match is_newer_version_static(&latest_version, &current_version) {
                        Ok(true) => Ok::<UpdateStatus, anyhow::Error>(UpdateStatus::Available {
                            current_version,
                            latest_version,
                        }),
                        Ok(false) => Ok::<UpdateStatus, anyhow::Error>(UpdateStatus::UpToDate(
                            current_version,
                        )),
                        Err(e) => Err(e),
                    }
                }
                Err(e) => Ok(UpdateStatus::Failed(format!(
                    "Check failed: {}",
                    source.describe_error(&e.to_string())
                ))),
            },
            Err(e) => Ok(UpdateStatus::Failed(format!("Configuration error: {}", e))),
        }
    })
    .await;

    match result {
        Ok(update_result) => update_result,
        Err(e) => {
            error!("Failed to spawn blocking task: {}", e);
            Ok(UpdateStatus::Failed(format!("Task spawn error: {}", e)))
        }
    }
}

/// Check for updates on application startup
///
/// This function performs a non-blocking update check on startup
/// and logs a warning if the check fails (doesn't interrupt startup).
///
/// # Arguments
/// * `bin_name` - Name of the binary (e.g., "terraphim-agent")
///
/// # Returns
/// * `Ok(UpdateStatus)` - Status of update check
/// * `Err(anyhow::Error)` - Error if check fails
///
/// # Example
/// ```no_run
/// use terraphim_update::check_for_updates_startup;
///
/// async {
///     if let Err(e) = check_for_updates_startup("terraphim-agent").await {
///         eprintln!("Update check failed: {}", e);
///     }
///     Ok::<(), anyhow::Error>(())
/// };
/// ```
pub async fn check_for_updates_startup(bin_name: &str) -> Result<UpdateStatus> {
    let current_version = env!("CARGO_PKG_VERSION");
    check_for_updates_auto(bin_name, current_version).await
}

/// Start the update scheduler
///
/// This function starts a background task that periodically checks for updates
/// and sends notifications through a callback when updates are available.
///
/// # Arguments
/// * `bin_name` - Name of the binary (e.g., "terraphim-agent")
/// * `current_version` - Current version of the binary
/// * `callback` - Function to call when an update is available
///
/// # Returns
/// * `Ok(JoinHandle<()>)` - Handle to the scheduler task (can be used to abort)
/// * `Err(anyhow::Error)` - Error if scheduler fails to start
///
/// # Example
/// ```no_run
/// use terraphim_update::start_update_scheduler;
///
/// async {
///     let handle = start_update_scheduler(
///         "terraphim-agent",
///         "1.0.0",
///         Box::new(|update_info| {
///             println!("Update available: {}", update_info.latest_version);
///         })
///     ).await?;
///     # Ok::<(), anyhow::Error>(())
/// };
/// ```
pub async fn start_update_scheduler(
    bin_name: &str,
    current_version: &str,
    callback: Box<dyn Fn(UpdateAvailableInfo) + Send + Sync>,
) -> Result<tokio::task::JoinHandle<()>> {
    use crate::config::UpdateConfig;
    use crate::scheduler::{UpdateCheckResult, UpdateScheduler};
    use std::sync::Arc;

    let config = UpdateConfig::default();

    let bin_name_clone = bin_name.to_string();
    let current_version_clone = current_version.to_string();

    let check_fn = Arc::new(move || -> anyhow::Result<UpdateCheckResult> {
        let status = {
            let bin_name = bin_name_clone.clone();
            let current_version = current_version_clone.clone();

            tokio::task::block_in_place(|| {
                let rt = tokio::runtime::Runtime::new()?;
                rt.block_on(async { check_for_updates_auto(&bin_name, &current_version).await })
            })
        }?;

        match status {
            UpdateStatus::Available {
                current_version,
                latest_version,
            } => Ok(UpdateCheckResult::UpdateAvailable {
                current_version,
                latest_version,
            }),
            UpdateStatus::UpToDate(_) => Ok(UpdateCheckResult::UpToDate),
            UpdateStatus::Failed(error) => Ok(UpdateCheckResult::Failed { error }),
            _ => Ok(UpdateCheckResult::UpToDate),
        }
    });

    let mut scheduler = UpdateScheduler::new(Arc::new(config), check_fn);
    let mut receiver = scheduler.create_notification_channel()?;

    scheduler.start().await?;

    let callback = Arc::new(callback);

    let handle = tokio::spawn(async move {
        while let Some(notification) = receiver.recv().await {
            match notification {
                crate::scheduler::UpdateNotification::UpdateAvailable {
                    current_version,
                    latest_version,
                } => {
                    callback(UpdateAvailableInfo {
                        current_version: current_version.clone(),
                        latest_version: latest_version.clone(),
                    });
                }
                crate::scheduler::UpdateNotification::CheckFailed { error } => {
                    tracing::warn!("Update check failed: {}", error);
                }
                crate::scheduler::UpdateNotification::Stopped => {
                    break;
                }
            }
        }
    });

    Ok(handle)
}

/// Information about an available update (for callback)
#[derive(Debug, Clone)]
pub struct UpdateAvailableInfo {
    pub current_version: String,
    pub latest_version: String,
}

/// Backup the current binary with a version suffix
///
/// Creates a backup of the binary before updating, allowing rollback
/// if the update fails.
///
/// # Arguments
/// * `binary_path` - Path to the binary to backup
/// * `version` - Version string to use in backup filename
///
/// # Returns
/// * `Ok(PathBuf)` - Path to the backup file
/// * `Err(anyhow::Error)` - Error if backup fails
///
/// # Example
/// ```no_run
/// use terraphim_update::backup_binary;
/// use std::path::Path;
///
/// let backup = backup_binary(Path::new("/usr/local/bin/terraphim"), "1.0.0")?;
/// println!("Backup created at: {:?}", backup);
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn backup_binary(binary_path: &Path, version: &str) -> Result<PathBuf> {
    info!(
        "Backing up binary at {:?} with version {}",
        binary_path, version
    );

    if !binary_path.exists() {
        anyhow::bail!("Binary not found at {:?}", binary_path);
    }

    let backup_path = binary_path.with_extension(format!("bak-{}", version));

    fs::copy(binary_path, &backup_path)?;

    info!("Backup created at {:?}", backup_path);
    Ok(backup_path)
}

/// Rollback to a previous version from backup
///
/// Restores a backed-up binary to the original location.
///
/// # Arguments
/// * `backup_path` - Path to the backup file
/// * `target_path` - Path where to restore the binary
///
/// # Returns
/// * `Ok(())` - Success
/// * `Err(anyhow::Error)` - Error if rollback fails
///
/// # Example
/// ```no_run
/// use terraphim_update::rollback;
/// use std::path::Path;
///
/// rollback(
///     Path::new("/usr/local/bin/terraphim.bak-1.0.0"),
///     Path::new("/usr/local/bin/terraphim")
/// )?;
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn rollback(backup_path: &Path, target_path: &Path) -> Result<()> {
    info!("Rolling back from {:?} to {:?}", backup_path, target_path);

    if !backup_path.exists() {
        anyhow::bail!("Backup not found at {:?}", backup_path);
    }

    fs::copy(backup_path, target_path)?;

    info!("Rollback completed successfully");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn test_version_comparison() {
        // Test basic version comparisons
        assert!(is_newer_version_static("1.1.0", "1.0.0").unwrap());
        assert!(is_newer_version_static("2.0.0", "1.9.9").unwrap());
        assert!(is_newer_version_static("1.0.1", "1.0.0").unwrap());

        // Test equal versions
        assert!(!is_newer_version_static("1.0.0", "1.0.0").unwrap());

        // Test older versions
        assert!(!is_newer_version_static("1.0.0", "1.1.0").unwrap());
        assert!(!is_newer_version_static("1.9.9", "2.0.0").unwrap());

        // Test with v prefix
        assert!(is_newer_version_static("v1.1.0", "v1.0.0").unwrap());
        assert!(is_newer_version_static("1.1.0", "v1.0.0").unwrap());
        assert!(is_newer_version_static("v1.1.0", "1.0.0").unwrap());
    }

    #[tokio::test]
    async fn test_updater_config() {
        let config = UpdaterConfig::new("test-binary")
            .with_version("1.0.0")
            .with_progress(false);

        assert_eq!(config.bin_name, "test-binary");
        assert_eq!(config.current_version, "1.0.0");
        assert!(!config.show_progress);
        assert_eq!(config.repo_owner, "terraphim");
        // Regression guard: releases live on terraphim-clients, not terraphim-ai.
        assert_eq!(config.repo_name, "terraphim-clients");
        assert_eq!(config.backend, UpdateBackend::R2);
        assert!(config.github_fallback);
        assert_eq!(config.manifest.base_url, "https://downloads.terraphim.ai");
        assert_eq!(config.auth_token, github_token_from_env());
    }

    #[test]
    fn test_default_backend_is_r2() {
        let config = UpdaterConfig::new("test-binary");
        assert_eq!(config.backend, UpdateBackend::R2);
    }

    #[test]
    fn test_with_backend_builder() {
        let config = UpdaterConfig::new("test-binary").with_backend(UpdateBackend::GitHub);
        assert_eq!(config.backend, UpdateBackend::GitHub);
    }

    #[test]
    fn test_with_manifest_base_url_builder() {
        let config =
            UpdaterConfig::new("test-binary").with_manifest_base_url("https://staging.example.com");
        assert_eq!(config.manifest.base_url, "https://staging.example.com");
        assert_eq!(
            config.manifest.manifest_url(),
            "https://staging.example.com/test-binary/stable-v2.json"
        );
    }

    #[test]
    fn test_with_auth_token_builder() {
        let config = UpdaterConfig::new("test-binary").with_auth_token("ghp_123");
        assert_eq!(config.auth_token.as_deref(), Some("ghp_123"));

        let empty = UpdaterConfig::new("test-binary").with_auth_token("");
        assert!(empty.auth_token.is_none());
    }

    #[test]
    fn test_backup_binary() {
        // Create a temporary file to simulate a binary
        let mut temp_file = NamedTempFile::new().unwrap();
        writeln!(temp_file, "test binary content").unwrap();

        let binary_path = temp_file.path();
        let version = "1.0.0";

        let backup_path = backup_binary(binary_path, version).unwrap();

        // Verify backup was created
        assert!(backup_path.exists());
        assert!(backup_path.to_string_lossy().contains("bak-1.0.0"));

        // Verify backup has same content
        let original_content = fs::read_to_string(binary_path).unwrap();
        let backup_content = fs::read_to_string(&backup_path).unwrap();
        assert_eq!(original_content, backup_content);

        // Clean up backup
        fs::remove_file(&backup_path).unwrap();
    }

    #[test]
    fn test_backup_binary_nonexistent() {
        let nonexistent_path = Path::new("/nonexistent/path/to/binary");

        let result = backup_binary(nonexistent_path, "1.0.0");
        assert!(result.is_err());
    }

    #[test]
    fn test_rollback() {
        // Create a temporary file to simulate a backup
        let mut backup_file = NamedTempFile::new().unwrap();
        writeln!(backup_file, "backup content").unwrap();

        let backup_path = backup_file.path();

        // Create target path
        let mut target_file = NamedTempFile::new().unwrap();
        writeln!(target_file, "original content").unwrap();
        let target_path = target_file.path();

        // Perform rollback
        rollback(backup_path, target_path).unwrap();

        // Verify target now has backup content
        let target_content = fs::read_to_string(target_path).unwrap();
        assert_eq!(target_content, "backup content\n");
    }

    #[test]
    fn test_rollback_nonexistent() {
        let nonexistent_backup = Path::new("/nonexistent/backup.bak");
        let temp_file = NamedTempFile::new().unwrap();
        let target_path = temp_file.path();

        let result = rollback(nonexistent_backup, target_path);
        assert!(result.is_err());
    }

    #[test]
    fn test_backup_and_rollback_roundtrip() {
        // Create original binary
        let mut original_file = NamedTempFile::new().unwrap();
        writeln!(original_file, "original binary v1.0.0").unwrap();
        let original_path = original_file.path();

        // Create backup
        let backup_path = backup_binary(original_path, "1.0.0").unwrap();

        // Modify original (simulate update)
        fs::write(original_path, "updated binary v1.1.0").unwrap();

        // Verify original changed
        assert_eq!(
            fs::read_to_string(original_path).unwrap(),
            "updated binary v1.1.0"
        );

        // Rollback
        rollback(&backup_path, original_path).unwrap();

        // Verify original restored
        assert_eq!(
            fs::read_to_string(original_path).unwrap(),
            "original binary v1.0.0\n"
        );

        // Clean up backup
        fs::remove_file(&backup_path).unwrap();
    }

    #[tokio::test]
    async fn test_check_for_updates_auto() {
        // This test will make actual API calls to GitHub
        // It's useful for manual testing but may be flaky in CI
        let status = check_for_updates_auto("terraphim", "0.0.1").await;

        match status {
            Ok(UpdateStatus::Available {
                current_version,
                latest_version,
            }) => {
                assert_eq!(current_version, "0.0.1");
                assert_ne!(current_version, latest_version);
            }
            Ok(UpdateStatus::UpToDate(version)) => {
                assert_eq!(version, "0.0.1");
            }
            Ok(UpdateStatus::Failed(_)) => {
                // This is acceptable if GitHub API is unavailable
            }
            _ => {}
        }
    }

    #[test]
    fn test_is_newer_version_static() {
        // Test basic comparisons
        assert!(is_newer_version_static("2.0.0", "1.0.0").unwrap());
        assert!(is_newer_version_static("1.1.0", "1.0.0").unwrap());
        assert!(is_newer_version_static("1.0.1", "1.0.0").unwrap());

        // Test equal versions
        assert!(!is_newer_version_static("1.0.0", "1.0.0").unwrap());

        // Test older versions
        assert!(!is_newer_version_static("1.0.0", "2.0.0").unwrap());
        assert!(!is_newer_version_static("1.0.0", "1.1.0").unwrap());

        // Test with v prefix
        assert!(is_newer_version_static("v2.0.0", "v1.0.0").unwrap());
        assert!(!is_newer_version_static("v1.0.0", "v2.0.0").unwrap());
    }

    #[test]
    fn test_update_status_display() {
        let up_to_date = UpdateStatus::UpToDate("1.0.0".to_string());
        assert!(up_to_date.to_string().contains("1.0.0"));

        let updated = UpdateStatus::Updated {
            from_version: "1.0.0".to_string(),
            to_version: "2.0.0".to_string(),
        };
        assert!(updated.to_string().contains("1.0.0"));
        assert!(updated.to_string().contains("2.0.0"));

        let available = UpdateStatus::Available {
            current_version: "1.0.0".to_string(),
            latest_version: "2.0.0".to_string(),
        };
        assert!(available.to_string().contains("1.0.0"));
        assert!(available.to_string().contains("2.0.0"));

        let failed = UpdateStatus::Failed("test error".to_string());
        assert!(failed.to_string().contains("test error"));

        let package_managed = UpdateStatus::PackageManaged {
            manager: crate::policy::PackageManager::Pacman,
            update_command: "sudo pacman -Syu".to_string(),
        };
        assert!(package_managed.to_string().contains("sudo pacman -Syu"));
    }

    #[test]
    fn test_updater_config_default_policy_is_self_managed_in_test_env() {
        // The test binary does not have a matching per-binary receipt under
        // its canonical prefix, so the default constructor must resolve to
        // SelfManaged.
        let config = UpdaterConfig::new("test-binary");
        assert_eq!(config.policy, crate::policy::UpdatePolicy::SelfManaged);
    }

    #[test]
    fn test_with_policy_builder_injects_package_managed() {
        let policy = crate::policy::UpdatePolicy::PackageManaged {
            manager: crate::policy::PackageManager::Pacman,
            update_command: "sudo pacman -Syu".to_string(),
        };
        let config = UpdaterConfig::new("test-binary").with_policy(policy.clone());
        assert_eq!(config.policy, policy);
    }

    #[tokio::test]
    async fn update_r2_honors_configured_managed_policy_before_manifest_fetch() {
        let config = UpdaterConfig::new("terraphim-agent")
            .with_policy(crate::policy::UpdatePolicy::PackageManaged {
                manager: crate::policy::PackageManager::Pacman,
                update_command: "sudo pacman -Syu".to_string(),
            })
            .with_manifest_base_url("http://127.0.0.1:9");
        let updater = TerraphimUpdater::new(config);

        let status = updater.update_r2().await.expect("update_r2");

        assert!(
            matches!(status, UpdateStatus::PackageManaged { .. }),
            "expected PackageManaged before manifest fetch, got {status:?}"
        );
    }

    #[test]
    fn evaluate_version_returns_available_or_up_to_date() {
        let status = TerraphimUpdater::evaluate_version("1.1.0", "1.0.0").unwrap();
        assert!(matches!(
            status,
            UpdateStatus::Available {
                current_version,
                latest_version,
            } if current_version == "1.0.0" && latest_version == "1.1.0"
        ));
        let status = TerraphimUpdater::evaluate_version("v1.0.0", "1.0.0").unwrap();
        assert!(matches!(status, UpdateStatus::UpToDate(version) if version == "1.0.0"));
        assert!(TerraphimUpdater::evaluate_version("invalid", "1.0.0").is_err());
    }

    #[tokio::test]
    async fn check_for_updates_auto_with_self_managed_hint_redetects_before_dispatch() {
        let status = check_for_updates_auto_with_detector(
            "terraphim-agent",
            "0.0.1",
            &crate::policy::UpdatePolicy::SelfManaged,
            || crate::policy::UpdatePolicy::PackageManaged {
                manager: crate::policy::PackageManager::Pacman,
                update_command: "sudo pacman -Syu".to_string(),
            },
            GitHubSource::from_env(),
        )
        .await
        .expect("check should short-circuit");

        assert!(
            matches!(status, UpdateStatus::PackageManaged { .. }),
            "expected live PackageManaged detection before update dispatch, got {status:?}"
        );
    }

    #[tokio::test]
    async fn check_for_updates_auto_with_package_managed_hint_does_not_redetect() {
        let status = check_for_updates_auto_with_detector(
            "terraphim-agent",
            "0.0.1",
            &crate::policy::UpdatePolicy::PackageManaged {
                manager: crate::policy::PackageManager::Pacman,
                update_command: "sudo pacman -Syu".to_string(),
            },
            || panic!("detector must not run for an injected PackageManaged policy"),
            GitHubSource::from_env(),
        )
        .await
        .expect("check should short-circuit");

        assert!(
            matches!(status, UpdateStatus::PackageManaged { .. }),
            "expected injected PackageManaged status, got {status:?}"
        );
    }

    // --- GitHub source: token, repository and error wording (terraphim-ai#3428) ---

    const TEST_TOKEN: &str = "test-token-3428";
    const LATEST_RELEASE_PATH: &str = "/repos/terraphim/terraphim-clients/releases/latest";

    /// A real local HTTP server that answers every request with one fixed
    /// status and body, and records each request head (lowercased).
    struct RecordingServer {
        url: String,
        requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl RecordingServer {
        fn new(status: u16, body: &str) -> Self {
            use std::io::{Read, Write};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            let url = format!("http://{}", listener.local_addr().expect("addr"));
            let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let recorded = requests.clone();
            let body = body.to_string();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { break };
                    let mut head = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => head.extend_from_slice(&buf[..n]),
                        }
                    }
                    recorded
                        .lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&head).to_lowercase());
                    let response = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                }
            });
            Self { url, requests }
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    fn release_json(tag: &str) -> String {
        format!(
            r#"{{"tag_name":"{tag}","name":"{tag}","created_at":"2026-10-04T22:20:41Z","assets":[]}}"#
        )
    }

    fn local_source(server: &RecordingServer, token: Option<&str>) -> GitHubSource {
        GitHubSource {
            repo_owner: DEFAULT_REPO_OWNER.to_string(),
            repo_name: DEFAULT_REPO_NAME.to_string(),
            auth_token: token.map(str::to_string),
            api_url: Some(server.url.clone()),
        }
    }

    fn assert_single_release_request(server: &RecordingServer, token: Option<&str>) {
        assert_single_request(server, &format!("{LATEST_RELEASE_PATH} "), token);
    }

    /// Exactly one API request was made, its path starts with `path_prefix`,
    /// and it carried `token` (or no auth header at all).
    fn assert_single_request(server: &RecordingServer, path_prefix: &str, token: Option<&str>) {
        let requests = server.requests();
        assert_eq!(requests.len(), 1, "expected one API request: {requests:?}");
        let request = &requests[0];
        assert!(
            request.starts_with(&format!("get {path_prefix}")),
            "wrong endpoint: {request}"
        );
        match token {
            Some(token) => assert!(
                request.contains(&format!("authorization: token {token}")),
                "token not sent: {request}"
            ),
            None => assert!(
                !request.contains("authorization:"),
                "unexpected auth header: {request}"
            ),
        }
    }

    #[test]
    fn verified_update_release_lookup_sends_auth_token() {
        let server = RecordingServer::new(200, &release_json("v9.9.9"));

        let release = TerraphimUpdater::get_latest_release_info(
            &local_source(&server, Some(TEST_TOKEN)),
            "terraphim_agent",
            "1.0.0",
        )
        .expect("release info");

        assert_eq!(release.version(), "9.9.9");
        assert_single_release_request(&server, Some(TEST_TOKEN));
    }

    #[test]
    fn release_lookup_without_token_sends_no_auth_header() {
        let server = RecordingServer::new(200, &release_json("v9.9.9"));

        TerraphimUpdater::get_latest_release_info(
            &local_source(&server, None),
            "terraphim-agent",
            "1.0.0",
        )
        .expect("release info");

        assert_single_release_request(&server, None);
    }

    #[test]
    fn verified_update_403_with_token_does_not_suggest_setting_one() {
        let server = RecordingServer::new(403, r#"{"message":"API rate limit exceeded"}"#);

        let status = TerraphimUpdater::update_with_verification_blocking(
            &local_source(&server, Some(TEST_TOKEN)),
            "terraphim-agent",
            "1.0.0",
            false,
        )
        .expect("status");

        let UpdateStatus::Failed(message) = status else {
            panic!("expected Failed, got {status:?}");
        };
        assert!(
            message.starts_with("Failed to get release info: "),
            "{message}"
        );
        assert!(message.contains("auth token was sent"), "{message}");
        assert!(!message.contains("Set GITHUB_TOKEN"), "{message}");
        assert!(!message.contains(TEST_TOKEN), "token leaked: {message}");
        assert_single_release_request(&server, Some(TEST_TOKEN));
    }

    #[tokio::test]
    async fn auto_check_queries_release_repo_with_token() {
        let server = RecordingServer::new(200, &release_json("v9.9.9"));

        let status = check_for_updates_auto_with_detector(
            "terraphim-agent",
            "1.0.0",
            &crate::policy::UpdatePolicy::SelfManaged,
            || crate::policy::UpdatePolicy::SelfManaged,
            local_source(&server, Some(TEST_TOKEN)),
        )
        .await
        .expect("status");

        assert!(
            matches!(&status, UpdateStatus::Available { latest_version, .. } if latest_version == "9.9.9"),
            "expected 9.9.9 available, got {status:?}"
        );
        assert_single_release_request(&server, Some(TEST_TOKEN));
    }

    /// GitHub-backend config pointing at `server`, with the token supplied via
    /// config (as `UpdaterConfig::new` does from `GITHUB_TOKEN`).
    fn github_config(server: &RecordingServer) -> UpdaterConfig {
        UpdaterConfig::new("terraphim-agent")
            .with_version("1.0.0")
            .with_backend(UpdateBackend::GitHub)
            .with_github_api_url(server.url.clone())
            .with_auth_token(TEST_TOKEN)
            .with_progress(false)
            .with_policy(crate::policy::UpdatePolicy::SelfManaged)
    }

    #[tokio::test]
    async fn check_update_sends_config_token() {
        let server = RecordingServer::new(200, &release_json("v9.9.9"));

        let status = TerraphimUpdater::new(github_config(&server))
            .check_update()
            .await
            .expect("status");

        assert!(
            matches!(&status, UpdateStatus::Available { latest_version, .. } if latest_version == "9.9.9"),
            "expected 9.9.9 available, got {status:?}"
        );
        assert_single_release_request(&server, Some(TEST_TOKEN));
    }

    #[tokio::test]
    async fn check_update_403_with_token_reports_token_was_sent() {
        let server = RecordingServer::new(403, r#"{"message":"Bad credentials"}"#);

        let status = TerraphimUpdater::new(github_config(&server))
            .check_update()
            .await
            .expect("status");

        let UpdateStatus::Failed(message) = status else {
            panic!("expected Failed, got {status:?}");
        };
        assert!(message.contains("auth token was sent"), "{message}");
        assert_single_release_request(&server, Some(TEST_TOKEN));
    }

    /// The reported bug: `check-update` authenticated but the verified
    /// `update` path dropped the token and failed with 403.
    #[tokio::test]
    async fn update_with_verification_sends_config_token() {
        let server = RecordingServer::new(403, r#"{"message":"API rate limit exceeded"}"#);

        let status = TerraphimUpdater::new(github_config(&server))
            .update_with_verification()
            .await
            .expect("status");

        let UpdateStatus::Failed(message) = status else {
            panic!("expected Failed, got {status:?}");
        };
        assert!(message.contains("auth token was sent"), "{message}");
        assert_single_release_request(&server, Some(TEST_TOKEN));
    }

    #[tokio::test]
    async fn update_sends_config_token() {
        let server = RecordingServer::new(403, r#"{"message":"API rate limit exceeded"}"#);

        let status = TerraphimUpdater::new(github_config(&server))
            .update()
            .await
            .expect("status");

        assert!(
            matches!(status, UpdateStatus::Failed(_)),
            "expected Failed, got {status:?}"
        );
        // self_update's install path lists releases rather than asking for /latest
        assert_single_request(
            &server,
            "/repos/terraphim/terraphim-clients/releases",
            Some(TEST_TOKEN),
        );
    }

    #[test]
    fn github_source_from_config_carries_repo_and_token() {
        let config = UpdaterConfig::new("terraphim-agent").with_auth_token(TEST_TOKEN);

        let source = GitHubSource::from_config(&config);

        assert_eq!(source.repo_owner, DEFAULT_REPO_OWNER);
        assert_eq!(source.repo_name, DEFAULT_REPO_NAME);
        assert_eq!(source.auth_token.as_deref(), Some(TEST_TOKEN));
        assert!(source.api_url.is_none());
    }

    /// The auto-check path builds its source from the environment; it must
    /// target the release repo, not the old `terraphim-ai` one.
    #[test]
    fn github_source_from_env_targets_release_repo() {
        let source = GitHubSource::from_env();

        assert_eq!(source.repo_owner, "terraphim");
        assert_eq!(source.repo_name, "terraphim-clients");
        assert_eq!(source.auth_token, github_token_from_env());
        assert!(source.api_url.is_none());
    }

    #[test]
    fn first_token_prefers_first_non_blank_and_trims() {
        let s = |v: &str| Some(v.to_string());
        assert_eq!(first_token([s(" a "), s("b")]), s("a"));
        assert_eq!(first_token([None, s("gh")]), s("gh"));
        assert_eq!(first_token([s("  "), s("gh")]), s("gh"));
        assert_eq!(first_token::<2>([None, None]), None);
    }

    #[test]
    fn describe_error_only_suggests_token_when_none_sent() {
        let mut source = GitHubSource::from_env();
        let forbidden = "api request failed with status: 403";

        source.auth_token = None;
        assert!(
            source
                .describe_error(forbidden)
                .contains("Set GITHUB_TOKEN")
        );

        source.auth_token = Some(TEST_TOKEN.to_string());
        let with_token = source.describe_error(forbidden);
        assert!(with_token.contains("auth token was sent"));
        assert!(!with_token.contains("Set GITHUB_TOKEN"));

        assert_eq!(
            source.describe_error("connection refused"),
            "connection refused"
        );
    }

    #[test]
    fn managed_status_injects_detector_without_global_test_state() {
        let status = TerraphimUpdater::managed_status_with_detector(
            &crate::policy::UpdatePolicy::SelfManaged,
            || crate::policy::UpdatePolicy::PackageManaged {
                manager: crate::policy::PackageManager::Pacman,
                update_command: "sudo pacman -Syu".to_string(),
            },
        );

        assert!(
            matches!(status, Some(UpdateStatus::PackageManaged { .. })),
            "expected injected PackageManaged status, got {status:?}"
        );
    }

    #[test]
    fn managed_status_does_not_call_detector_for_configured_managed_policy() {
        let status = TerraphimUpdater::managed_status_with_detector(
            &crate::policy::UpdatePolicy::PackageManaged {
                manager: crate::policy::PackageManager::Pacman,
                update_command: "sudo pacman -Syu".to_string(),
            },
            || panic!("detector must not run for configured PackageManaged policy"),
        );

        assert!(
            matches!(status, Some(UpdateStatus::PackageManaged { .. })),
            "expected configured PackageManaged status, got {status:?}"
        );
    }

    #[test]
    fn managed_status_returns_none_when_detector_is_self_managed() {
        let status = TerraphimUpdater::managed_status_with_detector(
            &crate::policy::UpdatePolicy::SelfManaged,
            || crate::policy::UpdatePolicy::SelfManaged,
        );

        assert!(
            status.is_none(),
            "expected no managed status for SelfManaged detector result, got {status:?}"
        );
    }

    #[test]
    fn managed_status_uses_detector_result_before_dispatch() {
        let status = TerraphimUpdater::managed_status_with_detector(
            &crate::policy::UpdatePolicy::SelfManaged,
            || crate::policy::UpdatePolicy::PackageManaged {
                manager: crate::policy::PackageManager::Pacman,
                update_command: "sudo pacman -Syu".to_string(),
            },
        );

        assert!(
            matches!(status, Some(UpdateStatus::PackageManaged { .. })),
            "expected PackageManaged, got {status:?}"
        );
    }

    #[test]
    fn test_version_prefix_for_github_releases() {
        // GitHub release tags use "v" prefix but self_update strips it
        // This test verifies our version tag construction logic
        let version_without_v = "1.5.2";
        let version_with_v = "v1.5.2";

        // Version without v should get v prepended
        let version_tag_1 = if version_without_v.starts_with('v') {
            version_without_v.to_string()
        } else {
            format!("v{}", version_without_v)
        };
        assert_eq!(version_tag_1, "v1.5.2");

        // Version with v should remain unchanged
        let version_tag_2 = if version_with_v.starts_with('v') {
            version_with_v.to_string()
        } else {
            format!("v{}", version_with_v)
        };
        assert_eq!(version_tag_2, "v1.5.2");
    }

    #[test]
    fn test_get_asset_names_includes_binary_prefix() {
        // Raw binaries should be prefixed with the binary name
        let assets =
            TerraphimUpdater::get_asset_names("terraphim-agent", "x86_64-apple-darwin", "1.20.0");

        // First should be the archive
        assert_eq!(
            assets[0],
            "terraphim-agent-1.20.0-x86_64-apple-darwin.tar.gz"
        );

        // Second should be the raw binary with prefix
        assert_eq!(assets[1], "terraphim-agent-x86_64-apple-darwin");
    }

    #[test]
    fn test_get_asset_names_for_universal_binary() {
        let assets = TerraphimUpdater::get_asset_names(
            "terraphim-agent",
            "universal-apple-darwin",
            "1.20.0",
        );

        // Archive should include version and target
        assert_eq!(
            assets[0],
            "terraphim-agent-1.20.0-universal-apple-darwin.tar.gz"
        );

        // Raw binary should include binary name prefix
        assert_eq!(assets[1], "terraphim-agent-universal-apple-darwin");
    }

    /// A signed release archive holds one program. These tests use a shell
    /// script as the program, so the start check really runs it.
    #[cfg(unix)]
    fn archive_with_program(dir: &Path, bin_name: &str, script: &str) -> PathBuf {
        let path = dir.join(format!("{bin_name}.tar.gz"));
        let encoder = flate2::write::GzEncoder::new(
            fs::File::create(&path).unwrap(),
            flate2::Compression::default(),
        );
        let mut archive = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(script.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        archive
            .append_data(&mut header, bin_name, script.as_bytes())
            .unwrap();
        archive.into_inner().unwrap().finish().unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(start_check)]
    fn test_install_keeps_the_old_program_when_the_new_one_does_not_start() {
        let work = tempfile::tempdir().unwrap();
        let install_dir = work.path().join("bin");
        fs::create_dir(&install_dir).unwrap();
        let installed = install_dir.join("terraphim-start-test");
        fs::write(&installed, "old program").unwrap();
        // What the loader does with a build that needs a newer glibc.
        let archive = archive_with_program(
            work.path(),
            "terraphim-start-test",
            "#!/bin/sh\necho \"libc.so.6: version GLIBC_2.39 not found\" >&2\nexit 1\n",
        );

        let error =
            TerraphimUpdater::install_archive_into(&archive, &install_dir, "terraphim-start-test")
                .unwrap_err()
                .to_string();

        assert!(error.contains("GLIBC_2.39 not found"), "{error}");
        assert_eq!(fs::read_to_string(&installed).unwrap(), "old program");
        assert_eq!(
            fs::read_dir(&install_dir).unwrap().count(),
            1,
            "the staged files must be gone"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(start_check)]
    fn test_install_replaces_the_old_program_when_the_new_one_starts() {
        let work = tempfile::tempdir().unwrap();
        let install_dir = work.path().join("bin");
        fs::create_dir(&install_dir).unwrap();
        let installed = install_dir.join("terraphim-start-test");
        fs::write(&installed, "old program").unwrap();
        let script = "#!/bin/sh\n[ \"$1\" = --version ] || exit 2\necho new 2.0.0\n";
        let archive = archive_with_program(work.path(), "terraphim-start-test", script);

        TerraphimUpdater::install_archive_into(&archive, &install_dir, "terraphim-start-test")
            .unwrap();

        assert_eq!(fs::read_to_string(&installed).unwrap(), script);
    }

    /// Serves a GitHub release `v2.0.0` with these archives, in this order, on
    /// loopback. Returns the API base URL.
    #[cfg(unix)]
    fn github_release(archives: Vec<(String, Vec<u8>)>) -> String {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let assets: Vec<String> = archives
            .iter()
            .map(|(name, _)| format!(r#"{{"name":"{name}","url":"{url}/asset/{name}"}}"#))
            .collect();
        let release = format!(
            r#"{{"tag_name":"v2.0.0","name":"v2.0.0","created_at":"2026-10-04T22:20:41Z","assets":[{}]}}"#,
            assets.join(",")
        );
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut head = Vec::new();
                let mut buffer = [0; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => head.extend_from_slice(&buffer[..n]),
                    }
                }
                let request = String::from_utf8_lossy(&head).to_string();
                let asset = archives
                    .iter()
                    .find(|(name, _)| request.starts_with(&format!("GET /asset/{name} ")));
                let body: Vec<u8> = if let Some((_, archive)) = asset {
                    archive.clone()
                } else if request.contains("/releases/latest ") {
                    release.clone().into_bytes()
                } else {
                    format!("[{release}]").into_bytes()
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            }
        });
        url
    }

    /// Update an installed file through the builder that every GitHub update
    /// uses. Like a real release, this one has the archive of another program
    /// for the same target first. Returns the result and the content of the file
    /// afterwards. The signature is left out: only the release key can sign.
    #[cfg(unix)]
    fn update_through_github(script: &str) -> (Result<(), String>, String) {
        let bin = "terraphim-start-test";
        let work = tempfile::tempdir().unwrap();
        let installed = work.path().join(bin);
        fs::write(&installed, "old program").unwrap();
        let target = &manifest::current_target_triples()[0];
        let archives = [
            ("terraphim-another-program", "#!/bin/sh\nexit 0\n"),
            (bin, script),
        ]
        .map(|(name, script)| {
            let archive = archive_with_program(work.path(), name, script);
            let asset_name = format!("{name}-2.0.0-{target}.tar.gz");
            (asset_name, fs::read(archive).unwrap())
        });
        let source = GitHubSource {
            repo_owner: "terraphim".to_string(),
            repo_name: "terraphim-clients".to_string(),
            auth_token: None,
            api_url: Some(github_release(archives.to_vec())),
        };
        let mut builder = source.builder_for(bin, "1.0.0", &installed).unwrap();
        builder.show_download_progress(false);
        builder.no_confirm(true);
        let result = builder.build().unwrap().update();
        (
            result.map(|_| ()).map_err(|e| e.to_string()),
            fs::read_to_string(&installed).unwrap(),
        )
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(start_check)]
    fn test_github_update_keeps_the_old_program_when_the_new_one_does_not_start() {
        let (result, installed) = update_through_github(
            "#!/bin/sh\necho \"libc.so.6: version GLIBC_2.39 not found\" >&2\nexit 1\n",
        );
        let error = result.unwrap_err();
        assert!(error.contains("GLIBC_2.39 not found"), "{error}");
        assert_eq!(installed, "old program");
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(start_check)]
    fn test_github_update_replaces_the_old_program_when_the_new_one_starts() {
        // Starts only next to the installed program. In a temporary directory
        // that is mounted `noexec` no program starts.
        let script = "#!/bin/sh\n[ \"$1\" = --version ] || exit 2\n\
            [ -e \"$(dirname \"$0\")/../terraphim-start-test\" ] || exit 126\necho new 2.0.0\n";
        let (result, installed) = update_through_github(script);
        result.unwrap();
        assert_eq!(installed, script);
    }

    /// The assets of the public release v3.1.3, in the order of the GitHub API.
    #[cfg(not(windows))]
    const RELEASE_3_1_3: [&str; 18] = [
        "SHA256SUMS",
        "terraphim-agent-3.1.3-aarch64-apple-darwin.tar.gz",
        "terraphim-agent-3.1.3-aarch64-unknown-linux-musl.tar.gz",
        "terraphim-agent-3.1.3-universal-apple-darwin.tar.gz",
        "terraphim-agent-3.1.3-x86_64-apple-darwin.tar.gz",
        "terraphim-agent-3.1.3-x86_64-unknown-linux-gnu.tar.gz",
        "terraphim-agent-3.1.3-x86_64-unknown-linux-musl.tar.gz",
        "terraphim-cli-3.1.3-aarch64-apple-darwin.tar.gz",
        "terraphim-cli-3.1.3-aarch64-unknown-linux-musl.tar.gz",
        "terraphim-cli-3.1.3-x86_64-apple-darwin.tar.gz",
        "terraphim-cli-3.1.3-x86_64-unknown-linux-gnu.tar.gz",
        "terraphim-cli-3.1.3-x86_64-unknown-linux-musl.tar.gz",
        "terraphim-grep-3.1.3-aarch64-apple-darwin.tar.gz",
        "terraphim-grep-3.1.3-aarch64-unknown-linux-musl.tar.gz",
        "terraphim-grep-3.1.3-universal-apple-darwin.tar.gz",
        "terraphim-grep-3.1.3-x86_64-apple-darwin.tar.gz",
        "terraphim-grep-3.1.3-x86_64-unknown-linux-gnu.tar.gz",
        "terraphim-grep-3.1.3-x86_64-unknown-linux-musl.tar.gz",
    ];

    #[cfg(not(windows))]
    fn selected(names: &[&str], bin_name: &str, targets: &[&str]) -> Option<String> {
        let assets: Vec<_> = names
            .iter()
            .map(|name| self_update::ReleaseAsset::new(*name, "https://example.invalid"))
            .collect();
        let targets: Vec<_> = targets.iter().map(|target| target.to_string()).collect();
        select_archive(&assets, bin_name, &targets).map(|asset| asset.name().to_string())
    }

    #[cfg(not(windows))]
    #[test]
    fn test_github_archive_is_the_one_of_this_program_and_host() {
        let gnu = "x86_64-unknown-linux-gnu";
        let musl = "x86_64-unknown-linux-musl";
        let arm_musl = "aarch64-unknown-linux-musl";
        let intel_mac = "x86_64-apple-darwin";
        for bin in ["terraphim-agent", "terraphim-cli", "terraphim-grep"] {
            for (targets, expected) in [
                (vec![gnu, musl], gnu),
                (vec![musl], musl),
                (vec!["aarch64-unknown-linux-gnu", arm_musl], arm_musl),
                (vec![intel_mac, "universal-apple-darwin"], intel_mac),
            ] {
                assert_eq!(
                    selected(&RELEASE_3_1_3, bin, &targets),
                    Some(format!("{bin}-3.1.3-{expected}.tar.gz"))
                );
            }
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn test_github_musl_program_never_gets_another_build() {
        let musl = "x86_64-unknown-linux-musl";
        let without_musl: Vec<_> = RELEASE_3_1_3
            .into_iter()
            .filter(|name| !name.contains(musl))
            .collect();
        assert_eq!(selected(&without_musl, "terraphim-grep", &[musl]), None);
    }

    #[test]
    fn test_config_with_binary_version() {
        // Verify that with_version correctly sets the binary version
        let config = UpdaterConfig::new("terraphim-agent").with_version("1.17.0");

        assert_eq!(config.current_version, "1.17.0");
        assert_eq!(config.bin_name, "terraphim-agent");
    }
}
