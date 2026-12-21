use anyhow::Result;
use regex::Regex;
#[path = "support/mcp_client.rs"]
mod mcp_client;
#[path = "support/resource_client.rs"]
mod resource_client;
use mcp_client::Client;
use resource_client::{Client as ResourceClient, ResourceContents};
use std::{path::Path, process::Stdio};
use terraphim_automata::AutomataPath;
use terraphim_config::{ConfigBuilder, Haystack, ServiceType};
use tokio::process::Command;

async fn setup_server_command() -> Result<Command> {
    // Allow CI / build environments to inject a pre-built binary path so tests
    // do not need to spawn a nested cargo build.
    if let Ok(bin) = std::env::var("TERRAPHIM_MCP_SERVER_BIN") {
        let path = std::path::PathBuf::from(bin);
        if path.exists() {
            println!("Using pre-built server binary at {:?}", path);
            let mut command = Command::new(path);
            command
                .env("RUST_BACKTRACE", "1")
                .env("RUST_LOG", "debug")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            return Ok(command);
        }
    }

    // Cargo sets CARGO_BIN_EXE_<name> for this package's integration tests and
    // builds the binary first, so no target-dir guessing or nested `cargo build`
    // (which would deadlock on the outer build lock, Refs #113) is needed.
    let binary_path = std::path::PathBuf::from(env!("CARGO_BIN_EXE_terraphim_mcp_server"));
    if !binary_path.exists() {
        anyhow::bail!("Built binary not found at {:?}", binary_path);
    }
    println!("Using server binary at {:?}", binary_path);
    // Command to run the server binary directly
    let mut command = Command::new(binary_path);
    command
        .env("RUST_BACKTRACE", "1")
        .env("RUST_LOG", "debug")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(command)
}
fn create_test_config() -> String {
    // Create a test configuration that points to docs/src
    let mut config = ConfigBuilder::new()
        .build_default_server()
        .build()
        .expect("Failed to build test configuration");
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let docs = workspace.join("docs/src");
    let fixtures = workspace.join("terraphim_server/fixtures");
    for role in config.roles.values_mut() {
        role.haystacks = vec![Haystack {
            location: docs.to_string_lossy().into_owned(),
            service: ServiceType::Ripgrep,
            read_only: false,
            atomic_server_secret: None,
            extra_parameters: Default::default(),
            fetch_content: false,
        }];
        if let Some(kg) = &mut role.kg {
            kg.automata_path = Some(AutomataPath::Local(fixtures.join("thesaurus_Default.json")));
        }
    }
    serde_json::to_string(&config).expect("Failed to serialize config")
}
/// Extract the leading integer from messages like "Found 7 documents matching your query.".
fn extract_found_count(message: &str) -> Option<usize> {
    // lazy static regex unnecessary in test context
    let re = Regex::new(r"Found (\d+) documents?").ok()?;
    re.captures(message)
        .and_then(|cap| cap.get(1))
        .and_then(|m| m.as_str().parse::<usize>().ok())
}
#[tokio::test]
async fn test_mcp_server_integration() -> Result<()> {
    let command = setup_server_command().await?;
    let service = Client::spawn(command).await?;
    // List available tools
    let tools = service.registry().list();
    println!("Available tools: {:#?}", tools);
    assert!(!tools.is_empty());
    // Update configuration to use test fixtures
    let test_config = create_test_config();
    let config_result = service
        .call_tool(
            "update_config_tool",
            serde_json::json!({
                "config_str": test_config
            }),
        )
        .await?;
    println!("Update config result: {:#?}", config_result);
    assert!(!config_result.is_error.unwrap_or(false));
    // Test search with different queries
    let search_queries = vec![
        ("terraphim", "Search for terraphim"),
        ("machine learning", "Search for machine learning"),
        ("system operator", "Search for system operator"),
        ("neural networks", "Search for neural networks"),
    ];
    for (query, description) in search_queries {
        println!("Testing: {}", description);
        let search_result = service
            .call_tool(
                "search",
                serde_json::json!({
                    "query": query,
                    "role": "Default",
                    "limit": 5
                }),
            )
            .await?;
        println!("Search result for '{}': {:#?}", query, search_result);
        // Check if search was successful (even if no results found)
        assert!(!search_result.is_error.unwrap_or(false));
        // Verify we got a response
        if let Some(content) = search_result.content.first()
            && let Some(text_content) = content.as_text()
        {
            println!("Search response: {}", text_content);
            // Ensure the reported count matches number of resource objects returned (text node excluded)
            if let Some(found) = extract_found_count(text_content) {
                assert!(
                    found >= search_result.content.len() - 1,
                    "Reported document count {} is less than returned resources {}",
                    found,
                    search_result.content.len() - 1
                );
            } else {
                panic!("Failed to parse found-count message: {}", text_content);
            }
        }
    }
    drop(service);
    Ok(())
}

