//! Secret redaction for session content.
//!
//! Applied to message content and session metadata during import, and to every
//! session record body before it is hashed and appended, so secrets found in AI
//! coding sessions (API keys, tokens, private keys, credentials in URLs) are not
//! persisted verbatim.

use crate::model::{ContentBlock, Message, Session};
use crate::record::{EffectRecord, RecordBody};
use regex::Regex;

/// Regex patterns: (pattern, replacement).
/// Ordered from most specific to least specific — Bearer is matched before bare sk- tokens
/// so that `Bearer sk-xxx` is replaced as a unit rather than leaving the `Bearer` label behind.
const SECRET_PATTERNS: &[(&str, &str)] = &[
    // PEM private key blocks, which span lines.
    (
        r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
        "[PRIVATE_KEY_REDACTED]",
    ),
    // HTTP Bearer tokens (must precede bare sk- / xox* patterns)
    (r"Bearer\s+[A-Za-z0-9\-._~+/]+=*", "Bearer [REDACTED]"),
    // AWS Access Key IDs: long-term (AKIA) and temporary (ASIA)
    (r"AKIA[A-Z0-9]{16}", "[AWS_KEY_REDACTED]"),
    (r"ASIA[A-Z0-9]{16}", "[AWS_KEY_REDACTED]"),
    // Stripe live secret and restricted keys
    (r"\b[sr]k_live_[A-Za-z0-9]{20,}", "[STRIPE_KEY_REDACTED]"),
    // xAI API keys
    (r"\bxai-[A-Za-z0-9]{20,}", "[XAI_KEY_REDACTED]"),
    // Google API keys
    (r"\bAIza[0-9A-Za-z\-_]{35}", "[GOOGLE_API_KEY_REDACTED]"),
    // Hugging Face access tokens
    (r"\bhf_[A-Za-z0-9]{30,}", "[HUGGINGFACE_TOKEN_REDACTED]"),
    // Slack tokens are distinctive enough to match without a prefix anchor.
    (r"xox[baprs]-[A-Za-z0-9\-]+", "[SLACK_TOKEN_REDACTED]"),
    // GitHub tokens: personal, OAuth, user-to-server, server-to-server,
    // refresh, and fine-grained personal access tokens
    (r"gh[pousr]_[A-Za-z0-9]{36}", "[GITHUB_TOKEN_REDACTED]"),
    (r"github_pat_[A-Za-z0-9_]{22,}", "[GITHUB_TOKEN_REDACTED]"),
    // GitLab personal access tokens
    (r"\bglpat-[A-Za-z0-9\-_]{20,}", "[GITLAB_TOKEN_REDACTED]"),
    // Database connection strings with embedded credentials
    (r"postgresql://[^@\s]+:[^@\s]+@", "postgresql://[REDACTED]@"),
    (r"mysql://[^@\s]+:[^@\s]+@", "mysql://[REDACTED]@"),
    (
        r"mongodb(?:\+srv)?://[^@\s]+:[^@\s]+@",
        "mongodb://[REDACTED]@",
    ),
    (r"redis://[^@\s]+:[^@\s]+@", "redis://[REDACTED]@"),
    // Any other URL with `user:password@` credentials, such as a git remote
    // `https://x-access-token:<token>@host/repo.git`.
    (
        r"\b([A-Za-z][A-Za-z0-9+.\-]*)://[^/@\s:]+:[^/@\s]+@",
        "$1://[REDACTED]@",
    ),
];

/// Redact secrets from a text string.
///
/// Applies regex patterns to replace API keys, tokens, and connection strings
/// with `[REDACTED]` placeholders. Safe to call on arbitrary text — returns the
/// input unchanged when no patterns match.
///
/// # Example
///
/// ```
/// use terraphim_sessions::redaction::redact_session_content;
///
/// let input = "curl -H 'Authorization: Bearer sk-1234567890abcdef1234567890abcdef'";
/// let redacted = redact_session_content(input);
/// assert!(redacted.contains("[REDACTED]"));
/// assert!(!redacted.contains("sk-1234567890abcdef1234567890abcdef"));
/// ```
/// Compiled redaction patterns, built once per process.
///
/// Compiling on every call is pathological: import over a large corpus
/// (hundreds of thousands of messages) would recompile the whole pattern
/// set per message. `OnceLock` keeps the build cost to one pay-up-front.
static COMPILED_PATTERNS: std::sync::OnceLock<Vec<(Regex, &'static str)>> =
    std::sync::OnceLock::new();
static ANTHROPIC_KEY_PATTERN: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
static OPENAI_KEY_PATTERN: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
static ESCAPED_PREFIX_PATTERN: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();

fn compiled_patterns() -> &'static [(Regex, &'static str)] {
    COMPILED_PATTERNS.get_or_init(|| {
        SECRET_PATTERNS
            .iter()
            .filter_map(|(pattern, replacement)| {
                Regex::new(pattern)
                    .map(|re| (re, *replacement))
                    .map_err(|e| tracing::warn!("invalid redaction pattern {pattern:?}: {e}"))
                    .ok()
            })
            .collect()
    })
}

