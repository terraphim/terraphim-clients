//! Retrieval checks: every name must reach its concept in both tools.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde_json::{Value, json};

use super::Ctx;
use super::text::{safe_json, write_json};
use super::tools::Tools;

/// Each key must reach its label in terraphim-agent, and be found by terraphim-grep.
pub(super) fn verify_keys(kg: &Path, keys: &[(String, String)], root: &Path) -> Result<Vec<Value>> {
    let tools = Tools::new(&[PathBuf::from(kg)], root)?;
    let mut rows = Vec::new();
    for (key, label) in keys {
        let found = tools.thesaurus.get(key);
        let files = tools.files_with(key)?.len();
        let matched = tools
            .matched(&format!("news about {key} today"))?
            .contains(key);
        rows.push(json!({
            "key": key, "label": label, "agent": found, "grep_files": files,
            "matched_in_sentence": matched,
            "ok": found == Some(label) && files > 0 && matched,
        }));
    }
    let control =
        tools.matched("we can see that this is the end of the week and all of it was new")?;
    rows.push(json!({"key": "(unrelated control)", "matched": control, "ok": control.is_empty()}));
    Ok(rows)
}

/// Write the rows to `path` and fail when any check did.
pub(super) fn report(ctx: &Ctx<'_>, rows: &[Value], path: &Path) -> Result<()> {
    write_json(path, &rows)?;
    let bad: Vec<&Value> = rows.iter().filter(|r| r["ok"] != true).collect();
    (ctx.say)(format_args!(
        "retrieval checks {}, failed {}",
        rows.len(),
        bad.len()
    ));
    for row in &bad {
        (ctx.say)(format_args!("FAIL\t{}", safe_json(row)?));
    }
    if !bad.is_empty() {
        bail!("a key does not reach its concept");
    }
    Ok(())
}
