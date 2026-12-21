//! Typed local-agent MCP contracts. Storage is supplied explicitly by the host.
//!
//! Each `agent_*` tool is a [`terraphim_tools::Tool`] over one shared
//! [`AgentStore`], registered beside the built-in tools only when the host
//! passes a store. Their specs carry output schemas and behavioural hints,
//! which `tools/list` shows for these tools alone (see [`NAMES`]).
use async_trait::async_trait;
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};
use terraphim_agent::agent_store::{AgentStore, LearningRecord, SavedLearning};
use terraphim_mcp::server::ToolGate;
use terraphim_tools::{Tool, ToolAnnotations, ToolContext, ToolError, ToolOutput, ToolSpec};
use tokio::sync::Mutex;

/// The capability every `agent_*` tool requires. The server grants it only
/// when it serves an agent store.
pub(crate) const CAPABILITY: &str = "terraphim.agent.store";

/// The names of the `agent_*` tools, in the order [`tools`] returns them.
pub(crate) const NAMES: [&str; 9] = [
    "agent_memory_capture",
    "agent_memory_show",
    "agent_memory_list",
    "agent_learning_capture",
    "agent_learning_query",
    "agent_learning_correct",
    "agent_correction_add",
    "agent_correction_compile",
    "agent_correction_export_kg",
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CaptureMemory {
    /// Authored UTF-8 content, at most 1,000,000 bytes. Never replaced by a tag.
    #[schemars(length(min = 1, max = 1_000_000))]
    content: String,
    /// Optional source label, at most 512 UTF-8 bytes.
    #[schemars(length(min = 1, max = 512))]
    provenance_tag: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Id {
    /// Exact returned memory ID; prefixes and filesystem paths are refused.
    #[schemars(length(min = 1, max = 200))]
    id: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Page {
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 100))]
    limit: usize,
    #[serde(default)]
    offset: usize,
}
fn default_limit() -> usize {
    20
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CaptureLearning {
    /// Observed command, not a command for the server to execute. At most 65,536 bytes.
    #[schemars(length(min = 1, max = 65_536))]
    command: String,
    /// Actual observed stderr/error text, at most 524,288 UTF-8 bytes.
    #[schemars(length(min = 1, max = 524_288))]
    error_output: String,
    /// Observed non-zero exit code. Capture never runs the command to obtain it.
    exit_code: i32,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct QueryLearning {
    /// Case-insensitive text query over stored failures and explicit corrections.
    #[schemars(length(min = 1, max = 4_096))]
    query: String,
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 100))]
    limit: usize,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CorrectLearning {
    #[schemars(length(min = 1, max = 200))]
    id: String,
    /// Annotation only; this does not create a ToolPreference rule or activate a hook.
    #[schemars(length(min = 1, max = 65_536))]
    correction: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AddCorrection {
    #[schemars(length(min = 1, max = 65_536))]
    original: String,
    #[schemars(length(min = 1, max = 65_536))]
    corrected: String,
    #[serde(default)]
    #[schemars(length(max = 65_536))]
    context: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Serialize, JsonSchema)]
struct Scope {
    /// Canonical explicit --agent-data-dir, shared with the CLI environment override.
    root: String,
    memory_file: String,
    learning_directory: String,
}
#[derive(Serialize, JsonSchema)]
struct Envelope<T> {
    storage: Scope,
    data: T,
}
#[derive(Serialize, Deserialize, JsonSchema)]
struct MemoryView {
    id: String,
    content: String,
    tags: Vec<String>,
    created_at: String,
    item_type: String,
    importance: String,
    last_accessed: Option<String>,
    access_count: u32,
    associations: HashMap<String, String>,
}
#[derive(Serialize, JsonSchema)]
struct MemoryPage {
    items: Vec<MemoryView>,
    count: usize,
}
#[derive(Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum LearningView {
    Failure {
        id: String,
        path: String,
        command: String,
        error_output: String,
        exit_code: i32,
        correction: Option<String>,
    },
    Correction {
        id: String,
        path: String,
        original: String,
        corrected: String,
        context: String,
    },
}
impl From<SavedLearning> for LearningView {
    fn from(saved: SavedLearning) -> Self {
        let path = saved.path.to_string_lossy().into_owned();
        match saved.record {
            LearningRecord::Failure(record) => Self::Failure {
                id: record.id,
                path,
                command: record.command,
                error_output: record.error_output,
                exit_code: record.exit_code,
                correction: record.correction,
            },
            LearningRecord::Correction(record) => Self::Correction {
                id: record.id,
                path,
                original: record.original,
                corrected: record.corrected,
                context: record.context_description,
            },
        }
    }
}
#[derive(Serialize, JsonSchema)]
struct LearningPage {
    items: Vec<LearningView>,
    count: usize,
}
#[derive(Serialize, JsonSchema)]
struct Mapping {
    pattern: String,
    concept_id: u64,
    replacement: String,
    display: String,
}
#[derive(Serialize, JsonSchema)]
struct Compilation {
    path: String,
    count: usize,
    mappings: Vec<Mapping>,
    activated: bool,
}
#[derive(Serialize, JsonSchema)]
struct Note {
    path: String,
    markdown: String,
}
#[derive(Serialize, JsonSchema)]
struct Export {
    directory: String,
    files: Vec<Note>,
    registered: bool,
}

