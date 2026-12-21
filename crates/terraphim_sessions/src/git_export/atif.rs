use super::{metadata, verified_records};
use crate::model::Session;
use crate::record::RecordBody;
use crate::record_log::FileRecordLog;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::collections::HashMap;

/// Convert verified ACP updates to an ATIF trajectory. Effects are provenance
/// records and tool results are observations on their originating call step.
pub fn export_atif(session: &Session, log: &FileRecordLog) -> Result<Value> {
    let records = verified_records(log, session)?;
    let metadata = metadata(session, &records);
    let mut steps: Vec<Value> = Vec::new();
    let mut tool_steps: HashMap<String, usize> = HashMap::new();
    for record in &records {
        let RecordBody::Update(update) = &record.body else {
            continue;
        };
        let kind = update["sessionUpdate"].as_str();
        let mut step = json!({
            "step_id": steps.len() + 1,
            "timestamp": record.recorded_at,
            "source": "agent",
            "message": "",
        });
        match kind {
            Some("user_message_chunk" | "agent_message_chunk") => {
                if kind == Some("user_message_chunk") {
                    step["source"] = json!("user");
                }
                step["message"] = json!(update["content"]["text"].as_str().unwrap_or_default());
            }
            Some("agent_thought_chunk") => {
                step["reasoning_content"] =
                    json!(update["content"]["text"].as_str().unwrap_or_default());
            }
            Some("tool_call") => {
                let id = update["toolCallId"]
                    .as_str()
                    .context("missing tool-call id")?;
                let arguments = match &update["rawInput"] {
                    Value::Object(_) => update["rawInput"].clone(),
                    Value::Null => json!({}),
                    input => json!({"input": input}),
                };
                tool_steps.insert(id.to_owned(), steps.len());
                step["tool_calls"] = json!([{
                    "tool_call_id": id,
                    "function_name": update["title"].as_str().context("missing tool name")?,
                    "arguments": arguments,
                }]);
                step["observation"] = json!({"results": []});
            }
            Some("tool_call_update") => {
                let Some(index) = update["toolCallId"]
                    .as_str()
                    .and_then(|id| tool_steps.get(id))
                else {
                    continue;
                };
                let content = update["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|block| block["content"]["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                steps[*index]["observation"]["results"]
                    .as_array_mut()
                    .expect("tool step has observations")
                    .push(json!({"source_call_id": update["toolCallId"], "content": content}));
                continue;
            }
            _ => continue,
        }
        steps.push(step);
    }
    anyhow::ensure!(!steps.is_empty(), "session contains no ATIF steps");
    let mut agent = json!({
        "name": metadata["source"],
        "version": metadata["metadata"]["extra"]["cli_version"].as_str().unwrap_or("unknown"),
    });
    if let Some(model) = metadata["metadata"]["model"].as_str() {
        agent["model_name"] = json!(model);
    }
    Ok(json!({
        "schema_version": "ATIF-v1.5",
        "agent": agent,
        "session_id": session.id,
        "steps": steps,
    }))
}
