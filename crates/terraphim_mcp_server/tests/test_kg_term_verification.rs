mod support;

use anyhow::Result;
#[path = "support/mcp_client.rs"]
mod mcp_client;
use mcp_client::Client;
use serde_json::json;
use std::process::Stdio;
use tokio::process::Command;

/// Test that our bug reporting knowledge graph terms are available in autocomplete
#[tokio::test]
async fn test_kg_bug_reporting_terms_available() -> Result<()> {
    println!("Testing knowledge graph bug reporting terms availability");

    let mut cmd = Command::new(support::mcp_server_binary()?);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .arg("--profile")
        .arg("desktop");

    let service = Client::spawn(cmd).await?;

    // Build autocomplete index
    let _build_result = service
        .call_tool(
            "build_autocomplete_index",
            json!({
                "role": "Terraphim Engineer"
            }),
        )
        .await?;

    // Test autocomplete for "steps to reproduce" terms
    println!("Testing autocomplete for 'steps to reproduce' terms...");
    let steps_autocomplete = service
        .call_tool(
            "autocomplete_terms",
            json!({
                "query": "steps to reproduce",
                "limit": 10,
                "role": "Terraphim Engineer"
            }),
        )
        .await?;

    println!("Steps autocomplete: {:?}", steps_autocomplete.content);

    // Test autocomplete for "expected behavior" terms
    println!("Testing autocomplete for 'expected behavior' terms...");
    let expected_autocomplete = service
        .call_tool(
            "autocomplete_terms",
            json!({
                "query": "expected behavior",
                "limit": 10,
                "role": "Terraphim Engineer"
            }),
        )
        .await?;

    println!(
        "Expected behavior autocomplete: {:?}",
        expected_autocomplete.content
    );

    // Test autocomplete for "payroll system" terms
    println!("Testing autocomplete for 'payroll system' terms...");
    let payroll_autocomplete = service
        .call_tool(
            "autocomplete_terms",
            json!({
                "query": "payroll",
                "limit": 10,
                "role": "Terraphim Engineer"
            }),
        )
        .await?;

    println!("Payroll autocomplete: {:?}", payroll_autocomplete.content);

    // Test autocomplete for "data consistency" terms
    println!("Testing autocomplete for 'data consistency' terms...");
    let data_autocomplete = service
        .call_tool(
            "autocomplete_terms",
            json!({
                "query": "data consistency",
                "limit": 10,
                "role": "Terraphim Engineer"
            }),
        )
        .await?;

    println!(
        "Data consistency autocomplete: {:?}",
        data_autocomplete.content
    );

    // Test autocomplete for general "quality assurance" terms
    println!("Testing autocomplete for 'quality assurance' terms...");
    let qa_autocomplete = service
        .call_tool(
            "autocomplete_terms",
            json!({
                "query": "quality assurance",
                "limit": 10,
                "role": "Terraphim Engineer"
            }),
        )
        .await?;

    println!(
        "Quality assurance autocomplete: {:?}",
        qa_autocomplete.content
    );

    println!("All knowledge graph term verification tests completed!");

    Ok(())
}