fn spec<I: JsonSchema, O: JsonSchema>(
    name: &'static str,
    description: &'static str,
    read_only: bool,
    destructive: bool,
) -> ToolSpec {
    let schema = |schema: schemars::Schema| serde_json::to_value(schema).expect("schema is JSON");
    ToolSpec::new(
        name,
        name,
        description,
        schema(schema_for!(I)),
        ToolAnnotations {
            read_only,
            destructive,
            idempotent: read_only,
            open_world: false,
        },
        CAPABILITY,
    )
    .without_title()
    .with_output_schema(schema(schema_for!(Envelope<O>)))
}

/// One `agent_*` tool over the shared store.
struct AgentTool {
    spec: ToolSpec,
    store: Arc<Mutex<AgentStore>>,
}

#[async_trait]
impl Tool for AgentTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        call_guarded(&self.store, ctx, &self.spec.name, args).await
    }
}

/// With a store, an `agent_*` name that is not one of [`NAMES`] is invalid
/// params, "Unknown agent tool", as before the registry move, rather than
/// the registry's unknown-tool error.
pub(crate) struct UnknownAgentTool;

#[async_trait]
impl ToolGate for UnknownAgentTool {
    async fn authorise(&self, name: &str, spec: Option<&ToolSpec>) -> Result<(), ToolError> {
        if spec.is_none() && name.starts_with("agent_") {
            return Err(unknown_agent_tool());
        }
        Ok(())
    }
}

fn unknown_agent_tool() -> ToolError {
    ToolError::InvalidParams("Unknown agent tool".into())
}

/// The `agent_*` tools over `store`, in [`NAMES`] order.
pub(crate) fn tools(store: Arc<Mutex<AgentStore>>) -> Vec<Arc<dyn Tool>> {
    specs()
        .into_iter()
        .map(|spec| {
            Arc::new(AgentTool {
                spec,
                store: Arc::clone(&store),
            }) as Arc<dyn Tool>
        })
        .collect()
}

