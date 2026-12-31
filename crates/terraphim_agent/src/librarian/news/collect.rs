//! Snapshot the news items as source units.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use terraphim_librarian::normalise;

use super::Ctx;
use super::text::{clean, read_json, validate_date, write_json};

/// The context of every news unit.
pub(super) const CONTEXT: &str = "public-news";

/// One news item. `text` is what the gate matches; `original` keeps its capitals.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Unit {
    pub context: String,
    pub text: String,
    #[serde(default)]
    pub original: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub date: String,
    #[serde(default)]
    pub tags: Vec<Value>,
}

pub(super) type Units = BTreeMap<String, Unit>;

/// `units.json`.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Snapshot {
    #[serde(default)]
    pub inputs: BTreeMap<String, Value>,
    #[serde(default)]
    pub role_drift: Vec<String>,
    pub units: Units,
}

pub(super) fn load_units(run: &Path) -> Result<Snapshot> {
    let path = run.join("units.json");
    if !path.is_file() {
        bail!("{} is missing; run collect first", path.display());
    }
    serde_json::from_value(read_json(&path)?).with_context(|| path.display().to_string())
}

pub(super) struct Inputs<'a> {
    pub digest: Option<&'a Path>,
    pub sent: Option<&'a Path>,
    pub selfimprove: Option<&'a Path>,
    pub weather: Option<&'a Path>,
    pub date: Option<&'a str>,
}

fn hex_sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn unit_id(date: &str, url: &str) -> String {
    format!(
        "n{}-{}",
        date.replace('-', ""),
        &hex_sha(url.as_bytes())[..10]
    )
}

fn make_unit(
    date: &str,
    url: &str,
    title: &str,
    body: &str,
    source: &str,
    tags: Vec<Value>,
) -> (String, Unit) {
    let original = format!("{}. {}", clean(title), clean(body));
    let unit = Unit {
        context: CONTEXT.to_string(),
        text: normalise(&original),
        original,
        title: clean(title),
        url: url.to_string(),
        source: source.to_string(),
        date: date.to_string(),
        tags,
    };
    (unit_id(date, url), unit)
}

/// A value as text: a string as it is, nothing for null, anything else as JSON.
fn as_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The first of `keys` whose value is not empty.
fn first_of(item: &Value, keys: &[&str]) -> String {
    keys.iter()
        .map(|k| as_text(&item[*k]))
        .find(|v| !v.is_empty())
        .unwrap_or_default()
}

fn required<'a>(item: &'a Value, key: &str) -> Result<&'a str> {
    item[key]
        .as_str()
        .ok_or_else(|| anyhow!("a digest item has no {key}"))
}

fn news_units(digest: &Value, date: &str, sent: Option<&str>) -> Result<Units> {
    let items = digest["items"]
        .as_array()
        .ok_or_else(|| anyhow!("the digest has no items list"))?;
    let chosen: Vec<&Value> = match sent {
        None => items
            .iter()
            .filter(|i| i["kept"].as_bool() == Some(true))
            .collect(),
        Some(sent) => {
            let mut by_url = BTreeMap::new();
            for item in items {
                by_url.insert(required(item, "url")?.trim_end_matches('/'), item);
            }
            Regex::new(r"(?m)^(https?://\S+)")?
                .find_iter(sent)
                .map(|m| {
                    by_url
                        .get(m.as_str().trim_end_matches('/'))
                        .copied()
                        .ok_or_else(|| {
                            anyhow!("sent item is not in the digest JSON: {}", m.as_str())
                        })
                })
                .collect::<Result<_>>()?
        }
    };
    chosen
        .into_iter()
        .map(|i| {
            Ok(make_unit(
                date,
                required(i, "url")?,
                required(i, "title")?,
                &as_text(&i["snippet"]),
                "news-digest",
                i["tags"].as_array().cloned().unwrap_or_default(),
            ))
        })
        .collect()
}

