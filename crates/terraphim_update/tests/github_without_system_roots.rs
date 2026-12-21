//! The GitHub update check must work where the system has no CA store. Linux
//! only: there `SSL_CERT_FILE` and `SSL_CERT_DIR` select the store, so an
//! empty directory stands in for a container without one. The API is a real
//! TCP server on loopback. The test runs
//! itself again as a child process with those variables set.
#![cfg(target_os = "linux")]

use std::io::{Read, Write};

use terraphim_update::policy::UpdatePolicy;
use terraphim_update::{TerraphimUpdater, UpdateBackend, UpdateStatus, UpdaterConfig};

/// Serves one release, `v9.9.9`, to every request. Returns the base URL.
fn release_api() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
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
            let body = r#"{"tag_name":"v9.9.9","name":"v9.9.9","created_at":"2026-10-04T22:20:41Z","assets":[]}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}

#[test]
fn the_github_check_works_without_a_system_ca_store() {
    const CHILD: &str = "TERRAPHIM_TEST_NO_CA_STORE";
    if std::env::var_os(CHILD).is_none() {
        let empty = std::env::temp_dir().join(format!("update-no-ca-store-{}", std::process::id()));
        std::fs::create_dir_all(&empty).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "the_github_check_works_without_a_system_ca_store",
            ])
            .env(CHILD, "1")
            .env("SSL_CERT_FILE", empty.join("missing.pem"))
            .env("SSL_CERT_DIR", &empty)
            .status()
            .unwrap();
        std::fs::remove_dir(&empty).unwrap();
        assert!(status.success(), "the run without a CA store failed");
        return;
    }

    let default = reqwest::blocking::Client::builder().build();
    let config = UpdaterConfig::new("terraphim-agent")
        .with_version("1.0.0")
        .with_backend(UpdateBackend::GitHub)
        .with_github_api_url(release_api())
        .with_progress(false)
        .with_policy(UpdatePolicy::SelfManaged);
    let status = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(TerraphimUpdater::new(config).check_update());

    assert!(
        default.is_err(),
        "the store is not empty, so this test proves nothing"
    );
    assert!(
        matches!(&status, Ok(UpdateStatus::Available { latest_version, .. }) if latest_version == "9.9.9"),
        "{status:?}"
    );
}
