//! Read-only Gitea decision review. Only a human web session can submit a response.
use super::{CommandOutputConfig, print_json_output, robot};
use anyhow::{Context, Result, ensure};
use clap::{Subcommand, ValueEnum};
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, time::Duration};

#[derive(Debug, Subcommand)]
pub(crate) enum Action {
    /// List pending requests addressed to the authenticated account
    List,
    /// Inspect the exact proposal and its current state
    Show { id: u64 },
    /// Revalidate a reviewed proposal and prepare the command for the human Gitea web session
    Prepare {
        id: u64,
        #[arg(long)]
        sha256: String,
        /// Expiry and proposal link displayed by show
        #[arg(long)]
        expires: i64,
        #[arg(long)]
        source_url: String,
        #[arg(value_enum)]
        choice: Choice,
    },
}
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum Choice {
    Approve,
    Decline,
}

#[derive(Serialize, Deserialize)]
struct Decision {
    id: u64,
    issue: u64,
    proposer: String,
    approver: String,
    proposal_comment_id: u64,
    proposal_sha256: String,
    state: String,
    requested_unix: i64,
    expires_unix: i64,
}
#[derive(Deserialize)]
struct Listing {
    decisions: Vec<Decision>,
}
#[derive(Deserialize)]
struct Comment {
    id: u64,
    body: String,
    html_url: String,
}
#[derive(Serialize)]
struct Detail {
    #[serde(flatten)]
    decision: Decision,
    proposal: String,
    display_proposal: String,
    source_url: String,
    revision_matches: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    human_command: Option<String>,
}

#[derive(Serialize)]
struct Summary {
    #[serde(flatten)]
    decision: Decision,
    requested_action: String,
    source_url: String,
}

#[derive(Serialize)]
struct Page {
    decisions: Vec<Summary>,
    possibly_truncated: bool,
}

struct Forge {
    http: Client,
    base: Url,
    token: String,
}

impl Forge {
    fn configured() -> Result<Self> {
        let env_url = std::env::var("GITEA_URL").ok().filter(|s| !s.is_empty());
        let env_token = std::env::var("GITEA_TOKEN").ok().filter(|s| !s.is_empty());
        let mut file = HashMap::new();
        if (env_url.is_none() || env_token.is_none())
            && let Some(home) = dirs::home_dir()
        {
            let path = home.join(".config/terraphim/gitea.env");
            if path.is_file() {
                for item in dotenvy::from_path_iter(path).context("read Gitea profile")? {
                    let (k, v) = item.map_err(|_| anyhow::anyhow!("invalid Gitea profile"))?;
                    file.insert(k, v);
                }
            }
        }
        let saved_url = file
            .get("GITEA_URL")
            .map(String::as_str)
            .unwrap_or("https://git.terraphim.cloud");
        let base = normalise_base(env_url.as_deref().unwrap_or(saved_url))?;
        let token = match env_token {
            Some(t) => t,
            None => {
                ensure!(
                    base == normalise_base(saved_url)?,
                    "Set GITEA_TOKEN for this GITEA_URL"
                );
                file.remove("GITEA_TOKEN")
                    .filter(|s| !s.is_empty())
                    .context("Set GITEA_TOKEN or configure ~/.config/terraphim/gitea.env")?
            }
        };
        let http = terraphim_types::http_client::client_builder()
            .timeout(Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self { http, base, token })
    }

    async fn read<T: DeserializeOwned>(&self, endpoint: &str) -> Result<T> {
        let url = self.base.join(endpoint)?;
        let response = self
            .http
            .get(url)
            .header("Authorization", format!("token {}", self.token))
            .send()
            .await?;
        ensure!(
            response.status().is_success(),
            "Gitea returned HTTP {}",
            response.status()
        );
        Ok(response.json::<T>().await?)
    }
}

fn normalise_base(value: &str) -> Result<Url> {
    let url = Url::parse(&format!("{}/", value.trim_end_matches('/')))?;
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "Invalid Gitea URL"
    );
    let local = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
    ensure!(
        url.scheme() == "https" || (local && url.scheme() == "http"),
        "Use HTTPS for a remote Gitea instance"
    );
    Ok(url)
}

