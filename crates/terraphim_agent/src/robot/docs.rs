//! Self-documentation API for robot mode
//!
//! Provides introspection capabilities for AI agents to discover
//! available commands, their arguments, and expected responses.

use serde::{Deserialize, Serialize};

use super::schema::{CapabilitiesData, FeatureFlags};

/// Self-documentation provider
#[derive(Debug)]
pub struct SelfDocumentation {
    commands: Vec<CommandDoc>,
}

impl SelfDocumentation {
    /// Create documentation with all available commands
    pub fn new() -> Self {
        Self {
            commands: Self::build_command_docs(),
        }
    }

    /// Get capabilities summary
    pub fn capabilities(&self) -> Capabilities {
        Capabilities {
            name: "terraphim-agent".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            description: "Privacy-first AI assistant with knowledge graph search".to_string(),
            features: FeatureFlags::default(),
            commands: self.commands.iter().map(|c| c.name.clone()).collect(),
            supported_formats: vec![
                "json".to_string(),
                "jsonl".to_string(),
                "minimal".to_string(),
                "table".to_string(),
            ],
        }
    }

    /// Get capabilities as data structure for JSON response
    pub fn capabilities_data(&self) -> CapabilitiesData {
        CapabilitiesData {
            name: "terraphim-agent".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            description: "Privacy-first AI assistant with knowledge graph search".to_string(),
            features: FeatureFlags::default(),
            commands: self.commands.iter().map(|c| c.name.clone()).collect(),
            supported_formats: vec![
                "json".to_string(),
                "jsonl".to_string(),
                "minimal".to_string(),
                "table".to_string(),
            ],
            index_status: None,
        }
    }

    /// Get schema for a specific command
    pub fn schema(&self, command: &str) -> Option<&CommandDoc> {
        self.commands.iter().find(|c| c.name == command)
    }

    /// Get all command schemas
    pub fn all_schemas(&self) -> &[CommandDoc] {
        &self.commands
    }

    /// Get examples for a specific command
    pub fn examples(&self, command: &str) -> Option<&[ExampleDoc]> {
        self.schema(command).map(|c| c.examples.as_slice())
    }

