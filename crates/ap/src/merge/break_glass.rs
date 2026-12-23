//! `ap merge break-glass` (`specs/ap/merge.md` R22): the Lead posts `lead-review` once on a head the
//! owner wants landed when the train cannot, under an owner word of the class `bypass_merge` that names
//! exactly that repository, pull request and head. It merges nothing and asks GitHub for no bypass.
use super::{
    Actor, FindingKind, FindingSeverity, Id, System, actions, digest, github, new_rid,
    nonempty_text, open_finding_as, review, store, store_refusal, valid_repo,
    verify_policy_repository,
};
use crate::host::{Failure, error, fail, require, text};
use crate::store::work::values::ActClass;
use serde_json::{Value, json};

const MEMBERS: [&str; 6] = [
    "repository",
    "pull_request",
    "head",
    "owner_word",
    "agent",
    "session",
];
/// The status description is `break-glass <word>` in at most 140 bytes.
const WORD_KEY_MAX: usize = review::WORD_KEY_MAX;
const DETECTOR: &str = "break_glass";

fn hex40(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

/// The refusals of R22, in order, then the three effects in order.
pub(super) fn execute(
    s: &mut impl System,
    store: Option<&str>,
    r: &Value,
) -> Result<(Value, u8), Failure> {
    let obj = r
        .as_object()
        .ok_or_else(|| error("invalid_input", "stdin"))?;
    if let Some(k) = obj.keys().find(|k| !MEMBERS.contains(&k.as_str())) {
        return Err(error("invalid_input", k));
    }
    let repository = nonempty_text(r, "repository", 200)?;
    require!(valid_repo(&repository) => "invalid_input", "repository");
    let pull_request = r["pull_request"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(|| error("invalid_input", "pull_request"))?;
    let head = text(r, "head")?;
    require!(hex40(head) => "invalid_input", "head");
    let word = nonempty_text(r, "owner_word", WORD_KEY_MAX)?;
    require!(!word.contains(char::is_whitespace) => "invalid_input", "owner_word");
    let agent = nonempty_text(r, "agent", 200)?;
    let session = nonempty_text(r, "session", 200)?;
    verify_policy_repository(s, &repository)?;

    // The word: granted, for this act, for exactly this target, verified, within 24 hours.
    let refuse = |code: &'static str, field: &str, detail: Value| Err(fail(code, field, detail));
    let target = format!("{repository}#{pull_request}@{head}");
    review::check_owner_word(s, store, &word, |t| t == target)?;

    // The pull request: open and at this head.
    let pr = github::read_pr(s, &repository, pull_request)?;
    if pr.state != "OPEN" {
        return refuse("closed", "pull_request", json!({"state": pr.state}));
    }
    if pr.head_oid != head {
        return refuse("head_differs", "head", json!({"head": pr.head_oid}));
    }
    // It replaces lead-review only, never the check.
    github::require_head_check(s, &repository, pull_request, head)?;

    // 1: the word is used (the Lead's role); 2: the status through the Lead's App; 3: the debt.
    let actor = Actor {
        agent: &agent,
        session: &session,
        role: "lead",
    };
    let use_word = actions::UseOwnerWord {
        owner_word: Id::new(&word),
        act_class: ActClass::BypassMerge,
        target: target.clone(),
    };
    let rid = new_rid(s, "mbgw");
    store::apply_action(s, store, &actor.call(rid), &use_word).map_err(store_refusal)?;

    let status = json!({"repository": repository, "head": head});
    if let Err(f) = review::post(s, &status, "success", &format!("break-glass {word}")) {
        return Err(fail(
            "post_failed",
            "lead_review",
            json!({
                "error": f.detail,
                "word_used": true,
                "next": "the word is used; a new owner word is needed",
            }),
        ));
    }

    let key = format!(
        "break-glass-{}",
        &digest(format!("{target}:{word}").as_bytes())[..16]
    );
    let summary = format!(
        "break-glass {word}: lead-review posted on {target} without the train; \
         the cross-family review of this head is owed after the merge"
    );
    let evidence = format!(
        "repository {repository}, pull request {pull_request}, head {head}, owner word {word}; \
         close it when a closed accepting review of this head exists; the landed commit has no landing \
         record with a passed check, so when no run checks it, start one: \
         gh workflow run rust.yml --ref main"
    );
    open_finding_as(
        s,
        store,
        &actor,
        &key,
        (FindingKind::Incident, FindingSeverity::Act),
        DETECTOR,
        &summary,
        Some(&evidence),
    )
    .map_err(|f| {
        fail(
            "finding_failed",
            "finding",
            json!({"error": f.code, "posted": true, "word_used": true, "finding": key}),
        )
    })?;
    Ok((json!({"posted": true, "finding": key}), 0))
}