fn selfimprove_units(data: &Value, date: &str) -> Units {
    data["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| {
            i.get("kept")
                .is_none_or(|k| !matches!(k, Value::Null | Value::Bool(false)))
        })
        .filter_map(|i| {
            let (url, title) = (as_text(&i["url"]), as_text(&i["title"]));
            (!url.is_empty() && !title.is_empty()).then(|| {
                let body = first_of(i, &["snippet", "summary", "text"]);
                make_unit(
                    date,
                    &url,
                    &title,
                    &body,
                    "self-improvement-digest",
                    Vec::new(),
                )
            })
        })
        .collect()
}

/// Newly announced models in `announced-models.json`.
fn weather_units(data: &Value, date: &str) -> Units {
    data["reported"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            let entry = if i.is_object() {
                i.clone()
            } else {
                json!({ "model": as_text(i) })
            };
            let name = clean(&first_of(&entry, &["model", "name", "id"]));
            (!name.is_empty()).then(|| {
                let url = match first_of(&entry, &["url"]) {
                    u if u.is_empty() => format!("weather:{name}"),
                    u => u,
                };
                let title = format!("Model announced: {name}");
                make_unit(
                    date,
                    &url,
                    &title,
                    &as_text(&entry["note"]),
                    "ai-weather",
                    Vec::new(),
                )
            })
        })
        .collect()
}

/// Differences between the roles that tagged today's news and the recorded baseline.
fn role_drift(digest: &Value, baseline: &Value) -> Vec<String> {
    let by_name = |roles: &Value| -> BTreeMap<String, Value> {
        roles
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| Some((r["shortname"].as_str()?.to_string(), r.clone())))
            .collect()
    };
    let seen = by_name(&digest["summary"]["roles"]);
    if seen.is_empty() {
        return Vec::new();
    }
    let known = by_name(&baseline["roles"]);
    let mut out: Vec<String> = seen
        .keys()
        .filter(|n| !known.contains_key(*n))
        .map(|n| format!("new role: {n}"))
        .collect();
    out.extend(
        known
            .keys()
            .filter(|n| !seen.contains_key(*n))
            .map(|n| format!("role missing from digest: {n}")),
    );
    let show = |v: &Value| match v {
        Value::Null => "None".to_string(),
        other => as_text(other),
    };
    let same = |a: &Value, b: &Value| match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    };
    for (name, now) in &seen {
        let Some(before) = known.get(name) else {
            continue;
        };
        for field in ["source_sha256_12", "concepts", "terms", "weight"] {
            if !same(&now[field], &before[field]) {
                out.push(format!(
                    "role {name}: {field} changed from {} to {}",
                    show(&before[field]),
                    show(&now[field])
                ));
            }
        }
    }
    out
}

