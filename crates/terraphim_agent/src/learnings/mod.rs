//! Learning Capture System for Terraphim AI
//!
//! Capture, query, correction and storage live in the `terraphim_memory`
//! library (terraphim-clients#571) and are re-exported here unchanged, so
//! `terraphim_agent::learnings::*` paths keep working. This module keeps the
//! CLI-only parts: agent hooks, hook installation, the command guard,
//! procedures and procedure replay (which executes commands).
//!
//! # Usage
//!
//! ```rust,ignore
//! use terraphim_agent::learnings::{capture_failed_command, LearningCaptureConfig};
//!
//! let config = LearningCaptureConfig::default();
//! let path = capture_failed_command("git push -f", "remote: rejected", 1, &config)?;
//! println!("Captured learning: {:?}", path);
//! ```

pub mod guard;
mod hook;
mod install;
pub mod procedure;
mod replay;

#[cfg(feature = "shared-learning")]
pub use terraphim_memory::learnings::suggest;
pub(crate) use terraphim_memory::learnings::{capture, redaction};
pub use terraphim_memory::learnings::{compile, export_kg};

// Guard API — newly added, will be wired into the binary in a future iteration.
#[allow(unused_imports)]
pub use guard::{ExecutionTier, GuardDecision, evaluate_command, evaluate_command_with_learning};
pub use procedure::ProcedureStore;
pub use replay::{StepOutcome, replay_procedure};

pub use terraphim_memory::learnings::{
    CapturedLearning, CorrectionEvent, CorrectionType, CorrectionTypeFilter, ImportanceScore,
    LearningCaptureConfig, LearningContext, LearningEntry, LearningError, LearningSource,
    annotate_with_entities, annotate_with_thesaurus, build_kg_thesaurus_with_hash,
    capture_correction, capture_failed_command, compile_corrections_to_thesaurus, correct_learning,
    export_corrections_as_kg, find_kg_dir, list_all_entries, list_learnings, merge_thesauruses,
    query_all_entries, query_all_entries_semantic, redact_secrets, write_thesaurus_json,
};

// Hook types for AI agent integration
pub use hook::{
    AgentFormat, HookInput, LearnHookType, ToolInput, ToolResult, process_hook_input_with_type,
};

// Install types for AI agent hook installation
pub use install::{AgentType, install_hook, pi_install_guidance};
