//! One shared learning with values that YAML readers disagree on: YAML 1.1
//! words, octal- and hex-looking text, `~` and `null`, a multi-line field
//! with a tab, colons, hashes, quotes and non-ASCII text. The same builder
//! recorded `tests/fixtures/learning-written-by-serde_yaml-0.9.34.md`; see
//! the README there.

use chrono::{DateTime, Utc};
use terraphim_memory::shared_learning::types::{
    LearningSource, QualityMetrics, SharedLearning, SuggestionStatus, TrustLevel,
};

fn at(rfc3339: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(rfc3339)
        .expect("fixed timestamp")
        .with_timezone(&Utc)
}

pub fn learning() -> SharedLearning {
    let mut learning = SharedLearning::new(
        "yes: keep 0755 as text # not a comment".to_string(),
        "Use `cargo build --locked`.\n\nIf it fails with 'no: matching package', run `cargo update -p <crate>`; on: off.".to_string(),
        LearningSource::BashHook,
        "yaml-fixture-agent".to_string(),
    );
    learning.id = "learning-yaml-fixture-0001".to_string();
    learning.trust_level = TrustLevel::L2;
    learning.suggestion_status = SuggestionStatus::Approved;
    learning.applicable_agents = vec!["security-audit".to_string(), "code-review".to_string()];
    learning.keywords = [
        "yes",
        "no",
        "on",
        "off",
        "y",
        "n",
        "true",
        "~",
        "null",
        "0755",
        "0o17",
        "0x1A",
        "1e3",
        ".inf",
        "1_000",
        "12:30",
        "2026-12-12",
        "@at",
        "!tag",
        "- item",
        "café 日本",
        "",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    learning.verify_pattern = Some("^cargo (build|test) --locked$".to_string());
    learning.original_command = Some("cargo build --release && echo 'done: ok'".to_string());
    learning.error_context = Some(
        "error[E0432]: unresolved import `pin_utils`\n  --> src/main.rs:1:5\n\ttab-indented line\n# hash at line start"
            .to_string(),
    );
    learning.correction = Some("use std::pin::pin! instead of \"pin-utils\"".to_string());
    learning.wiki_page_name = Some("Learning-0755".to_string());
    learning.created_at = at("2026-12-01T09:30:00Z");
    learning.updated_at = at("2026-12-02T10:45:30.125Z");
    learning.promoted_at = Some(at("2026-12-03T11:00:00Z"));
    learning.quality = QualityMetrics {
        applied_count: 4,
        effective_count: 3,
        agent_count: 2,
        agent_names: vec!["alpha".to_string(), "beta".to_string()],
        last_applied_at: Some(at("2026-12-04T12:15:00Z")),
        success_rate: Some(0.75),
    };
    learning
}