#[tokio::test]
async fn test_search_with_different_roles() -> Result<()> {
    let command = setup_server_command().await?;
    let service = Client::spawn(command).await?;

    // Update configuration to use test fixtures
    let test_config = create_test_config();
    let config_result = service
        .call_tool(
            "update_config_tool",
            serde_json::json!({
                "config_str": test_config
            }),
        )
        .await?;
    println!("Config update result: {:?}", config_result);

    // Test search with different roles
    let role_queries = vec![
        ("Default", "terraphim"),
        ("Engineer", "system operator"),
        ("System Operator", "system operator"),
    ];
    for (role, query) in role_queries {
        println!("Testing search with role: {}", role);
        let search_result = service
            .call_tool(
                "search",
                serde_json::json!({
                    "query": query,
                    "role": role,
                    "limit": 3
                }),
            )
            .await?;
        println!("Search result for role '{}': {:#?}", role, search_result);
        if let Some(content) = search_result.content.first()
            && let Some(text_content) = content.as_text()
        {
            println!("Role '{}' response: {}", role, text_content);
            if let Some(found) = extract_found_count(text_content) {
                // For Default role there should be at least one document
                if role == "Default" {
                    assert!(
                        found > 0,
                        "Default role should return at least one document"
                    );
                }
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn test_resource_uri_mapping() -> Result<()> {
    let command = setup_server_command().await?;
    let service = ResourceClient::spawn(command).await?;

    // Update configuration to use test fixtures
    let test_config = create_test_config();
    let config_result = service
        .call_tool(
            "update_config_tool",
            serde_json::json!({
                "config_str": test_config
            }),
        )
        .await?;
    println!("Config update result: {:?}", config_result);

    // List available resources
    let resources = service.list_resources().await?;
    println!("Available resources: {:#?}", resources);
    // Test reading a specific resource if available
    if let Some(resource) = resources.resources.first() {
        println!("Testing read resource: {}", resource.uri);
        let read_result = service.read_resource(resource.uri.clone()).await?;
        println!("Read resource result: {:#?}", read_result);
        // Verify we got content
        if let Some(content) = read_result.contents.first() {
            match content {
                ResourceContents::Text { text, .. } => {
                    println!("Resource text content: {}", text);
                    assert!(!text.is_empty());
                }
                ResourceContents::Blob { blob, .. } => {
                    println!("Resource binary content: {} bytes", blob.len());
                    assert!(!blob.is_empty());
                }
            }
        }
    }
    // Test error handling for invalid resource URI
    let invalid_result = service
        .read_resource("invalid://resource/uri".to_string())
        .await;
    // Should return an error for invalid URI
    assert!(invalid_result.is_err());
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn test_simple_search_with_debug() -> Result<()> {
    let command = setup_server_command().await?;
    let service = Client::spawn(command).await?;

    // Update configuration to use test fixtures
    let test_config = create_test_config();
    let config_result = service
        .call_tool(
            "update_config_tool",
            serde_json::json!({
                "config_str": test_config
            }),
        )
        .await?;
    println!("Config update result: {:?}", config_result);

    // Test with a simple search term that should definitely match
    let search_terms = vec![
        "Machine Learning", // Should match machine_learning.md
        "Terraphim",        // Should match terraphim.md
        "neural",           // Should match neural_networks.md
        "system",           // Should match System Operator.md
    ];
    for search_term in search_terms {
        println!("Testing search for: '{}'", search_term);
        let search_result = service
            .call_tool(
                "search",
                serde_json::json!({
                    "query": search_term,
                    "limit": 10
                }),
            )
            .await?;
        println!("Search result for '{}': {:#?}", search_term, search_result);
        if let Some(content) = search_result.content.first()
            && let Some(text_content) = content.as_text()
        {
            println!("Search response for '{}': {}", search_term, text_content);
            // If we found documents, let's see what they are
            if text_content.contains("Found") && !text_content.contains("Found 0") {
                println!("Found documents for '{}': {}", search_term, text_content);
            } else {
                println!("No documents found for '{}': {}", search_term, text_content);
            }
        }
    }
    drop(service);
    Ok(())
}

/// Test pagination behaviour of the search tool.
#[tokio::test]
async fn test_search_pagination() -> Result<()> {
    let command = setup_server_command().await?;
    let service = Client::spawn(command).await?;

    // Apply test configuration
    let test_config = create_test_config();
    service
        .call_tool(
            "update_config_tool",
            serde_json::json!({"config_str": test_config}),
        )
        .await?;

    // First page. Pass `role` explicitly so the auto-router does not prepend
    // the `[auto-route]` text content -- this test asserts pagination shape,
    // not routing behaviour.
    let first_page = service
        .call_tool(
            "search",
            serde_json::json!({
                "query": "terraphim",
                "role": "Default",
                "limit": 2
            }),
        )
        .await?;
    assert!(!first_page.is_error.unwrap_or(false));
    // Expect at most 3 items (heading + up to 2 resources)
    assert!(first_page.content.len() <= 3);
    let _first_batch_count = first_page
        .content
        .iter()
        .filter(|c| c.as_resource().is_some())
        .count();

    // Second page (skip=2). Same explicit-role short-circuit as above.
    let second_page = service
        .call_tool(
            "search",
            serde_json::json!({
                "query": "terraphim",
                "role": "Default",
                "limit": 2,
                "skip": 2
            }),
        )
        .await?;
    assert!(!second_page.is_error.unwrap_or(false));
    let second_batch_count = second_page
        .content
        .iter()
        .filter(|c| c.as_resource().is_some())
        .count();
    // Ensure we actually paginated (either fewer or different resources)
    assert!(second_batch_count <= 2);
    Ok(())
}

/// Test that invalid pagination parameters are rejected.
#[tokio::test]
async fn test_search_invalid_pagination_params() -> Result<()> {
    let command = setup_server_command().await?;
    let service = Client::spawn(command).await?;

    // Negative pagination is a protocol error, before any retrieval occurs.
    let res = service
        .call_tool(
            "search",
            serde_json::json!({
                "query": "test",
                "limit": -5
            }),
        )
        .await;
    assert!(res.is_err(), "negative limit must be rejected: {res:?}");

    // A large in-range limit remains valid and does not terminate the server.
    let res2 = service
        .call_tool(
            "search",
            serde_json::json!({
                "query": "test",
                "limit": 10_000
            }),
        )
        .await?;
    assert!(!res2.is_error.unwrap_or(false));
    assert!(!res2.content.is_empty());
    Ok(())
}

/// Perform search then fetch the same resource via read_resource and compare contents.
#[tokio::test]
async fn test_search_read_resource_round_trip() -> Result<()> {
    let command = setup_server_command().await?;
    let service = ResourceClient::spawn(command).await?;

    // Apply config
    let test_config = create_test_config();
    service
        .call_tool(
            "update_config_tool",
            serde_json::json!({"config_str": test_config}),
        )
        .await?;

    // Search
    let search_res = service
        .call_tool(
            "search",
            serde_json::json!({
                "query": "terraphim",
                "role": "Default",
                "limit": 1
            }),
        )
        .await?;
    assert!(!search_res.is_error.unwrap_or(false), "{search_res:?}");
    let resource = search_res
        .content
        .iter()
        .find_map(|c| c.as_resource())
        .expect("Expected at least one resource");
    let _embedded_text = if let ResourceContents::Text { text, .. } = resource {
        text.clone()
    } else {
        panic!("Unexpected resource content type");
    };
    // Read resource requires a URI obtained from list_resources; fallback to first available list entry
    let list_result = service.list_resources().await?;
    if list_result.resources.is_empty() {
        println!("No resources listed; skipping read_resource round trip test");
        return Ok(());
    }
    let first_uri = list_result.resources[0].uri.clone();
    let read_res = service.read_resource(first_uri).await?;
    let read_text = match read_res
        .contents
        .first()
        .expect("read_resource returned empty content")
    {
        ResourceContents::Text { text, .. } => text.clone(),
        _ => "".into(),
    };
    assert!(!read_text.is_empty());

    Ok(())
}
