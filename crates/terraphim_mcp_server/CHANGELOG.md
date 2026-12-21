# Changelog

## 2.0.0

The server now runs on `terraphim_mcp` over the `terraphim_tools` registry (terraphim-ai#3633). `terraphim_mcp` is the only crate that imports rmcp, so this crate's default build carries no rmcp. This is a breaking release of the library; the binary keeps its flags.

### Binary

- `--sse` now serves MCP streamable HTTP at `/mcp`. The legacy `/sse` and `/message` endpoints are gone (rmcp 3 removed that transport). `/health` reports `"transport":"streamable-http"`.
- On a loopback bind address the HTTP server refuses a `Host` header that is not a loopback name (DNS rebinding guard).
- The selected role's autocomplete index is built at startup in both transports, not only over stdio.

### Library: added

- `build_server(config, version, agent_store) -> Result<McpServer, BuildError>`.
- Re-exports `McpServer`, `HttpConfig` and `ServeError` from `terraphim_mcp`.

### Library: changed

- `resource_mapper::TerraphimResourceMapper` returns `terraphim_mcp::server::ResourceInfo` and `ResourceText` instead of rmcp's `Resource` and `ResourceContents`.

### Library: removed

`McpService` is removed, together with the rmcp 0.9 dependency it needed (terraphim-clients#590); the crate has no rmcp of its own. In-process callers use `McpServer::call` on the server from `build_server`, with the tool name shown and the same arguments as a JSON object.

| Removed | Replacement (`McpServer::call`) |
| --- | --- |
| `update_config_tool` | `call("update_config_tool", ..)` |
| `build_autocomplete_index` | `call("build_autocomplete_index", ..)` |
| `autocomplete_terms` | `call("autocomplete_terms", ..)` |
| `autocomplete_with_snippets` | `call("autocomplete_with_snippets", ..)` |
| `fuzzy_autocomplete_search` | `call("fuzzy_autocomplete_search", ..)` |
| `fuzzy_autocomplete_search_levenshtein` | `call("fuzzy_autocomplete_search_levenshtein", ..)` |
| `fuzzy_autocomplete_search_jaro_winkler` | `call("fuzzy_autocomplete_search_jaro_winkler", ..)` |
| `serialize_autocomplete_index` | `call("serialize_autocomplete_index", ..)` |
| `deserialize_autocomplete_index` | `call("deserialize_autocomplete_index", ..)` |
| `find_matches` | `call("find_matches", ..)` |
| `replace_matches` | `call("replace_matches", ..)` |
| `extract_paragraphs_from_automata` | `call("extract_paragraphs_from_automata", ..)` |
| `json_decode` | `call("json_decode", ..)` |
| `load_thesaurus` | `call("load_thesaurus", ..)` |
| `load_thesaurus_from_json` | `call("load_thesaurus_from_json", ..)` |
| `is_all_terms_connected_by_path` | `call("is_all_terms_connected_by_path", ..)` |
| `multi_grep_files` | `call("terraphim_multi_grep", ..)` |
| `init_autocomplete_default` | `call("build_autocomplete_index", {})`; `build_server` does this at startup |
| `update_config` | none: update the configuration through the `update_config_tool` tool |
| `terraphim_service` | none: build a `terraphim_service::TerraphimService` from your own `ConfigState` |
| `with_agent_store` | `build_server(.., Some(store))`; the `agent_*` tools are served only by the MCP server |
| `frecency` | none: the server never used the frecency tracker for scoring |
| `impl ServerHandler for McpService` (rmcp 0.9) | `build_server`, served by `terraphim_mcp` |

`TerraphimMcpError` is removed: errors are `BuildError` or `ServeError` from the server, and tool errors come back in the `terraphim_mcp` call result.