pub fn redact_session_content(text: &str) -> String {
    let mut result = text.to_string();
    for (re, replacement) in compiled_patterns() {
        result = re.replace_all(&result, *replacement).to_string();
    }
    let anthropic = ANTHROPIC_KEY_PATTERN
        .get_or_init(|| Regex::new(r"sk-ant-[A-Za-z0-9\-_]{20,}").expect("valid regex"));
    let openai = OPENAI_KEY_PATTERN
        .get_or_init(|| Regex::new(r"sk-[A-Za-z0-9\-_]{20,}").expect("valid regex"));
    result = redact_sk_keys(&result, anthropic, "[ANTHROPIC_KEY_REDACTED]");
    result = redact_sk_keys(&result, openai, "[OPENAI_KEY_REDACTED]");
    result
}

fn redact_sk_keys(text: &str, pattern: &Regex, replacement: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut copied_until = 0;
    for matched in pattern.find_iter(text) {
        result.push_str(&text[copied_until..matched.start()]);
        if should_preserve_sk_word(text, matched.start(), matched.as_str()) {
            result.push_str(matched.as_str());
        } else {
            result.push_str(replacement);
        }
        copied_until = matched.end();
    }
    result.push_str(&text[copied_until..]);
    result
}

fn should_preserve_sk_word(text: &str, start: usize, token: &str) -> bool {
    let body = token.strip_prefix("sk-").unwrap_or(token);
    let segments: Vec<_> = body.split(['-', '_']).collect();
    let helicone_shaped_suffix = segments.iter().rev().take(4).count() == 4
        && segments
            .iter()
            .rev()
            .take(4)
            .all(|segment| segment.len() == 7 && is_ascii_lowercase_word(segment));
    let looks_like_prose = body.contains('-')
        && !body.bytes().any(|byte| byte.is_ascii_uppercase())
        && segments
            .iter()
            .all(|segment| is_ascii_lowercase_word(segment) || is_short_number_or_version(segment))
        && !helicone_shaped_suffix;
    if !looks_like_prose {
        return false;
    }

    let prefix = &text[..start];
    if prefix_ends_with_escape(prefix) {
        return false;
    }

    let immediately_preceded_by_letter = prefix
        .as_bytes()
        .last()
        .is_some_and(u8::is_ascii_alphabetic);
    let embedded_hyphenated_word = prefix
        .strip_suffix('-')
        .and_then(|before_hyphen| before_hyphen.as_bytes().last())
        .is_some_and(u8::is_ascii_lowercase);
    immediately_preceded_by_letter || embedded_hyphenated_word
}

fn is_ascii_lowercase_word(segment: &str) -> bool {
    !segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_lowercase())
}

fn is_short_number_or_version(segment: &str) -> bool {
    let digits = segment.strip_prefix('v').unwrap_or(segment);
    (1..=4).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit())
}

fn prefix_ends_with_escape(prefix: &str) -> bool {
    ESCAPED_PREFIX_PATTERN
        .get_or_init(|| {
            Regex::new(
                r"(?i)(?:\\u[0-9a-f]{4}|\\x[0-9a-f]{2}|\\[befnrt]|\\e\[[0-9;:]*[a-z]|%[0-9a-f]{2}|%25[0-9a-f]{2}|\x1b(?:\[[0-9;:]*[a-z]|\([a-z]))$",
            )
            .expect("valid regex")
        })
        .is_match(prefix)
}