fn specs() -> Vec<ToolSpec> {
    vec![
        spec::<CaptureMemory, MemoryView>(
            "agent_memory_capture",
            "Save authored content and optional provenance tag to the explicit local store, then return actual readback. Existing memory semantics retain the newest 100 short-term items. No role/project isolation is inferred from cwd.",
            false,
            true,
        ),
        spec::<Id, MemoryView>(
            "agent_memory_show",
            "Read one exact saved memory ID from the configured local store. Unknown IDs return an error.",
            true,
            false,
        ),
        spec::<Page, MemoryPage>(
            "agent_memory_list",
            "List actual saved memory records with stable bounded pagination. This is local store enumeration, not semantic retrieval.",
            true,
            false,
        ),
        spec::<CaptureLearning, LearningView>(
            "agent_learning_capture",
            "Record a supplied failed-command observation with secret redaction. Does not execute the command or activate a hook.",
            false,
            false,
        ),
        spec::<QueryLearning, LearningPage>(
            "agent_learning_query",
            "Query actual stored failures and explicit corrections by case-insensitive text. This does not execute commands or rank by a role graph.",
            true,
            false,
        ),
        spec::<CorrectLearning, LearningView>(
            "agent_learning_correct",
            "Annotate one exact failed-learning ID with a correction. Annotation alone creates no compiled rule.",
            false,
            true,
        ),
        spec::<AddCorrection, LearningView>(
            "agent_correction_add",
            "Create an explicit ToolPreference correction using existing Terraphim types. Compile and KG export are separate calls; no hook activation.",
            false,
            false,
        ),
        spec::<Empty, Compilation>(
            "agent_correction_compile",
            "Compile existing ToolPreference corrections into a fresh thesaurus JSON under the configured root. Return actual mappings and saved path. No active file is replaced and no hook is activated.",
            false,
            false,
        ),
        spec::<Empty, Export>(
            "agent_correction_export_kg",
            "Export ToolPreference corrections into fresh Logseq-compatible Markdown notes containing synonyms::. Return actual saved notes. This does not register a graph in a role or activate a hook.",
            false,
            false,
        ),
    ]
}
fn parse<T: DeserializeOwned>(arguments: Value) -> Result<T, ToolError> {
    serde_json::from_value(arguments)
        .map_err(|error| ToolError::InvalidParams(format!("Invalid agent tool arguments: {error}")))
}
fn response<T: Serialize>(store: &AgentStore, data: T) -> anyhow::Result<ToolOutput> {
    Ok(ToolOutput::structured(serde_json::to_value(Envelope {
        storage: Scope {
            root: store.root().to_string_lossy().into_owned(),
            memory_file: store.memory_path().to_string_lossy().into_owned(),
            learning_directory: store
                .root()
                .join("terraphim/learnings")
                .to_string_lossy()
                .into_owned(),
        },
        data,
    })?))
}
fn memory_view(value: impl Serialize) -> anyhow::Result<MemoryView> {
    Ok(serde_json::from_value(serde_json::to_value(value)?)?)
}

/// Cancellation is honoured before acquiring the real store transaction. Once
/// a bounded synchronous commit starts, cancellation is not a rollback.
/// `ctx` carries the request's cancellation signal.
async fn call_guarded(
    store: &Mutex<AgentStore>,
    ctx: &ToolContext,
    name: &str,
    arguments: Value,
) -> Result<ToolOutput, ToolError> {
    let cancelled = || ToolError::Internal("Request cancelled before storage operation".into());
    let guard = tokio::select! {
        biased;
        _ = ctx.cancelled() => return Err(cancelled()),
        guard = store.lock() => guard,
    };
    if ctx.is_cancelled() {
        return Err(cancelled());
    }
    call(&guard, name, arguments)
}