pub(super) fn collect(ctx: &Ctx<'_>, args: &Inputs<'_>) -> Result<Value> {
    let mut units = Units::new();
    let mut inputs = BTreeMap::new();
    let mut drift = Vec::new();
    let mut load = |role: &str, path: &Path| -> Result<String> {
        let data = std::fs::read(path).with_context(|| path.display().to_string())?;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        inputs.insert(
            role.to_string(),
            json!({ "file": name, "sha256": hex_sha(&data) }),
        );
        String::from_utf8(data).with_context(|| path.display().to_string())
    };
    let explicit = args.date.filter(|d| !d.is_empty());
    let mut date = explicit.map(str::to_string);
    if let Some(path) = args.digest {
        let digest: Value = serde_json::from_str(&load("digest", path)?)
            .with_context(|| path.display().to_string())?;
        let day = explicit
            .map(str::to_string)
            .or_else(|| Some(as_text(&digest["summary"]["date"])).filter(|d| !d.is_empty()))
            .ok_or_else(|| anyhow!("no date in the digest; pass --date"))?;
        validate_date(&day)?;
        let sent = args.sent.map(|p| load("sent", p)).transpose()?;
        units.extend(news_units(&digest, &day, sent.as_deref())?);
        drift = role_drift(&digest, &ctx.setting("roles.json")?);
        date = explicit
            .map(str::to_string)
            .or_else(|| units.values().next().map(|u| u.date.clone()));
    }
    let date = date.ok_or_else(|| anyhow!("pass --date when there is no news digest"))?;
    validate_date(&date)?;
    if let Some(path) = args.selfimprove {
        let data = serde_json::from_str(&load("selfimprove", path)?)
            .with_context(|| path.display().to_string())?;
        units.extend(selfimprove_units(&data, &date));
    }
    if let Some(path) = args.weather {
        let data = serde_json::from_str(&load("weather", path)?)
            .with_context(|| path.display().to_string())?;
        units.extend(weather_units(&data, &date));
    }
    if units.is_empty() {
        bail!("no news units; nothing to do");
    }
    let snapshot = Snapshot {
        inputs,
        role_drift: drift,
        units,
    };
    write_json(&ctx.run().join("units.json"), &snapshot)?;
    (ctx.say)(format_args!(
        "units {}; role changes {}",
        snapshot.units.len(),
        snapshot.role_drift.len()
    ));
    for line in &snapshot.role_drift {
        (ctx.say)(format_args!("ROLE\t{line}"));
    }
    Ok(json!({ "units": snapshot.units.len(), "role_drift": snapshot.role_drift }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://example.org/zorbtank";

    fn digest() -> Value {
        json!({"summary": {"date": "2099-01-02", "roles": []},
               "items": [{"title": "Zorbtank adds a flimgate", "url": URL, "kept": true,
                          "snippet": "It blocks."}]})
    }

    #[test]
    fn sent_digest_selects_items_and_missing_items_fail() {
        let sent = format!("1. Item\n{URL}/\n");
        let units = news_units(&digest(), "2099-01-02", Some(&sent)).unwrap();
        assert_eq!(
            units.keys().collect::<Vec<_>>(),
            [&unit_id("2099-01-02", URL)]
        );
        let absent = news_units(
            &digest(),
            "2099-01-02",
            Some("https://example.org/absent\n"),
        );
        assert!(absent.is_err());
    }

    /// The id that `news_librarian.py` gave this item.
    #[test]
    fn unit_ids_match_the_recorded_form() {
        let id = unit_id("2099-01-02", URL);
        assert!(id.starts_with("n20990102-") && id.len() == 20, "{id}");
    }

    #[test]
    fn self_improvement_and_weather_items() {
        let data = json!({"items": [{"title": "A", "url": "u1", "kept": true},
                                    {"title": "B", "url": "u2", "kept": false}]});
        let kept = selfimprove_units(&data, "2099-01-02");
        let titles: Vec<_> = kept.values().map(|u| u.title.as_str()).collect();
        assert_eq!(titles, ["A"]);
        let weather = weather_units(&json!({"reported": ["quux-9"]}), "2099-01-02");
        let texts: Vec<_> = weather.values().map(|u| u.text.as_str()).collect();
        assert_eq!(texts, ["model announced: quux-9."]);
    }

    #[test]
    fn control_characters_are_stripped_from_units() {
        let (_, unit) = make_unit("2099-01-02", "u", "A\u{202e}B", "c\u{1b}[31m", "x", vec![]);
        assert_eq!(unit.text, "ab. c[31m");
    }

    #[test]
    fn role_vocabulary_changes_are_reported() {
        let role = json!({"shortname": "r", "weight": 1, "source_sha256_12": "a", "concepts": 1, "terms": 1});
        let mut changed = role.clone();
        changed["source_sha256_12"] = json!("b");
        changed["weight"] = json!(1.0);
        let mut new = role.clone();
        new["shortname"] = json!("s");
        let digest = json!({"summary": {"roles": [changed, new]}});
        assert_eq!(
            role_drift(&digest, &json!({"roles": [role]})),
            [
                "new role: s",
                "role r: source_sha256_12 changed from a to b"
            ]
        );
    }
}