/// Redact secrets from all text fields in a message in place.
pub(crate) fn redact_message(msg: &mut Message) {
    msg.content = redact_session_content(&msg.content);
    redact_json_value(&mut msg.extra);
    for block in &mut msg.blocks {
        match block {
            ContentBlock::Text { text } => {
                *text = redact_session_content(text);
            }
            ContentBlock::ToolResult { content, .. } => {
                *content = redact_session_content(content);
            }
            ContentBlock::ToolUse { id, name, input } => {
                *id = redact_session_content(id);
                *name = redact_session_content(name);
                redact_json_value(input);
                redact_json_keys(input);
            }
            ContentBlock::Image { source } => *source = redact_session_content(source),
        }
    }
}

/// Redact secrets from all messages and non-identity metadata across sessions.
/// Source paths remain usable locators and are excluded at the import boundary.
pub(crate) fn redact_sessions(sessions: &mut [Session]) {
    for session in sessions {
        redact_session_metadata_fields(session);
        for msg in &mut session.messages {
            redact_message(msg);
        }
    }
}

/// Redact every string leaf of a JSON value in place.
///
/// Only string values are rewritten; keys, numbers and the shape of the
/// value are left alone, so the result stays structurally identical.
pub fn redact_json_value(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(text) => *text = redact_session_content(text),
        serde_json::Value::Array(items) => items.iter_mut().for_each(redact_json_value),
        serde_json::Value::Object(map) => map.values_mut().for_each(redact_json_value),
        _ => {}
    }
}

