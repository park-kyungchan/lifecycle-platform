//! The repaired heads that wait for a look, named when a review starts (`specs/ap/review.md` R25).
use super::{STALE_RUNNING_SECONDS, field, objects, policy_of};
use crate::{
    gate::REQUIRED_CHECK,
    host::{Failure, System, args, error, fail, parse, require},
    policy::same_repository,
    watch::{cut, epoch},
};
use serde_json::{Value, json};

/// The bound of the one read of GitHub: past it the review starts without the lines.
const GITHUB_MS: u64 = 5_000;
/// Pull requests named one by one; the rest are counted.
const NAMED: usize = 5;

/// The lines to say before a review starts: none when no repaired head waits, one when it cannot be read.
pub(super) fn lines(s: &mut impl System, r: &Value) -> Vec<String> {
    read(s, r).unwrap_or_else(|f| {
        vec![format!(
            "ap review: repaired heads that wait for a look were not read ({})",
            f.code
        )]
    })
}
/// When the newest run of the required check on the head that was not skipped passed; None when it did not.
fn green_since(pr: &Value) -> Option<&str> {
    let runs = pr.pointer("/commits/nodes/0/commit/statusCheckRollup/contexts/nodes")?;
    let newest = (runs.as_array()?.iter())
        .filter(|c| c["name"] == REQUIRED_CHECK && c["conclusion"] != "SKIPPED")
        .max_by_key(|c| c["startedAt"].as_str())?;
    (newest["conclusion"] == "SUCCESS").then(|| newest["completedAt"].as_str())?
}
fn read(s: &mut impl System, r: &Value) -> Result<Vec<String>, Failure> {
    let policy = policy_of(s);
    let names: Vec<(&str, &str)> = (policy["repositories"].as_object().into_iter().flatten())
        .filter_map(|(k, _)| k.split_once('/'))
        .collect();
    if names.is_empty() {
        return Ok(vec![]);
    }
    let asked: String = (names.iter().enumerate())
        .map(|(i, (owner, name))| {
            format!(
                "r{i}:repository(owner:{},name:{}){{pullRequests(states:OPEN,first:100){{nodes{{number title headRefOid commits(last:1){{nodes{{commit{{statusCheckRollup{{contexts(first:100){{nodes{{...on CheckRun{{name conclusion startedAt completedAt}}}}}}}}}}}}}}}}}}}}",
                json!(owner),
                json!(name)
            )
        })
        .collect();
    let call = args(&["api", "graphql", "-f", &format!("query={{{asked}}}")]);
    let reply = crate::gate::call_gh(s, &policy, None, &call, &Value::Null, GITHUB_MS)?;
    require!(reply.success => "github_unreadable", "pull_requests");
    let answer = parse(reply, "github_unreadable")?;
    let mut green = vec![];
    for (i, (owner, name)) in names.iter().enumerate() {
        let repository = format!("{owner}/{name}");
        let open = answer["data"][format!("r{i}")]["pullRequests"]["nodes"]
            .as_array()
            .ok_or_else(|| error("github_unreadable", "pull_requests"))?;
        for pr in open {
            // The pull request whose review starts now waits no longer.
            let this = pr["number"] == r["pull_request"]
                && (r["repository"].as_str()).is_some_and(|n| same_repository(n, &repository));
            if let Some(since) = green_since(pr).filter(|_| !this) {
                green.push((since, repository.clone(), pr));
            }
        }
    }
    if green.is_empty() {
        return Ok(vec![]);
    }
    let numbers: Vec<&Value> = green.iter().map(|(_, _, pr)| &pr["number"]).collect();
    let asked = vec![json!({"in": ["pull_request", numbers]})];
    let (reviews, _) = objects(s, r, "review", asked)?;
    let now = (s.wall().duration_since(std::time::UNIX_EPOCH)).map_or(0, |d| d.as_secs());
    let age = |t: &str| now.saturating_sub(epoch(t).unwrap_or(now));
    green.retain(|(_, repository, pr)| {
        let of_pr = |o: &&Value| {
            field(o, "pull_request") == &pr["number"]
                && (field(o, "repository").as_str()).is_some_and(|n| same_repository(n, repository))
        };
        let judged = |o: &Value| {
            field(o, "status") == "closed"
                && (field(o, "verdict") == "accept" || field(o, "verdict") == "repair")
        };
        // A look is a verdict, or a review that still runs; one that broke off is none.
        let looked = |o: &Value| {
            field(o, "head") == &pr["headRefOid"]
                && (judged(o)
                    || field(o, "status") == "running"
                        && (field(o, "started_at").as_str())
                            .is_some_and(|t| age(t) < STALE_RUNNING_SECONDS))
        };
        let last = (reviews.iter().filter(of_pr).filter(|o| judged(o)))
            .max_by_key(|o| field(o, "started_at").as_str());
        last.is_some_and(|o| field(o, "verdict") == "repair")
            && !reviews.iter().filter(of_pr).any(looked)
    });
    green.sort_by_key(|(since, _, _)| *since);
    let mut said: Vec<String> = (green.iter().take(NAMED))
        .map(|(since, repository, pr)| {
            let waits = match age(since) {
                s if s >= 3_600 => format!("{}h", s / 3_600),
                s => format!("{}m", s / 60),
            };
            let title: String = (pr["title"].as_str().unwrap_or_default().chars())
                .filter(|c| !c.is_control())
                .collect();
            format!(
                "ap review: repaired, green and not looked at for {waits}: {repository}#{} {}",
                pr["number"],
                cut(&title, 100)
            )
        })
        .collect();
    if green.len() > NAMED {
        said.push(format!("ap review: and {} more", green.len() - NAMED));
    }
    Ok(said)
}