    /// Build documentation for all commands
    fn build_command_docs() -> Vec<CommandDoc> {
        #[allow(unused_mut)] // mut needed with feature gates
        let mut docs = vec![
            // Search command
            CommandDoc {
                name: "search".to_string(),
                aliases: vec!["q".to_string(), "query".to_string(), "find".to_string()],
                description: "Search documents using semantic and keyword matching".to_string(),
                arguments: vec![ArgumentDoc {
                    name: "query".to_string(),
                    arg_type: "string".to_string(),
                    required: true,
                    description: "Search query text".to_string(),
                    default: None,
                }],
                flags: vec![
                    FlagDoc {
                        name: "--folder".to_string(),
                        short: None,
                        flag_type: "path".to_string(),
                        default: None,
                        description: "Search local Markdown and text passages using a case-insensitive literal query. The folder result has scope, folder, chunks and partial fields.".to_string(),
                    },
                    FlagDoc {
                        name: "--role".to_string(),
                        short: Some("-r".to_string()),
                        flag_type: "string".to_string(),
                        default: Some("current".to_string()),
                        description: "Role context for search".to_string(),
                    },
                    FlagDoc {
                        name: "--limit".to_string(),
                        short: Some("-l".to_string()),
                        flag_type: "integer".to_string(),
                        default: Some("10".to_string()),
                        description: "Maximum results to return (default 50 with --folder)".to_string(),
                    },
                    FlagDoc {
                        name: "--semantic".to_string(),
                        short: None,
                        flag_type: "boolean".to_string(),
                        default: Some("false".to_string()),
                        description: "Enable semantic search".to_string(),
                    },
                    FlagDoc {
                        name: "--concepts".to_string(),
                        short: None,
                        flag_type: "boolean".to_string(),
                        default: Some("false".to_string()),
                        description: "Include concept matches".to_string(),
                    },
                ],
                examples: vec![
                    ExampleDoc {
                        description: "Find a literal passage and its source line".to_string(),
                        command: "terraphim-agent --robot search 'rollback lead' --folder ./notes".to_string(),
                        output: None,
                    },
                    ExampleDoc {
                        description: "Basic search".to_string(),
                        command: "/search async error handling".to_string(),
                        output: None,
                    },
                    ExampleDoc {
                        description: "Search with role and limit".to_string(),
                        command: "/search database migration --role DevOps --limit 5".to_string(),
                        output: None,
                    },
                ],
                response_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "results": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "rank": {"type": "integer"},
                                    "id": {"type": "string"},
                                    "title": {"type": "string"},
                                    "url": {"type": "string"},
                                    "score": {"type": "number"},
                                    "preview": {"type": "string"}
                                }
                            }
                        },
                        "scope": {"const": "folder"},
                        "folder": {"type": "string"},
                        "partial": {"type": "boolean"},
                        "chunks": {"type": "array", "items": {"type": "object", "properties": {
                            "source": {"type": "string"}, "content": {"type": "string"},
                            "line_start": {"type": "integer"}, "line_end": {"type": "integer"}
                        }}},
                        "total_matches": {"type": "integer"},
                        "concepts_matched": {"type": "array", "items": {"type": "string"}}
                    }
                }),
                repl_only: false,
            },
            // Config command
            CommandDoc {
                name: "config".to_string(),
                aliases: vec!["c".to_string(), "cfg".to_string()],
                description: "View and modify configuration".to_string(),
                arguments: vec![ArgumentDoc {
                    name: "subcommand".to_string(),
                    arg_type: "string".to_string(),
                    required: true,
                    description: "Subcommand: show, set".to_string(),
                    default: None,
                }],
                flags: vec![],
                examples: vec![
                    ExampleDoc {
                        description: "Show current configuration".to_string(),
                        command: "/config show".to_string(),
                        output: None,
                    },
                    ExampleDoc {
                        description: "Set configuration value".to_string(),
                        command: "/config set selected_role Engineer".to_string(),
                        output: None,
                    },
                ],
                response_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "config": {"type": "object"}
                    }
                }),
                repl_only: false,
            },
            // Role command
            CommandDoc {
                name: "role".to_string(),
                aliases: vec!["r".to_string()],
                description: "Manage roles".to_string(),
                arguments: vec![ArgumentDoc {
                    name: "subcommand".to_string(),
                    arg_type: "string".to_string(),
                    required: true,
                    description: "Subcommand: list, select".to_string(),
                    default: None,
                }],
                flags: vec![],
                examples: vec![
                    ExampleDoc {
                        description: "List available roles".to_string(),
                        command: "/role list".to_string(),
                        output: None,
                    },
                    ExampleDoc {
                        description: "Select a role".to_string(),
                        command: "/role select Engineer".to_string(),
                        output: None,
                    },
                ],
                response_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "roles": {"type": "array", "items": {"type": "string"}},
                        "current_role": {"type": "string"}
                    }
                }),
                repl_only: false,
            },
            // Graph command
            CommandDoc {
                name: "graph".to_string(),
                aliases: vec!["g".to_string(), "kg".to_string()],
                description: "Display knowledge graph concepts".to_string(),
                arguments: vec![],
                flags: vec![FlagDoc {
                    name: "--top-k".to_string(),
                    short: Some("-k".to_string()),
                    flag_type: "integer".to_string(),
                    default: Some("10".to_string()),
                    description: "Number of top concepts to show".to_string(),
                }],
                examples: vec![
                    ExampleDoc {
                        description: "Show top concepts".to_string(),
                        command: "/graph".to_string(),
                        output: None,
                    },
                    ExampleDoc {
                        description: "Show top 20 concepts".to_string(),
                        command: "/graph --top-k 20".to_string(),
                        output: None,
                    },
                ],
                response_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "concepts": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "term": {"type": "string"},
                                    "count": {"type": "integer"}
                                }
                            }
                        }
                    }
                }),
                repl_only: false,
            },
            // VM command (REPL-only, feature-gated to firecracker)
            CommandDoc {
                name: "vm".to_string(),
                aliases: vec![],
                description: "Manage Firecracker VMs".to_string(),
                arguments: vec![ArgumentDoc {
                    name: "subcommand".to_string(),
                    arg_type: "string".to_string(),
                    required: true,
                    description: "Subcommand: list, pool, status, metrics, execute, agent, tasks, allocate, release, monitor".to_string(),
                    default: None,
                }],
                flags: vec![
                    FlagDoc {
                        name: "--vm-id".to_string(),
                        short: None,
                        flag_type: "string".to_string(),
                        default: None,
                        description: "VM identifier".to_string(),
                    },
                ],
                examples: vec![
                    ExampleDoc {
                        description: "List VMs".to_string(),
                        command: "/vm list".to_string(),
                        output: None,
                    },
                    ExampleDoc {
                        description: "Execute code in VM".to_string(),
                        command: "/vm execute python print('hello')".to_string(),
                        output: None,
                    },
                ],
                response_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "vms": {"type": "array"},
                        "status": {"type": "string"}
                    }
                }),
                repl_only: true,
            },
            CommandDoc {
                name: "agenda".into(),
                aliases: vec![],
                description: "Read and edit a device-local task calendar shared with Desktop.".into(),
                arguments: vec![ArgumentDoc {
                    name: "command".into(), arg_type: "subcommand".into(), required: false,
                    description: "list, task, reserve, move or cancel. See agenda <command> --help for its arguments.".into(),
                    default: Some("list".into()),
                }],
                flags: vec![],
                examples: vec![ExampleDoc {
                    description: "Show seven calendar days in a named zone".into(),
                    command: "terraphim-agent --robot agenda list --day 2027-04-12 --days 7 --zone Europe/London".into(),
                    output: None,
                }],
                response_schema: serde_json::json!({
                    "type": "object",
                    "required": ["state", "slots", "zone"],
                    "properties": {
                        "state": {"enum": ["agenda", "preview", "saved", "cancelled"]},
                        "slots": {"type": "array", "items": {"type": "object", "required": ["id", "task", "start", "end", "local_start", "minutes", "revision", "zone", "title"]}},
                        "day": {"type": "string"}, "zone": {"type": "string"},
                        "confirmation": {"type": "string"}
                    }
                }),
                repl_only: false,
            },
            // Help command
            CommandDoc {
                name: "help".to_string(),
                aliases: vec!["h".to_string(), "?".to_string()],
                description: "Show help information".to_string(),
                arguments: vec![ArgumentDoc {
                    name: "command".to_string(),
                    arg_type: "string".to_string(),
                    required: false,
                    description: "Command to get help for".to_string(),
                    default: None,
                }],
                flags: vec![],
                examples: vec![
                    ExampleDoc {
                        description: "Show all commands".to_string(),
                        command: "/help".to_string(),
                        output: None,
                    },
                    ExampleDoc {
                        description: "Get help for search".to_string(),
                        command: "/help search".to_string(),
                        output: None,
                    },
                ],
                response_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "commands": {"type": "array"},
                        "help_text": {"type": "string"}
                    }
                }),
                repl_only: false,
            },
            // Robot command (self-documentation)
            CommandDoc {
                name: "robot".to_string(),
                aliases: vec![],
                description: "Robot mode commands for AI agents".to_string(),
                arguments: vec![ArgumentDoc {
                    name: "subcommand".to_string(),
                    arg_type: "string".to_string(),
                    required: true,
                    description: "Subcommand: capabilities, schemas, examples".to_string(),
                    default: None,
                }],
                flags: vec![
                    FlagDoc {
                        name: "--format".to_string(),
                        short: Some("-f".to_string()),
                        flag_type: "string".to_string(),
                        default: Some("json".to_string()),
                        description: "Output format: json, jsonl, minimal, table".to_string(),
                    },
                ],
                examples: vec![
                    ExampleDoc {
                        description: "Get capabilities".to_string(),
                        command: "/robot capabilities".to_string(),
                        output: None,
                    },
                    ExampleDoc {
                        description: "Get schema for search".to_string(),
                        command: "/robot schemas search".to_string(),
                        output: None,
                    },
                ],
                response_schema: serde_json::json!({
                    "type": "object"
                }),
                repl_only: false,
            },
        ];

        // Add the top-level CLI `chat` subcommand. This is `Command::Chat`
        // in `main.rs` (gated by `--features llm`, default-on). It is
        // separate from the REPL `chat` command below, which is registered
        // by `repl::commands` and gated by `--features repl-chat`. Both can
        // appear in schemas in a `repl-chat` build (which transitively
        // enables `llm`); the REPL one is `repl_only: true`, the CLI one is
        // `repl_only: false`. Refs structural-pr-review P1 (terraphim-clients#134).
        #[cfg(feature = "llm")]
        {
            docs.push(CommandDoc {
                name: "chat".to_string(),
                aliases: vec![],
                description: "One-shot chat with the AI for a specific role (top-level CLI subcommand).".to_string(),
                arguments: vec![ArgumentDoc {
                    name: "prompt".to_string(),
                    arg_type: "string".to_string(),
                    required: true,
                    description: "Prompt to send to the model.".to_string(),
                    default: None,
                }],
                flags: vec![
                    FlagDoc {
                        name: "--role".to_string(),
                        short: Some("-r".to_string()),
                        flag_type: "string".to_string(),
                        default: None,
                        description: "Role to scope the chat to.".to_string(),
                    },
                    FlagDoc {
                        name: "--model".to_string(),
                        short: Some("-m".to_string()),
                        flag_type: "string".to_string(),
                        default: None,
                        description: "Model override (defaults to the role's configured model).".to_string(),
                    },
                ],
                examples: vec![
                    ExampleDoc {
                        description: "One-shot chat with the active role".to_string(),
                        command: "terraphim-agent chat \"What is the guard priority order?\"".to_string(),
                        output: None,
                    },
                    ExampleDoc {
                        description: "Chat scoped to a specific role and model".to_string(),
                        command: "terraphim-agent --role \"Terraphim Engineer\" chat \"Summarise the ADR-002 rationale\" --model gpt-4o-mini".to_string(),
                        output: None,
                    },
                ],
                response_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "response": {"type": "string"}
                    }
                }),
                repl_only: false,
            });
        }

        // Add the REPL `chat` and `summarize` commands. These are registered
        // by `repl::commands` (gated by `--features repl-chat`) and have no
        // top-level CLI parity. The CLI `chat` subcommand above is a separate
        // entry. Refs structural-pr-review P1 (terraphim-clients#134) and
        // P2 (summarize `repl_only` correctness).
        #[cfg(feature = "repl-chat")]
        {
            docs.push(CommandDoc {
                name: "chat".to_string(),
                aliases: vec![],
                description: "Interactive chat with AI (REPL command).".to_string(),
                arguments: vec![ArgumentDoc {
                    name: "message".to_string(),
                    arg_type: "string".to_string(),
                    required: false,
                    description: "Message to send".to_string(),
                    default: None,
                }],
                flags: vec![],
                examples: vec![ExampleDoc {
                    description: "Send a message".to_string(),
                    command: "/chat How do I handle errors in Rust?".to_string(),
                    output: None,
                }],
                response_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "response": {"type": "string"}
                    }
                }),
                repl_only: true,
            });

            docs.push(CommandDoc {
                name: "summarize".to_string(),
                aliases: vec![],
                description: "Summarize content (REPL command).".to_string(),
                arguments: vec![ArgumentDoc {
                    name: "target".to_string(),
                    arg_type: "string".to_string(),
                    required: true,
                    description: "Document ID or text to summarize".to_string(),
                    default: None,
                }],
                flags: vec![],
                examples: vec![ExampleDoc {
                    description: "Summarize a document".to_string(),
                    command: "/summarize doc-123".to_string(),
                    output: None,
                }],
                response_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "summary": {"type": "string"}
                    }
                }),
                repl_only: true,
            });
        }

        #[cfg(feature = "repl-mcp")]
        {
            docs.push(CommandDoc {
                name: "autocomplete".to_string(),
                aliases: vec!["ac".to_string()],
                description: "Autocomplete terms from thesaurus".to_string(),
                arguments: vec![ArgumentDoc {
                    name: "query".to_string(),
                    arg_type: "string".to_string(),
                    required: true,
                    description: "Partial term to complete".to_string(),
                    default: None,
                }],
                flags: vec![FlagDoc {
                    name: "--limit".to_string(),
                    short: Some("-l".to_string()),
                    flag_type: "integer".to_string(),
                    default: Some("10".to_string()),
                    description: "Maximum suggestions".to_string(),
                }],
                examples: vec![ExampleDoc {
                    description: "Autocomplete a term".to_string(),
                    command: "/autocomplete auth".to_string(),
                    output: None,
                }],
                response_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "suggestions": {"type": "array", "items": {"type": "string"}}
                    }
                }),
                repl_only: false,
            });

            docs.push(CommandDoc {
                name: "extract".to_string(),
                aliases: vec![],
                description: "Extract paragraphs containing matched terms".to_string(),
                arguments: vec![ArgumentDoc {
                    name: "text".to_string(),
                    arg_type: "string".to_string(),
                    required: true,
                    description: "Text to extract from".to_string(),
                    default: None,
                }],
                flags: vec![FlagDoc {
                    name: "--exclude-term".to_string(),
                    short: None,
                    flag_type: "boolean".to_string(),
                    default: Some("false".to_string()),
                    description: "Exclude the matched term from output".to_string(),
                }],
                examples: vec![ExampleDoc {
                    description: "Extract paragraphs".to_string(),
                    command:
                        "/extract \"This text contains authentication and authorization concepts.\""
                            .to_string(),
                    output: None,
                }],
                response_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "paragraphs": {"type": "array", "items": {"type": "string"}}
                    }
                }),
                repl_only: false,
            });

            docs.push(CommandDoc {
                name: "find".to_string(),
                aliases: vec![],
                description: "Find term matches in text".to_string(),
                arguments: vec![ArgumentDoc {
                    name: "text".to_string(),
                    arg_type: "string".to_string(),
                    required: true,
                    description: "Text to search".to_string(),
                    default: None,
                }],
                flags: vec![],
                examples: vec![ExampleDoc {
                    description: "Find matches".to_string(),
                    command: "/find \"async programming patterns\"".to_string(),
                    output: None,
                }],
                response_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "matches": {"type": "array", "items": {"type": "object"}}
                    }
                }),
                repl_only: false,
            });

            docs.push(CommandDoc {
                name: "replace".to_string(),
                aliases: vec![],
                description: "Replace matched terms with links".to_string(),
                arguments: vec![ArgumentDoc {
                    name: "text".to_string(),
                    arg_type: "string".to_string(),
                    required: true,
                    description: "Text to process".to_string(),
                    default: None,
                }],
                flags: vec![FlagDoc {
                    name: "--format".to_string(),
                    short: Some("-f".to_string()),
                    flag_type: "string".to_string(),
                    default: Some("markdown".to_string()),
                    description: "Link format: markdown, wiki, html, plain".to_string(),
                }],
                examples: vec![ExampleDoc {
                    description: "Replace with markdown links".to_string(),
                    command: "/replace \"Learn about authentication\" --format markdown"
                        .to_string(),
                    output: None,
                }],
                response_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "result": {"type": "string"}
                    }
                }),
                repl_only: false,
            });

            docs.push(CommandDoc {
                name: "thesaurus".to_string(),
                aliases: vec!["th".to_string()],
                description: "Show thesaurus entries".to_string(),
                arguments: vec![],
                flags: vec![FlagDoc {
                    name: "--role".to_string(),
                    short: Some("-r".to_string()),
                    flag_type: "string".to_string(),
                    default: Some("current".to_string()),
                    description: "Role to get thesaurus for".to_string(),
                }],
                examples: vec![ExampleDoc {
                    description: "Show thesaurus".to_string(),
                    command: "/thesaurus".to_string(),
                    output: None,
                }],
                response_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "entries": {"type": "array"}
                    }
                }),
                repl_only: false,
            });
        }

        docs
    }
}