// Structured tool arguments can contain user-provided property names.
pub(crate) fn redact_json_keys(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(object) => {
            for (key, mut child) in std::mem::take(object) {
                redact_json_keys(&mut child);
                object.insert(redact_session_content(&key), child);
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(redact_json_keys),
        _ => {}
    }
}

/// Redact a session record body in place: every string in an ACP update and
/// every string field of an effect (paths, ids, ref names, branches).
///
/// Idempotent: redacting an already redacted body leaves it unchanged, which
/// the record log relies on because it redacts before hashing.
pub fn redact_record_body(body: &mut RecordBody) {
    match body {
        RecordBody::Update(update) => {
            redact_json_value(update);
            redact_json_keys(update);
        }
        RecordBody::Effect(effect) => {
            let fields: Vec<&mut String> = match effect {
                EffectRecord::FileWrite {
                    path,
                    tool_call_id,
                    tool_name,
                    after_sha256,
                } => [path, tool_call_id, tool_name]
                    .into_iter()
                    .chain(after_sha256.as_mut())
                    .collect(),
                EffectRecord::Commit { commit } => vec![commit],
                EffectRecord::Push {
                    refname,
                    old,
                    new,
                    lease_id,
                } => [refname, old, new]
                    .into_iter()
                    .chain(lease_id.as_mut())
                    .collect(),
                EffectRecord::LeaseAcquired {
                    lease_id,
                    branch,
                    paths,
                } => [lease_id, branch]
                    .into_iter()
                    .chain(paths.iter_mut())
                    .collect(),
            };
            for field in fields {
                *field = redact_session_content(field);
            }
        }
    }
}

/// Redact session metadata in place: title, source path, project path,
/// model, tags and every string in the connector's extra metadata (where
/// connectors keep the working directory, git remote URL and branch).
pub fn redact_session_metadata(session: &mut Session) {
    let source_path = session.source_path.to_string_lossy();
    let redacted_source = redact_session_content(&source_path);
    if redacted_source != source_path {
        session.source_path = redacted_source.into();
    }
    redact_session_metadata_fields(session);
}

fn redact_session_metadata_fields(session: &mut Session) {
    if let Some(title) = session.title.as_mut() {
        *title = redact_session_content(title);
    }
    let metadata = &mut session.metadata;
    for field in [metadata.project_path.as_mut(), metadata.model.as_mut()]
        .into_iter()
        .flatten()
        .chain(metadata.tags.iter_mut())
    {
        *field = redact_session_content(field);
    }
    redact_json_value(&mut metadata.extra);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ContentBlock, Message, MessageRole};

    #[test]
    fn redact_openai_key() {
        let input = "sk-1234567890abcdef1234567890abcdef1234";
        let redacted = redact_session_content(input);
        assert!(
            !redacted.contains("sk-1234567890"),
            "key should be redacted"
        );
        assert!(redacted.contains("[OPENAI_KEY_REDACTED]"));
    }

    #[test]
    fn redacts_api_keys_after_encoded_and_non_letter_prefixes() {
        let secrets = [
            (format!("sk-{}", "O".repeat(30)), "[OPENAI_KEY_REDACTED]"),
            (
                format!("sk-ant-api03-{}", "A".repeat(30)),
                "[ANTHROPIC_KEY_REDACTED]",
            ),
            (format!("xoxb-{}", "S".repeat(30)), "[SLACK_TOKEN_REDACTED]"),
        ];
        let prefixes = [
            "",
            "_",
            r"\n",
            r"\t",
            "%3D",
            "\u{1b}[32m",
            r"\x1b[32m",
            r"\u001b[32m",
            " ",
            "\"",
            "=",
            ":",
        ];

        for (secret, replacement) in &secrets {
            for prefix in prefixes {
                assert_eq!(
                    redact_session_content(&format!("{prefix}{secret}")),
                    format!("{prefix}{replacement}"),
                    "failed to redact {secret} after prefix {prefix:?}"
                );
            }
        }

        let first = &secrets[0].0;
        let second = &secrets[1].0;
        assert_eq!(
            redact_session_content(&format!("_{first} _{second}")),
            "_[OPENAI_KEY_REDACTED] _[ANTHROPIC_KEY_REDACTED]"
        );
    }

    #[test]
    fn redacts_api_keys_after_round_four_bypass_prefixes() {
        let secrets = [
            (format!("sk-{}", "a1".repeat(15)), "[OPENAI_KEY_REDACTED]"),
            (
                format!("sk-ant-api03-{}", "a1".repeat(15)),
                "[ANTHROPIC_KEY_REDACTED]",
            ),
            (
                format!("xoxb-{}", "a1".repeat(15)),
                "[SLACK_TOKEN_REDACTED]",
            ),
        ];
        let prefixes = [
            r"\u000a",
            r"\u003d",
            r"\b",
            r"\f",
            r"\e[32m",
            r"\x1B[32m",
            r"\u001B[32m",
            r"\x1b[2K",
            r"\u001b[0K",
            "\u{1b}[0K",
            "\u{1b}[2K",
            "\u{1b}[38:5:1m",
            "\u{1b}(B",
            "%253D",
            "Bearer",
            "KEY",
        ];

        for (secret, replacement) in secrets {
            for prefix in prefixes {
                assert_eq!(
                    redact_session_content(&format!("{prefix}{secret}")),
                    format!("{prefix}{replacement}"),
                    "failed to redact {secret} after prefix {prefix:?}"
                );
            }
        }
    }

    #[test]
    fn redacts_hyphenated_vendor_keys_after_r5_bypass_prefixes() {
        let openrouter = format!("sk-or-v1-{}", "a1".repeat(32));
        let langfuse = "sk-lf-12345678-1234-1234-1234-123456789abc".to_string();
        let prefixes = [
            r"\x1B[32m",
            r"\u001B[32m",
            r"\x1b[2K",
            r"\u001b[0K",
            "Bearer",
            "KEY",
            r"\x1b[32m",
            r"\u001b[32m",
            r"\033[32m",
            r"\v",
            r"\a",
            r"\u{1b}[32m",
            r"\U0000000a",
            "%1B%5B32m",
            "\u{1b}[?25h",
            "key-",
            "desk-",
        ];

        for secret in [&openrouter, &langfuse] {
            for prefix in prefixes {
                let redacted = redact_session_content(&format!("{prefix}{secret}"));
                assert!(
                    !redacted.contains(secret),
                    "failed to redact {secret} after prefix {prefix:?}: {redacted}"
                );
                assert!(redacted.contains("[OPENAI_KEY_REDACTED]"));
            }
        }
    }

    #[test]
    fn redacts_short_segment_keys_after_glued_and_unrecognised_prefixes() {
        let groups = "abc2def-ghi3jkm-np4qrst-uvw5xyz";
        let secrets = [
            format!("sk-helicone-{groups}"),
            format!("sk-helicone-eu-{groups}"),
            format!("sk-cp-{groups}"),
            format!("sk-{groups}"),
            "sk-123e4567-e89b-12d3-a456-426614174000".to_string(),
            "sk-xy-123e4567-e89b-12d3-a456-426614174000".to_string(),
            "sk-abcdef123456789-123456789abcdef".to_string(),
            "sk-ab12cd34-ef56ab78-cd90ef12".to_string(),
            "sk-test_ab12cd34-ef567890ab12".to_string(),
            format!("sk-ab-{}", "a1".repeat(16)),
        ];
        let prefixes = [
            "KEY",
            "Bearer",
            "x",
            "K",
            "key-",
            r"\x1b[32m",
            r"\x1B[32m",
            r"\u001b[32m",
            r"\u001B[32m",
            r"\033[32m",
            r"\x1b[2K",
            r"\u001b[0K",
            r"\u{1b}[32m",
            "^[[32m",
            "[32m",
            "\u{1b}[?25h",
            r"\v",
            r"\a",
            r"\U0000000a",
            "%1B%5B32m",
        ];

        for secret in &secrets {
            for prefix in prefixes {
                let redacted = redact_session_content(&format!("{prefix}{secret}"));
                assert!(
                    !redacted.contains(secret),
                    "failed to redact {secret} after {prefix:?}: {redacted}"
                );
            }
        }
    }

    #[test]
    fn redacts_keys_when_the_match_starts_inside_a_glued_word() {
        let groups = "abc2def-ghi3jkm-np4qrst-uvw5xyz";
        let secrets = [
            format!("sk-helicone-{groups}"),
            format!("sk-{groups}"),
            "sk-lf-123e4567-e89b-12d3-a456-426614174000".to_string(),
            "sk-proj-123e4567-e89b-12d3-a456-426614174000".to_string(),
            "sk-svcacct-123e4567-e89b-12d3-a456-426614174000".to_string(),
        ];
        for word in [
            "task-booking-system-frontend",
            "task-id-1",
            "desk-my-notes_v2",
            "task-a_b-c",
        ] {
            for secret in &secrets {
                let input = format!("{word}{secret}");
                let redacted = redact_session_content(&input);
                assert!(
                    !redacted.contains(secret),
                    "glued key survived in {input}: {redacted}"
                );
            }
        }
    }

    #[test]
    fn redacts_all_letter_helicone_shaped_suffixes() {
        for secret in [
            "sk-abcdefg-hijkmnp-qrstuvw-xyzabcd",
            "sk-helicone-abcdefg-hijkmnp-qrstuvw-xyzabcd",
        ] {
            let input = format!("KEY{secret}");
            assert!(!redact_session_content(&input).contains(secret));
        }
    }

    #[test]
    fn redacts_embedded_and_swallowed_sk_keys() {
        let plain = format!("sk-{}", "b2".repeat(16));
        let openrouter = format!("sk-or-v1-{}", "c3".repeat(32));
        let langfuse = "sk-lf-87654321-4321-4321-4321-cba987654321";
        for (input, secret) in [
            (format!("desk-{plain}"), plain.as_str()),
            (
                format!("desk-booking-system-frontend_{plain}"),
                plain.as_str(),
            ),
            (
                format!("task-config-for-openrouter-{openrouter}"),
                openrouter.as_str(),
            ),
            (format!("task-config-for-langfuse-{langfuse}"), langfuse),
        ] {
            let redacted = redact_session_content(&input);
            assert!(
                !redacted.contains(secret),
                "embedded key survived in {input}: {redacted}"
            );
            assert!(redacted.contains("[OPENAI_KEY_REDACTED]"));
        }
    }

    #[test]
    fn ordinary_words_containing_sk_prefixes_remain_unchanged() {
        for text in [
            "desk-booking-system-frontend-v2",
            "desk-booking-system-frontend-v3",
            "task-booking-system-frontend-v2",
            "risk-assessment-report-long-name",
            "app-sk-translations-module-version-two",
            "task-sk-ant-notes-v1",
            "desk-booking-system-frontend_v2",
            "task-or-bug-triage-list-2026",
            "risk-or-reward-analysis-notes",
            "desk-or-chair-allocation-plan",
            "risk-lf-line-endings-cleanup-notes",
            "task-internationalisation-notes-v2",
            "risk-characterisation-summary-v2",
            "desk-booking-reconfigurability-v2",
            "task-for-desk-sk-rollout-plan-v2",
        ] {
            assert_eq!(redact_session_content(text), text);
        }

        for prefix in [r"\n", "%20", "\u{1b}[32m", "é"] {
            for text in [
                "desk-booking-system-frontend-v2",
                "task-booking-system-frontend-v2",
                "risk-assessment-report-long-name",
            ] {
                let input = format!("{prefix}{text}");
                assert_eq!(redact_session_content(&input), input);
            }
        }
    }

    #[test]
    fn redact_bearer_token() {
        let input = "Authorization: Bearer sk-1234567890abcdef1234567890abcdef";
        let redacted = redact_session_content(input);
        assert!(
            !redacted.contains("sk-1234567890"),
            "Bearer token should be redacted"
        );
        assert!(redacted.contains("[REDACTED]"));
    }

    #[test]
    fn redact_aws_key() {
        let input = "AWS key: AKIAIOSFODNN7EXAMPLE connected";
        let redacted = redact_session_content(input);
        assert!(redacted.contains("[AWS_KEY_REDACTED]"));
        assert!(!redacted.contains("AKIAIOSFODNN7EXAMPLE"));
    }

    #[test]
    fn redact_connection_string() {
        let input = "postgresql://admin:s3cr3tpass@localhost:5432/mydb";
        let redacted = redact_session_content(input);
        assert!(redacted.contains("[REDACTED]"));
        assert!(!redacted.contains("s3cr3tpass"));
    }

    #[test]
    fn safe_text_unchanged() {
        let input = "cargo build --release --workspace";
        assert_eq!(redact_session_content(input), input);
    }

    #[test]
    fn redact_github_token() {
        let input = "GITHUB_TOKEN=ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ1234567890";
        let redacted = redact_session_content(input);
        assert!(redacted.contains("[GITHUB_TOKEN_REDACTED]"));
        assert!(!redacted.contains("ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ1234567890"));
    }

    #[test]
    fn redact_message_content_and_text_block() {
        let secret = "sk-abcdefghijklmnopqrst12345678901234";
        let mut msg = Message {
            idx: 0,
            role: MessageRole::User,
            author: None,
            content: format!("API key: {secret}"),
            blocks: vec![ContentBlock::Text {
                text: format!("API key: {secret}"),
            }],
            created_at: None,
            extra: serde_json::Value::Null,
        };
        redact_message(&mut msg);
        assert!(
            !msg.content.contains(secret),
            "message.content should be redacted"
        );
        assert!(msg.content.contains("[OPENAI_KEY_REDACTED]"));
        if let ContentBlock::Text { text } = &msg.blocks[0] {
            assert!(!text.contains(secret), "text block should be redacted");
        } else {
            panic!("expected Text block");
        }
    }

    #[test]
    fn redact_message_tool_result_content() {
        let secret = "redis://user:hunter2@cache.internal:6379";
        let mut msg = Message {
            idx: 1,
            role: MessageRole::Tool,
            author: None,
            content: secret.to_string(),
            blocks: vec![ContentBlock::ToolResult {
                tool_use_id: "t1".to_string(),
                content: secret.to_string(),
                exit_code: 0,
            }],
            created_at: None,
            extra: serde_json::Value::Null,
        };
        redact_message(&mut msg);
        assert!(
            !msg.content.contains("hunter2"),
            "tool result content should be redacted"
        );
        if let ContentBlock::ToolResult { content, .. } = &msg.blocks[0] {
            assert!(
                !content.contains("hunter2"),
                "ToolResult block should be redacted"
            );
            assert!(content.contains("[REDACTED]"));
        } else {
            panic!("expected ToolResult block");
        }
    }

    /// Seeded secrets are assembled at run time so the source file never
    /// holds a string that a secret scanner would flag.
    fn seeded_secrets() -> Vec<(&'static str, String)> {
        vec![
            (
                "github",
                format!("ghp_{}", "A1b2C3d4E5".repeat(4).split_at(36).0),
            ),
            (
                "github fine-grained",
                format!("github_pat_{}", "11ABCDEFG0".repeat(3)),
            ),
            (
                "anthropic",
                format!("sk-ant-api03-{}", "x9Y8z7W6v5".repeat(4)),
            ),
            ("openai", format!("sk-proj-{}", "Q1w2E3r4T5".repeat(4))),
            ("aws", format!("AKIA{}", "IOSFODNN7EXAMPLE")),
            ("aws temporary", format!("ASIA{}", "ZZZZYYYYXXXXWWWW")),
            ("gitlab", format!("glpat-{}", "abcdEFGH1234ijklMNOP")),
            (
                "google",
                format!("AIza{}", "SyA1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q"),
            ),
            ("hugging face", format!("hf_{}", "aBcDeFgHiJ".repeat(3))),
            ("xai", format!("xai-{}", "Zz1Yy2Xx3Ww4Vv5Uu6Tt7")),
            ("stripe", format!("sk_live_{}", "51Hq2Kd3Lm4Np5Qr6St7")),
            (
                "pem",
                format!(
                    "-----BEGIN {k}-----\nMIIEpAIBAAKCAQEAseeded\nline2+/=\n-----END {k}-----",
                    k = "RSA PRIVATE KEY"
                ),
            ),
            (
                "url credentials",
                format!("https://x-access-token:{}@github.com/o/r.git", "t0k3nValue"),
            ),
        ]
    }

    #[test]
    fn redaction_known_answer() {
        let non_secret = "toolu_01RUbEaWZH8Sr8V8SnNh7nw1 call_2fa13a52a6ad4b48bee4680e124f1ef8 \
                          6a2787bb844587703129549aeb3fb022bc66befd3b16a9c77976195f20723a98 \
                          https://github.com/terraphim/terraphim-clients.git main";
        for (name, secret) in seeded_secrets() {
            let input = format!("before {secret} after");
            let redacted = redact_session_content(&input);
            assert!(
                !redacted.contains(&secret),
                "{name} secret survived: {redacted}"
            );
            assert!(redacted.starts_with("before ") && redacted.ends_with(" after"));
        }
        assert_eq!(redact_session_content(non_secret), non_secret);
        // Exact replacement for one seeded shape, so the replacement text is
        // pinned and not only the absence of the secret.
        assert_eq!(
            redact_session_content("remote https://bot:hunter2@git.example.org/o/r.git"),
            "remote https://[REDACTED]@git.example.org/o/r.git"
        );
    }

    #[test]
    fn redaction_is_idempotent() {
        for (_, secret) in seeded_secrets() {
            let once = redact_session_content(&format!("x {secret} y"));
            assert_eq!(redact_session_content(&once), once);
        }
    }

    #[test]
    fn redaction_covers_metadata_fields() {
        let token = format!("ghp_{}", "Z9y8X7w6V5".repeat(4).split_at(36).0);
        let remote = format!("https://ci:{token}@github.com/o/r.git");
        let mut session = Session {
            id: "codex:s1".into(),
            source: "codex".into(),
            external_id: "s1".into(),
            title: Some(format!("work on {token}")),
            source_path: format!("/tmp/{token}/rollout.jsonl").into(),
            started_at: None,
            ended_at: None,
            messages: vec![],
            metadata: crate::model::SessionMetadata::new(
                Some(format!("/work/{token}")),
                None,
                vec![],
                serde_json::json!({
                    "cwd": format!("/work/{token}"),
                    "git": {"branch": format!("feature/{token}"), "repository_url": remote},
                }),
            ),
        };
        redact_session_metadata(&mut session);
        let dump = serde_json::to_string(&session).unwrap();
        assert!(!dump.contains(&token), "token survived: {dump}");
        assert!(!dump.contains("ci:"), "URL credentials survived: {dump}");
        assert_eq!(
            session.metadata.extra["git"]["branch"],
            "feature/[GITHUB_TOKEN_REDACTED]"
        );
        assert_eq!(
            session.source_path,
            std::path::PathBuf::from("/tmp/[GITHUB_TOKEN_REDACTED]/rollout.jsonl")
        );
    }

    #[test]
    fn record_body_redaction_covers_updates_and_effects() {
        let key = format!("sk-ant-api03-{}", "x9Y8z7W6v5".repeat(4));
        let mut update = RecordBody::Update(serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "toolu_01RUbEaWZH8Sr8V8SnNh7nw1",
            "rawInput": {"file_path": "a/.env", "content": format!("KEY={key}\n")},
        }));
        redact_record_body(&mut update);
        let RecordBody::Update(value) = &update else {
            panic!("expected update")
        };
        assert_eq!(
            value["rawInput"]["content"],
            "KEY=[ANTHROPIC_KEY_REDACTED]\n"
        );
        assert_eq!(value["toolCallId"], "toolu_01RUbEaWZH8Sr8V8SnNh7nw1");

        let mut effect = RecordBody::Effect(EffectRecord::LeaseAcquired {
            lease_id: "l1".into(),
            branch: format!("b-{key}"),
            paths: vec![format!("{key}/x")],
        });
        redact_record_body(&mut effect);
        assert_eq!(
            effect,
            RecordBody::Effect(EffectRecord::LeaseAcquired {
                lease_id: "l1".into(),
                branch: "b-[ANTHROPIC_KEY_REDACTED]".into(),
                paths: vec!["[ANTHROPIC_KEY_REDACTED]/x".into()],
            })
        );
    }
}
