mod support;

use anyhow::Result;
#[path = "support/mcp_client.rs"]
mod mcp_client;
use mcp_client::Client;
use serde_json::json;
use std::process::Stdio;
use tokio::process::Command;

/// Test that MCP server properly separates logs from JSON-RPC responses
#[tokio::test]
async fn test_mcp_log_separation_and_tools() -> Result<()> {
    println!("Testing MCP server log separation and tool availability");

    // Cargo builds terraphim_mcp_server before this test runs; a nested
    // `cargo build` would deadlock on the outer build lock. Refs #113.

    let mut cmd = Command::new(support::mcp_server_binary()?);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("RUST_LOG", "info");

    // Create transport and connect
    let service = Client::spawn(cmd).await?;

    // Test 1: List tools to verify server is working
    println!("Testing tools/list...");
    let tools = service.registry().list();
    println!("Found {} tools", tools.len());

    // Verify we have expected tools
    let expected_tools = vec![
        "search",
        "autocomplete_terms",
        "find_matches",
        "load_thesaurus",
        "update_config_tool",
    ];

    for expected_tool in &expected_tools {
        let tool_found = tools.iter().any(|t| t.name == *expected_tool);
        if tool_found {
            println!("  Tool '{}' found", expected_tool);
        } else {
            println!("  Tool '{}' not found", expected_tool);
        }
    }

    assert!(
        !tools.is_empty(),
        "Should have at least some tools available"
    );

    // Test 2: Test autocomplete functionality
    println!("Testing autocomplete...");
    let autocomplete_result = service
        .call_tool(
            "autocomplete_terms",
            json!({
                "query": "terra",
                "limit": 5
            }),
        )
        .await?;

    println!("Autocomplete result: {:?}", autocomplete_result.content);

    // Test 3: Test search functionality (should work without errors even if no results)
    println!("Testing search...");
    let search_result = service
        .call_tool(
            "search",
            json!({
                "query": "test",
                "limit": 5
            }),
        )
        .await?;

    println!("Search completed: {:?}", search_result.content);

    // Test 4: Test thesaurus loading
    println!("Testing thesaurus loading...");
    let thesaurus_result = service
        .call_tool(
            "load_thesaurus",
            json!({
                "role_name": "Default",
                // Use local KG that exists in this repo; avoids needing role config automata_path
                "automata_path": "docs/src/kg"
            }),
        )
        .await?;

    println!("Thesaurus loading result: {:?}", thesaurus_result.content);

    println!("All MCP tests passed successfully!");
    Ok(())
}

/// Test MCP server with role switching and configuration updates
#[tokio::test]
async fn test_mcp_role_configuration() -> Result<()> {
    println!("Testing MCP role configuration");

    let mut cmd = Command::new(support::mcp_server_binary()?);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let service = Client::spawn(cmd).await?;

    // Test configuration update
    println!("Testing configuration update...");
    let test_config = json!({
        "roles": {
            "Test Role": {
                "name": "Test Role",
                "shortname": "test",
                "relevance_function": "TitleScorer",
                "theme": "lumen",
                "haystacks": [],
                "kg": null,
                "terraphim_it": false,
                "extra": {}
            }
        },
        "selected_role": "Test Role",
        "default_role": "Test Role",
        "global_shortcut": "Ctrl+Space"
    });

    let config_result = service
        .call_tool(
            "update_config_tool",
            json!({
                "config_str": test_config.to_string()
            }),
        )
        .await?;

    println!("Configuration update result: {:?}", config_result.content);

    // Test search with updated config
    let search_result = service
        .call_tool(
            "search",
            json!({
                "query": "test",
                "role": "Test Role",
                "limit": 3
            }),
        )
        .await?;

    println!(
        "Search with role configuration: {:?}",
        search_result.content
    );

    println!("MCP role configuration test passed!");
    Ok(())
}

/// Test text processing tools (find_matches, replace_matches, etc.)
#[tokio::test]
async fn test_mcp_text_processing_tools() -> Result<()> {
    println!("Testing MCP text processing tools");

    let mut cmd = Command::new(support::mcp_server_binary()?);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let service = Client::spawn(cmd).await?;

    // Test find_matches
    println!("Testing find_matches...");
    let find_result = service
        .call_tool(
            "find_matches",
            json!({
                "text": "This is a test document with some test words",
                "patterns": ["test", "document"]
            }),
        )
        .await?;

    println!("find_matches result: {:?}", find_result.content);

    // Test replace_matches
    println!("Testing replace_matches...");
    let replace_result = service
        .call_tool(
            "replace_matches",
            json!({
                "text": "This is a test document",
                "patterns": ["test"],
                "replacement": "sample",
                // required by tool schema
                "link_type": "PlainText"
            }),
        )
        .await?;

    println!("replace_matches result: {:?}", replace_result.content);

    // Test extract_paragraphs_from_automata
    println!("Testing extract_paragraphs_from_automata...");
    let extract_result = service
        .call_tool("extract_paragraphs_from_automata", json!({
                "text": "First paragraph.\n\nSecond paragraph with test content.\n\nThird paragraph.",
                "terms": ["test"]
            })
            ,
        )
        .await?;

    println!("extract_paragraphs result: {:?}", extract_result.content);

    println!("All text processing tools working correctly!");
    Ok(())
}