fn valid_repo(s: &str) -> bool {
    let valid = |n: &str| {
        !n.is_empty()
            && n != "."
            && n != ".."
            && n.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    s.split_once('/').is_some_and(|(a, b)| valid(a) && valid(b))
}

fn valid_hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn source_url(base: &Url, repo: &str, id: u64, html: &str) -> Result<Url> {
    let url = Url::parse(html)?;
    let segments: Vec<_> = url
        .path()
        .strip_prefix(base.path())
        .unwrap_or("")
        .split('/')
        .collect();
    let (owner, name) = repo.split_once('/').context("Invalid repository")?;
    ensure!(
        url.origin() == base.origin()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment() == Some(&format!("issuecomment-{id}"))
            && matches!(segments.as_slice(), [o, r, kind, num]
                if o.eq_ignore_ascii_case(owner) && r.eq_ignore_ascii_case(name)
                    && matches!(*kind, "issues" | "pulls") && num.parse::<u64>().is_ok_and(|n| n > 0)),
        "Unexpected proposal URL from Gitea"
    );
    Ok(url)
}

fn print<T: Serialize>(value: &T, output: CommandOutputConfig) -> Result<()> {
    print_json_output(
        &robot::RobotResponse::success(value, robot::ResponseMeta::new("decisions")),
        output.mode,
    )
}

// Keep line breaks. Represent controls and literal backslashes unambiguously in
// human-facing output, so the displayed proposal preserves the approved bytes.
fn terminal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' | '\'' | '"' => out.push(c),
            _ => out.extend(c.escape_debug()),
        }
    }
    out
}

async fn inspect(forge: &Forge, repo: &str, decision: Decision) -> Result<Detail> {
    let comment: Comment = forge
        .read(&format!(
            "api/v1/repos/{repo}/issues/comments/{}",
            decision.proposal_comment_id
        ))
        .await?;
    ensure!(
        comment.id == decision.proposal_comment_id,
        "Gitea returned another proposal"
    );
    let source_url = source_url(&forge.base, repo, comment.id, &comment.html_url)?;
    let revision_matches =
        format!("{:x}", Sha256::digest(comment.body.as_bytes())) == decision.proposal_sha256;
    Ok(Detail {
        decision,
        display_proposal: terminal(&comment.body),
        proposal: comment.body,
        source_url: source_url.to_string(),
        revision_matches,
        human_command: None,
    })
}