impl Default for SelfDocumentation {
    fn default() -> Self {
        Self::new()
    }
}

/// Capabilities summary
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Capabilities {
    pub name: String,
    pub version: String,
    pub description: String,
    pub features: FeatureFlags,
    pub commands: Vec<String>,
    pub supported_formats: Vec<String>,
}

/// Documentation for a single command
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandDoc {
    pub name: String,
    pub aliases: Vec<String>,
    pub description: String,
    pub arguments: Vec<ArgumentDoc>,
    pub flags: Vec<FlagDoc>,
    pub examples: Vec<ExampleDoc>,
    pub response_schema: serde_json::Value,
    /// True when this command is only available inside the REPL and is not a
    /// top-level `terraphim-agent` subcommand. Consumers parsing
    /// `terraphim-agent robot schemas` should filter these out when checking
    /// for top-level CLI parity.
    ///
    /// See `docs/plans/research-terraphim-grep-agent-2026-08-30.md` and
    /// `terraphim-clients#131`.
    #[serde(default)]
    pub repl_only: bool,
}

/// Documentation for a command argument
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArgumentDoc {
    pub name: String,
    #[serde(rename = "type")]
    pub arg_type: String,
    pub required: bool,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

/// Documentation for a command flag
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlagDoc {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short: Option<String>,
    #[serde(rename = "type")]
    pub flag_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    pub description: String,
}

/// Documentation for a command example
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExampleDoc {
    pub description: String,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_self_documentation_new() {
        let docs = SelfDocumentation::new();
        assert!(!docs.commands.is_empty());
    }

    #[test]
    fn test_capabilities() {
        let docs = SelfDocumentation::new();
        let caps = docs.capabilities();

        assert_eq!(caps.name, "terraphim-agent");
        assert!(!caps.commands.is_empty());
        assert!(caps.supported_formats.contains(&"json".to_string()));
    }

    #[test]
    fn test_schema_lookup() {
        let docs = SelfDocumentation::new();

        let search_doc = docs.schema("search");
        assert!(search_doc.is_some());
        assert_eq!(search_doc.unwrap().name, "search");

        let unknown_doc = docs.schema("nonexistent");
        assert!(unknown_doc.is_none());
    }

    #[test]
    fn test_examples() {
        let docs = SelfDocumentation::new();

        let examples = docs.examples("search");
        assert!(examples.is_some());
        assert!(!examples.unwrap().is_empty());
    }

    #[test]
    fn test_command_doc_serialization() {
        let docs = SelfDocumentation::new();
        let search_doc = docs.schema("search").unwrap();

        let json = serde_json::to_string(search_doc).unwrap();
        assert!(json.contains("search"));
        assert!(json.contains("query"));
    }

    #[test]
    fn test_search_aliases_present() {
        let docs = SelfDocumentation::new();
        let search_doc = docs.schema("search").unwrap();
        assert!(search_doc.aliases.contains(&"q".to_string()));
        assert!(search_doc.aliases.contains(&"query".to_string()));
        assert!(search_doc.aliases.contains(&"find".to_string()));
    }

    #[test]
    fn test_help_command_has_aliases() {
        let docs = SelfDocumentation::new();
        let help_doc = docs.schema("help").unwrap();
        assert!(help_doc.aliases.contains(&"h".to_string()));
        assert!(help_doc.aliases.contains(&"?".to_string()));
    }

    #[test]
    fn test_unknown_command_schema() {
        let docs = SelfDocumentation::new();
        assert!(docs.schema("nonexistent_xyz").is_none());
    }

    #[test]
    fn test_unknown_command_examples() {
        let docs = SelfDocumentation::new();
        assert!(docs.examples("nonexistent_xyz").is_none());
    }

    #[test]
    fn test_all_commands_have_names() {
        let docs = SelfDocumentation::new();
        for cmd in &docs.commands {
            assert!(!cmd.name.is_empty());
        }
    }

    #[test]
    fn test_command_doc_roundtrip() {
        let docs = SelfDocumentation::new();
        let config_doc = docs.schema("config").unwrap();
        let json = serde_json::to_string(config_doc).unwrap();
        let deserialized: CommandDoc = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.name, "config");
    }
}
