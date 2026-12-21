# terraphim_update

Check for new releases and install signed updates from within a Terraphim command-line application.

## Overview

`terraphim_update` is a Rust library for developers integrating self-update into a Terraphim binary. It can check for a newer version without installing it, replace the running binary when explicitly asked, and back up a binary for rollback.

## Installation

Add `terraphim_update` as a Cargo dependency. The example below targets this checkout and uses the crate at `crates/terraphim_update`. Add Tokio with the `macros` and `rt-multi-thread` features to run the example as a binary.

## Quick Start

Use `TerraphimUpdater::check_update` to query the release channel without replacing the executable. This example checks the published agent manifest against an older version. In your application, pass the running binary's real version.

```rust
use terraphim_update::{TerraphimUpdater, UpdaterConfig};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = UpdaterConfig::new("terraphim-agent")
        .with_version("1.0.0")
        .with_manifest_base_url("https://downloads.terraphim.ai")
        .with_backend(terraphim_update::UpdateBackend::R2)
        .with_github_fallback(false);
    println!("{}", TerraphimUpdater::new(config).check_update().await?);
    Ok(())
}
```

Example output from a live manifest check. The latest version will change with new releases.

```text
Update available: 1.0.0 → 1.21.22
```

## Core Concepts

- **Release manifest.** The default backend reads `https://downloads.terraphim.ai/<binary>/stable-v2.json`. It compares semantic versions and, during installation, checks the selected asset's size, SHA-256 digest and signature.
- **Update policy.** Package ownership is detected from the canonical executable path and a matching receipt at `<prefix>/share/terraphim/package-manager.d/<binary>`. Recognised receipts make the updater return package-manager guidance.
- **Update status.** A successful Rust result can contain `UpdateStatus::Failed` or `UpdateStatus::PackageManaged`. Inspect the status before reporting success.

## Common Recipes

- **Install an update.** Call `TerraphimUpdater::update` with the running Terraphim binary's name and version. The manifest backend installs beside the running executable.
- **Restore a backup.** Use `backup_binary` to save an executable and pass the returned path and the destination to `rollback`.
- **Notify users about releases.** Use `start_update_scheduler` with a callback on a multithreaded Tokio runtime. The scheduler reports available releases without installing them.

## Configuration

| Setting | Behaviour |
| --- | --- |
| `TERRAPHIM_UPDATE_BACKEND` | Selects `r2` (default) or `github` for `UpdaterConfig::new`. |
| `TERRAPHIM_UPDATE_BASE_URL` | Overrides the manifest base URL for `UpdaterConfig::new`. |
| `UpdaterConfig::with_version` | Sets the running executable's version. The constructor defaults to the library's version. |
| `UpdaterConfig::with_github_fallback` | Controls fallback on manifest or transport errors. A rejected signature does not trigger fallback. |

## Limitations and Known Issues

- The library has no standalone executable. Integrate it into the binary you want to update.
- The manifest update path uses a tar signature verifier. It cannot install signed Windows ZIP updates through that path.
- `check_for_updates_auto` uses GitHub directly. Use `TerraphimUpdater::check_update` for backend selection and manifest-first checks.
- The scheduler helper constructs its own default configuration. It does not read `TERRAPHIM_AUTO_UPDATE` or `TERRAPHIM_UPDATE_INTERVAL`.

## Getting Help

Report issues with the application version, operating system, update backend and returned status. [Terraphim Clients issues](https://git.terraphim.cloud/terraphim/terraphim-clients/issues)

## Licence

Apache-2.0