fn call(store: &AgentStore, name: &str, arguments: Value) -> Result<ToolOutput, ToolError> {
    // Parse first: serde rejects wrong types, integer overflow and unknown fields.
    // Application failures retain isError=true and never emit success-shaped data.
    let result: anyhow::Result<ToolOutput> = match name {
        "agent_memory_capture" => {
            let args: CaptureMemory = parse(arguments)?;
            (|| {
                response(
                    store,
                    memory_view(
                        store.memory_capture(&args.content, args.provenance_tag.as_deref())?,
                    )?,
                )
            })()
        }
        "agent_memory_show" => {
            let args: Id = parse(arguments)?;
            (|| response(store, memory_view(store.memory_show(&args.id)?)?))()
        }
        "agent_memory_list" => {
            let args: Page = parse(arguments)?;
            (|| {
                let items = store
                    .memory_list(args.limit, args.offset)?
                    .into_iter()
                    .map(memory_view)
                    .collect::<anyhow::Result<Vec<_>>>()?;
                let count = items.len();
                response(store, MemoryPage { items, count })
            })()
        }
        "agent_learning_capture" => {
            let args: CaptureLearning = parse(arguments)?;
            (|| {
                response(
                    store,
                    LearningView::from(store.learning_capture(
                        &args.command,
                        &args.error_output,
                        args.exit_code,
                    )?),
                )
            })()
        }
        "agent_learning_query" => {
            let args: QueryLearning = parse(arguments)?;
            (|| {
                let items: Vec<_> = store
                    .learning_query(&args.query, args.limit)?
                    .into_iter()
                    .map(LearningView::from)
                    .collect();
                let count = items.len();
                response(store, LearningPage { items, count })
            })()
        }
        "agent_learning_correct" => {
            let args: CorrectLearning = parse(arguments)?;
            (|| {
                response(
                    store,
                    LearningView::from(store.learning_correct(&args.id, &args.correction)?),
                )
            })()
        }
        "agent_correction_add" => {
            let args: AddCorrection = parse(arguments)?;
            (|| {
                response(
                    store,
                    LearningView::from(store.correction_add(
                        &args.original,
                        &args.corrected,
                        &args.context,
                    )?),
                )
            })()
        }
        "agent_correction_compile" => {
            let _: Empty = parse(arguments)?;
            (|| {
                let compiled = store.correction_compile()?;
                let mut mappings: Vec<_> = (&compiled.thesaurus)
                    .into_iter()
                    .map(|(pattern, term)| Mapping {
                        pattern: pattern.to_string(),
                        concept_id: term.id,
                        replacement: term.value.to_string(),
                        display: term.display().to_owned(),
                    })
                    .collect();
                mappings.sort_by(|a, b| a.pattern.cmp(&b.pattern));
                response(
                    store,
                    Compilation {
                        path: compiled.path.to_string_lossy().into_owned(),
                        count: compiled.mappings,
                        mappings,
                        activated: false,
                    },
                )
            })()
        }
        "agent_correction_export_kg" => {
            let _: Empty = parse(arguments)?;
            (|| {
                let exported = store.correction_export_kg()?;
                response(
                    store,
                    Export {
                        directory: exported.directory.to_string_lossy().into_owned(),
                        files: exported
                            .files
                            .into_iter()
                            .map(|note| Note {
                                path: note.path.to_string_lossy().into_owned(),
                                markdown: note.markdown,
                            })
                            .collect(),
                        registered: false,
                    },
                )
            })()
        }
        _ => return Err(unknown_agent_tool()),
    };
    Ok(match result {
        Ok(result) => result,
        Err(error) => ToolOutput::error_text(
            json!({"error":format!("{error:#}"),"storage_root":store.root()}).to_string(),
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn with_a_store_unknown_agent_names_are_invalid_params() {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(Mutex::new(AgentStore::open(root.path()).unwrap()));
        let mut registry = terraphim_tools::ToolRegistry::new();
        for tool in tools(store) {
            registry.register_arc(tool).unwrap();
        }
        let server = terraphim_mcp::server::McpServer::builder(
            registry,
            ToolContext::new().grant(CAPABILITY),
        )
        .gate(UnknownAgentTool)
        .build();
        let unknown = server.call("agent_nope", json!({})).await.unwrap_err();
        assert!(matches!(unknown, ToolError::InvalidParams(m) if m == "Unknown agent tool"));
        let listed = server.call("agent_memory_list", json!({})).await.unwrap();
        assert_eq!(listed.structured_content.unwrap()["data"]["count"], 0);
        let other = server.call("no_such_tool", json!({})).await.unwrap_err();
        assert!(matches!(other, ToolError::NotFound(_)));
    }

    #[test]
    fn names_list_every_agent_tool_in_order() {
        let names: Vec<String> = specs().into_iter().map(|spec| spec.name).collect();
        assert_eq!(names, NAMES);
    }

    #[tokio::test]
    async fn cancellation_while_queued_never_writes_but_cancellation_after_commit_is_not_rollback()
    {
        let root = tempfile::tempdir().unwrap();
        let store = Mutex::new(AgentStore::open(root.path()).unwrap());
        let held = store.lock().await;
        let cancellation = tokio_util::sync::CancellationToken::new();
        let ctx = ToolContext::new().with_cancellation(cancellation.clone());
        let operation = call_guarded(
            &store,
            &ctx,
            "agent_memory_capture",
            json!({"content":"cancelled pending input"}),
        );
        tokio::pin!(operation);
        // The real mutex is held: polling the actual operation cannot mutate storage.
        tokio::select! {
            biased;
            result = &mut operation => panic!("queued operation unexpectedly finished: {result:?}"),
            _ = tokio::task::yield_now() => (),
        }
        cancellation.cancel();
        assert!(operation.await.is_err());
        assert!(!held.memory_path().exists());
        drop(held);
        let committed_token = tokio_util::sync::CancellationToken::new();
        let committed_ctx = ToolContext::new().with_cancellation(committed_token.clone());
        let committed = call_guarded(
            &store,
            &committed_ctx,
            "agent_memory_capture",
            json!({"content":"acknowledged persisted output"}),
        )
        .await
        .unwrap();
        committed_token.cancel();
        let id = committed.structured_content.as_ref().unwrap()["data"]["id"]
            .as_str()
            .unwrap();
        let persisted = store.lock().await.memory_show(id).unwrap();
        assert_eq!(persisted.content, "acknowledged persisted output");
    }
}
