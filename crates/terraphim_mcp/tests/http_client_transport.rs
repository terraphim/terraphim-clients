//! The HTTP client that `McpClient::connect_http` builds. Real TCP servers on
//! loopback.
#![cfg(all(target_os = "linux", feature = "http-client"))]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use terraphim_mcp::client::McpClient;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Answers every request with `response`, and counts the requests.
async fn serve(response: String) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buffer = [0; 8192];
            if stream.read(&mut buffer).await.unwrap_or(0) == 0 {
                continue;
            }
            seen.fetch_add(1, Ordering::SeqCst);
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    (url, hits)
}

fn redirect(status: &str, location: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nlocation: {location}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
    )
}

/// The client builds without a system CA store. Linux only: there
/// `SSL_CERT_FILE` and `SSL_CERT_DIR` select the store, so an empty directory
/// stands in for a container without one. It follows a redirect only on the
/// same origin, so the session id and custom headers never reach another host.
#[test]
fn the_client_needs_no_system_ca_store_and_redirects_only_on_the_same_origin() {
    const CHILD: &str = "TERRAPHIM_TEST_NO_CA_STORE";
    if std::env::var_os(CHILD).is_none() {
        let empty = std::env::temp_dir().join(format!("mcp-no-ca-store-{}", std::process::id()));
        std::fs::create_dir_all(&empty).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "the_client_needs_no_system_ca_store_and_redirects_only_on_the_same_origin",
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
    let default = reqwest::Client::builder().build();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (other, other_hits) = serve(redirect("404 Not Found", "/")).await;
        let (cross, cross_hits) = serve(redirect("307 Temporary Redirect", &other)).await;
        assert!(McpClient::connect_http("cross", cross).await.is_err());
        assert_eq!(cross_hits.load(Ordering::SeqCst), 1);
        assert_eq!(other_hits.load(Ordering::SeqCst), 0, "crossed the origin");

        let (same, same_hits) = serve(redirect("308 Permanent Redirect", "/mcp")).await;
        assert!(McpClient::connect_http("same", same).await.is_err());
        assert!(same_hits.load(Ordering::SeqCst) > 1, "did not follow");
        let hops = same_hits.load(Ordering::SeqCst);
        assert!(hops <= 12, "followed {hops} redirects");
    });
    assert!(
        default.is_err(),
        "the store is not empty, so this test proves nothing"
    );
}