pub(crate) async fn run(
    repo: &str,
    issue_id: Option<u64>,
    action: &Action,
    output: CommandOutputConfig,
) -> Result<()> {
    ensure!(
        valid_repo(repo),
        "Expected a Gitea repository in owner/repository form"
    );
    let forge = Forge::configured()?;
    let state = if matches!(action, Action::List) {
        "&state=requested"
    } else {
        ""
    };
    let issue = issue_id
        .map(|id| format!("&issue={id}"))
        .unwrap_or_default();
    let mut rows: Listing = forge
        .read(&format!(
            "api/v1/robot/decisions/{repo}?role=approver{state}{issue}"
        ))
        .await?;
    let now = chrono::Utc::now().timestamp();
    if matches!(action, Action::List) {
        // The fork returns up to 100 rows, with no continuation cursor.
        let possibly_truncated = rows.decisions.len() >= 100;
        rows.decisions
            .retain(|d| d.state == "requested" && (d.expires_unix == 0 || d.expires_unix > now));
        rows.decisions.sort_by(|a, b| {
            (&a.proposer, a.requested_unix, a.id).cmp(&(&b.proposer, b.requested_unix, b.id))
        });
        // Bound simultaneous reads while retaining agent and waiting-time order.
        let summaries: Vec<Summary> = stream::iter(rows.decisions)
            .map(|d| inspect(&forge, repo, d))
            .buffered(6)
            .map_ok(|detail| Summary {
                requested_action: if detail.revision_matches {
                    detail
                        .display_proposal
                        .trim()
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(160)
                        .collect()
                } else {
                    "Proposal edited · review required".into()
                },
                source_url: detail.source_url,
                decision: detail.decision,
            })
            .try_collect()
            .await?;
        if output.is_machine_readable() {
            return print(
                &Page {
                    decisions: summaries,
                    possibly_truncated,
                },
                output,
            );
        }
        if possibly_truncated {
            println!(
                "Gitea returned its maximum of 100 requests. Older requests may be absent. Use --issue-id to narrow the list."
            );
        }
        if summaries.is_empty() {
            println!("No pending decisions in {repo}.");
        }
        for row in summaries {
            let d = row.decision;
            println!(
                "{} · #{} · waiting {} min · {} · issue ID {} · {}",
                terminal(&d.proposer),
                d.id,
                (now - d.requested_unix).max(0) / 60,
                repo,
                d.issue,
                row.requested_action
            );
        }
        return Ok(());
    }
    let id = match action {
        Action::Show { id } | Action::Prepare { id, .. } => *id,
        Action::List => unreachable!(),
    };
    let decision = rows
        .decisions
        .into_iter()
        .find(|d| d.id == id)
        .context("Decision is unavailable on this forge page. Use --issue-id from the approver list to scope the lookup.")?;
    ensure!(
        valid_hash(&decision.proposal_sha256),
        "Gitea returned an invalid proposal digest"
    );
    let mut detail = inspect(&forge, repo, decision).await?;
    if let Action::Prepare {
        sha256,
        expires,
        source_url,
        choice,
        ..
    } = action
    {
        let d = &detail.decision;
        ensure!(
            sha256 == &d.proposal_sha256
                && detail.revision_matches
                && *expires == d.expires_unix
                && *source_url == detail.source_url,
            "Proposal changed. Review a new request."
        );
        ensure!(
            d.state == "requested",
            "Decision already {}.",
            terminal(&d.state)
        );
        ensure!(
            d.expires_unix == 0 || d.expires_unix > chrono::Utc::now().timestamp(),
            "Decision expired."
        );
        detail.human_command = Some(match choice {
            Choice::Approve => format!("/approve {id} {}", &sha256[..8]),
            Choice::Decline => format!("/deny {id} declined"),
        });
    }
    if output.is_machine_readable() {
        return print(&detail, output);
    }
    println!(
        "Decision #{} · {} → {} · {}\n{}\n{}\nSHA-256 {} · expires {}",
        id,
        terminal(&detail.decision.proposer),
        terminal(&detail.decision.approver),
        terminal(&detail.decision.state),
        detail.display_proposal,
        detail.source_url,
        detail.decision.proposal_sha256,
        detail.decision.expires_unix
    );
    if !detail.revision_matches {
        println!("The proposal was edited. This request cannot be answered.");
    }
    if let Some(command) = detail.human_command {
        println!(
            "Submit in Gitea as {}:\n{}",
            terminal(&detail.decision.approver),
            command
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_preserves_hidden_proposal_bytes_as_visible_escapes() {
        assert_eq!(
            terminal("a\tb\0c\r\n\\t\u{202e}x"),
            "a\\tb\\0c\\r\n\\\\t\\u{202e}x"
        );
        assert_eq!(terminal("‘café’ \"task\""), "‘café’ \"task\"");
    }

    #[test]
    fn repository_must_identify_one_forge_repository() {
        for repo in ["atlas/review.projects", "terraphim/agent-decisions"] {
            assert!(valid_repo(repo));
        }
        for repo in ["owner", "../review", "owner/..", "a/b/c", "a/b?role=all"] {
            assert!(!valid_repo(repo));
        }
    }

    #[test]
    fn proposal_link_names_the_same_origin_repository_and_comment() {
        let base = normalise_base("https://example.org/forge").unwrap();
        let link = "https://example.org/forge/team/repo/issues/4#issuecomment-9";
        assert!(source_url(&base, "team/repo", 9, link).is_ok());
        assert!(source_url(&base, "Team/REPO", 9, link).is_ok());
        assert!(source_url(&base, "team/repo", 8, link).is_err());
        for changed in [
            link.replace("example.org", "external.org"),
            link.replace("issues/4", "issues/4/anything"),
            link.replace("team/repo", "team/another"),
            link.replace("issues", "settings"),
        ] {
            assert!(source_url(&base, "team/repo", 9, &changed).is_err());
        }
    }

    #[test]
    fn non_local_forge_requires_tls_and_a_clean_origin() {
        assert!(normalise_base("http://example.org").is_err());
        assert!(normalise_base("https://user@example.org").is_err());
        assert!(normalise_base("http://127.0.0.1:3000").is_ok());
        assert!(normalise_base("https://example.org?access_token=secret").is_err());
    }
}
