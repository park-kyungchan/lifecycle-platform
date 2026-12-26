//! One stage: one headless Claude Code (or Antigravity CLI) session in a transient systemd
//! scope under `agents.slice`, ended at its time bound, its exit or (a reviewer only)
//! its first `result` event, after which the whole scope is stopped. One record `<out>.run.json` per run; no
//! other ledger, no store write.
use crate::host::{
    Failure, LIMIT, System, args, digest, error, fail, new_session_id, require, text,
};
use crate::store;
use serde_json::{Value, json};
mod egress;
pub(crate) mod pc;
use std::{
    ffi::OsString,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::FileExt,
    path::{Component, Path, PathBuf},
    process::{Child, ExitCode},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const SLICE: &str = "agents.slice";
/// The default time bound of each role, in seconds.
pub(crate) const ROLES: [(&str, u64); 3] = [
    ("implementer", 5_400),
    ("fixer", 3_600),
    ("reviewer", 3_300),
];
/// A stage that ends at its first `result` and starts over on a next account without the
/// continuation: a reviewer (R15, R20, R21, R23).
fn first_result(role: &str) -> bool {
    role == "reviewer"
}
/// The permission mode of every Claude stage: `ap run` sets it, a request has no say (R2). Not
/// `bypassPermissions`, which the CLI refuses to run as root.
const CLAUDE_MODE: &str = "auto";
/// The fixed short list of variables taken from this process; nothing else is inherited.
pub(crate) const KEEP: [&str; 10] = [
    "PATH", "HOME", "USER", "LOGNAME", "SHELL", "LANG", "LC_ALL", "TERM", "TMPDIR", "TZ",
];
const MEMBERS: [&str; 19] = [
    "role",
    "runtime",
    "account",
    "next_accounts",
    "model",
    "effort",
    "cwd",
    "prompt",
    "out",
    "timeout_seconds",
    "expect",
    "resume",
    "env",
    "intent",
    "store",
    "limits",
    "host",
    "place_wait_seconds",
    "instruction_files",
];
/// The longest prompt that is one argument of a program, in bytes: Linux takes 131072 with the NUL.
const ARGUMENT_MAX: usize = 131_071;
/// The hint of the refusal `limits_required`: one line that shows both forms of `limits`.
const LIMITS_HINT: &str = r#"add limits: on this server {"scratch": <new directory>, "write": [<cwd>]} for an author (implementer, fixer), {"scratch": <new directory>} for a reviewer or host pc"#;
/// The program that holds a stage with `limits` to its home and its scratch directory
/// (`specs/ap/run-limits.md`).
pub(crate) const BWRAP: &str = "/usr/bin/bwrap";
/// The levels an `agy` slug ends with: the `effort` of its stage.
const LEVELS: [&str; 4] = ["low", "medium", "high", "xhigh"];
/// The unit's own bound runs this long past the request's: `ap run` stops the unit first, and the
/// bound still ends it when `ap run` is gone.
const GRACE: u64 = 10;
pub(crate) const MAX_TIMEOUT: u64 = 86_400;
/// The Bash tool's default and maximum time limit, in milliseconds: a check of 40 minutes runs in
/// the foreground of one call.
const BASH_MS: &str = "2700000";
/// Only the account's settings load: a worktree's `.claude/settings*.json`, which an earlier
/// stage may have written, cannot steer this one (shown live: its `env` reached the shell).
const SOURCES: &str = "user";
/// What a launch after a launch that worked and was cut reads before the prompt: one line, one
/// empty line.
const CONTINUATION: &str = "A session of this stage on another account was cut by a usage limit after it had begun to work. This directory may hold its work, committed or not. First read the state it left: in a Git worktree `git status`, `git log --oneline origin/main..HEAD` and `git diff HEAD`. Keep what serves the task, do not start over, and go on until the task below is done.\n\n";
/// What a launch that follows a cut launch of a resumed call reads before the prompt: one line, one
/// empty line. `{P}` and `{A}` are the resumed record's prompt and answer paths; the last three
/// sentences are for an implementer or a fixer only.
const MOVED: &str = "This stage was to resume an earlier session, and a usage limit cut that session on its account. You are a new session and hold nothing of what it read or wrote: before anything else read completely the prompt it was given, the file {P}, and the answer it gave, the file {A}. The task below was written for that session: where it speaks of what you did, wrote or were told, it means that session, its answer and its prompt.";
const MOVED_WORK: &str = " This directory holds its work, committed or not. Read the state it left: in a Git worktree `git status`, `git log --oneline origin/main..HEAD` and `git diff HEAD`. Keep what serves the task, do not start over, and go on until the task below is done.";
/// What the session of a Claude stage reads when it is asked again (R20): its answer's first line
/// did not meet `expect.first_line`. One sentence, one newline; no prompt file follows.
const ASK: &str = "Your last answer did not begin with the line your task asks it to begin with: give the whole answer again with that line as its first line and nothing before it, and post, push, send or change nothing a second time.\n";
/// What an `agy` session reads when automatically resumed once after a mid-turn `NOT_FOUND` (404)
/// or an expired oauth2 token (`specs/ap/run.md` R70, R73).
const AGY_NOT_FOUND_PROMPT: &str =
    "Continue the task from where you stopped; your edits are in the worktree";
/// The exit of a run whose stage may have run but whose answer or record could not be written.
const WRITE_FAILED: u8 = 5;
/// The states `systemctl is-active` answers while something of a unit may live.
const ALIVE: [&str; 5] = [
    "active",
    "activating",
    "deactivating",
    "reloading",
    "refreshing",
];

/// The layer at which an `ap run` failure happened (`specs/ap/run.md` R93).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CauseLevel {
    /// Refusals exit 2 without writing a record (`specs/ap/run.md` R7); kept in the closed enum.
    #[allow(
        dead_code,
        reason = "refusals exit 2 without a record (R7); kept in the closed CauseLevel enum (R93)"
    )]
    Admission,
    Place,
    Stage,
    Launch,
    Model,
    Patch,
    Ours,
}
impl CauseLevel {
    const fn word(self) -> &'static str {
        match self {
            Self::Admission => "admission",
            Self::Place => "place",
            Self::Stage => "stage",
            Self::Launch => "launch",
            Self::Model => "model",
            Self::Patch => "patch",
            Self::Ours => "ours",
        }
    }
}

/// The closed vocabulary of innermost causes recorded in `"cause": {"code", "at"}` (`specs/ap/run.md` R93).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum CauseCode {
    // place
    NoPcInPolicy,
    PcHeld,
    PcHoldUnread,
    PcUnreachable,
    PcNotReady,
    PcSignedOut,
    PcMemoryLow,
    PcBusy,
    PcPatchOwed,
    PcLost,
    // stage
    StageNonceFailed,
    StageDirFailed,
    OriginNotGithub,
    NotAWorktree,
    WorktreeFailed,
    PayloadStageFailed,
    PayloadBundleFailed,
    PayloadGitFailed,
    PayloadTarFailed,
    PayloadFailed,
    PayloadExtraFailed,
    PayloadReadOnlyFailed,
    PayloadExtraTarFailed,
    PayloadFrameFailed,
    PayloadPromptFailed,
    PayloadIoFailed,
    PromptIoFailed,
    // launch
    SessionIdFailed,
    StreamFileFailed,
    ErrFileFailed,
    RecordWriteFailed,
    HomeCreateFailed,
    ScratchFailed,
    DoorFailed,
    EgressFailed,
    ApiKeyRefused,
    ClaudeHomeFailed,
    ClaudeHomeUnsafe,
    ClaudeSignInUnfit,
    ClaudeSignInWriteFailed,
    AgyHomeFailed,
    AgyTokenUnreadable,
    AgyTokenInvalid,
    AgyTokenWriteFailed,
    AgyRenewalFailed,
    CodexHomeFailed,
    CodexAuthMountFailed,
    CodexConfigReadFailed,
    CodexConfigWriteFailed,
    CodexAuthUnreadable,
    CodexAuthInvalid,
    CodexAuthWriteFailed,
    ClaudeHomeMissing,
    DebtWriteFailed,
    SpawnFailed,
    ConnectionLost,
    StopUnconfirmed,
    SignInRevoked,
    AnswerWriteFailed,
    // model
    Timeout,
    Deadline,
    TokenCeiling,
    RateLimitCut,
    NoResultEvent,
    NoTurn,
    ErrorResult,
    EmptyAnswer,
    FirstLineMismatch,
    NoToolCall,
    // patch
    PcPatchUnsafe,
    PcPatchRefused,
    PcPatchTooLarge,
    PcPatchKeptOnPc,
    PcPatchLost,
    PcPatchWaiting,
    FrontEndNotYours,
    FrontEndUnread,
    // ours
    DriverGone,
}
impl CauseCode {
    const fn word(self) -> &'static str {
        match self {
            Self::NoPcInPolicy => "no_pc_in_policy",
            Self::PcHeld => "pc_held",
            Self::PcHoldUnread => "pc_hold_unread",
            Self::PcUnreachable => "pc_unreachable",
            Self::PcNotReady => "pc_not_ready",
            Self::PcSignedOut => "pc_signed_out",
            Self::PcMemoryLow => "pc_memory_low",
            Self::PcBusy => "pc_busy",
            Self::PcPatchOwed => "pc_patch_owed",
            Self::PcLost => "pc_lost",
            Self::StageNonceFailed => "stage_nonce_failed",
            Self::StageDirFailed => "stage_dir_failed",
            Self::OriginNotGithub => "origin_not_github",
            Self::NotAWorktree => "not_a_worktree",
            Self::WorktreeFailed => "worktree_failed",
            Self::PayloadStageFailed => "payload_stage_failed",
            Self::PayloadBundleFailed => "payload_bundle_failed",
            Self::PayloadGitFailed => "payload_git_failed",
            Self::PayloadTarFailed => "payload_tar_failed",
            Self::PayloadFailed => "payload_failed",
            Self::PayloadExtraFailed => "payload_extra_failed",
            Self::PayloadReadOnlyFailed => "payload_read_only_failed",
            Self::PayloadExtraTarFailed => "payload_extra_tar_failed",
            Self::PayloadFrameFailed => "payload_frame_failed",
            Self::PayloadPromptFailed => "payload_prompt_failed",
            Self::PayloadIoFailed => "payload_io_failed",
            Self::PromptIoFailed => "prompt_io_failed",
            Self::SessionIdFailed => "session_id_failed",
            Self::StreamFileFailed => "stream_file_failed",
            Self::ErrFileFailed => "err_file_failed",
            Self::RecordWriteFailed => "record_write_failed",
            Self::HomeCreateFailed => "home_create_failed",
            Self::ScratchFailed => "scratch_failed",
            Self::DoorFailed => "door_failed",
            Self::EgressFailed => "egress_failed",
            Self::ApiKeyRefused => "api_key_refused",
            Self::ClaudeHomeFailed => "claude_home_failed",
            Self::ClaudeHomeUnsafe => "claude_home_unsafe",
            Self::ClaudeSignInUnfit => "claude_sign_in_unfit",
            Self::ClaudeSignInWriteFailed => "claude_sign_in_write_failed",
            Self::AgyHomeFailed => "agy_home_failed",
            Self::AgyTokenUnreadable => "agy_token_unreadable",
            Self::AgyTokenInvalid => "agy_token_invalid",
            Self::AgyTokenWriteFailed => "agy_token_write_failed",
            Self::AgyRenewalFailed => "agy_renewal_failed",
            Self::CodexHomeFailed => "codex_home_failed",
            Self::CodexAuthMountFailed => "codex_auth_mount_failed",
            Self::CodexConfigReadFailed => "codex_config_read_failed",
            Self::CodexConfigWriteFailed => "codex_config_write_failed",
            Self::CodexAuthUnreadable => "codex_auth_unreadable",
            Self::CodexAuthInvalid => "codex_auth_invalid",
            Self::CodexAuthWriteFailed => "codex_auth_write_failed",
            Self::ClaudeHomeMissing => "claude_home_missing",
            Self::DebtWriteFailed => "debt_write_failed",
            Self::SpawnFailed => "spawn_failed",
            Self::ConnectionLost => "connection_lost",
            Self::StopUnconfirmed => "stop_unconfirmed",
            Self::SignInRevoked => "sign_in_revoked",
            Self::AnswerWriteFailed => "answer_write_failed",
            Self::Timeout => "timeout",
            Self::Deadline => "deadline",
            Self::TokenCeiling => "token_ceiling",
            Self::RateLimitCut => "rate_limit_cut",
            Self::NoResultEvent => "no_result_event",
            Self::NoTurn => "no_turn",
            Self::ErrorResult => "error_result",
            Self::EmptyAnswer => "empty_answer",
            Self::FirstLineMismatch => "first_line_mismatch",
            Self::NoToolCall => "no_tool_call",
            Self::PcPatchUnsafe => "pc_patch_unsafe",
            Self::PcPatchRefused => "pc_patch_refused",
            Self::PcPatchTooLarge => "pc_patch_too_large",
            Self::PcPatchKeptOnPc => "pc_patch_kept_on_pc",
            Self::PcPatchLost => "pc_patch_lost",
            Self::PcPatchWaiting => "pc_patch_waiting",
            Self::FrontEndNotYours => "front_end_not_yours",
            Self::FrontEndUnread => "front_end_unread",
            Self::DriverGone => "driver_gone",
        }
    }
    const fn level(self) -> CauseLevel {
        match self {
            Self::NoPcInPolicy
            | Self::PcHeld
            | Self::PcHoldUnread
            | Self::PcUnreachable
            | Self::PcNotReady
            | Self::PcSignedOut
            | Self::PcMemoryLow
            | Self::PcBusy
            | Self::PcPatchOwed
            | Self::PcLost => CauseLevel::Place,
            Self::StageNonceFailed
            | Self::StageDirFailed
            | Self::OriginNotGithub
            | Self::NotAWorktree
            | Self::WorktreeFailed
            | Self::PayloadStageFailed
            | Self::PayloadBundleFailed
            | Self::PayloadGitFailed
            | Self::PayloadTarFailed
            | Self::PayloadFailed
            | Self::PayloadExtraFailed
            | Self::PayloadReadOnlyFailed
            | Self::PayloadExtraTarFailed
            | Self::PayloadFrameFailed
            | Self::PayloadPromptFailed
            | Self::PayloadIoFailed
            | Self::PromptIoFailed => CauseLevel::Stage,
            Self::SessionIdFailed
            | Self::StreamFileFailed
            | Self::ErrFileFailed
            | Self::RecordWriteFailed
            | Self::HomeCreateFailed
            | Self::ScratchFailed
            | Self::DoorFailed
            | Self::EgressFailed
            | Self::ApiKeyRefused
            | Self::ClaudeHomeFailed
            | Self::ClaudeHomeUnsafe
            | Self::ClaudeSignInUnfit
            | Self::ClaudeSignInWriteFailed
            | Self::AgyHomeFailed
            | Self::AgyTokenUnreadable
            | Self::AgyTokenInvalid
            | Self::AgyTokenWriteFailed
            | Self::AgyRenewalFailed
            | Self::CodexHomeFailed
            | Self::CodexAuthMountFailed
            | Self::CodexConfigReadFailed
            | Self::CodexConfigWriteFailed
            | Self::CodexAuthUnreadable
            | Self::CodexAuthInvalid
            | Self::CodexAuthWriteFailed
            | Self::ClaudeHomeMissing
            | Self::DebtWriteFailed
            | Self::SpawnFailed
            | Self::ConnectionLost
            | Self::StopUnconfirmed
            | Self::SignInRevoked
            | Self::AnswerWriteFailed => CauseLevel::Launch,
            Self::Timeout
            | Self::Deadline
            | Self::TokenCeiling
            | Self::RateLimitCut
            | Self::NoResultEvent
            | Self::NoTurn
            | Self::ErrorResult
            | Self::EmptyAnswer
            | Self::FirstLineMismatch
            | Self::NoToolCall => CauseLevel::Model,
            Self::PcPatchUnsafe
            | Self::PcPatchRefused
            | Self::PcPatchTooLarge
            | Self::PcPatchKeptOnPc
            | Self::PcPatchLost
            | Self::PcPatchWaiting
            | Self::FrontEndNotYours
            | Self::FrontEndUnread => CauseLevel::Patch,
            Self::DriverGone => CauseLevel::Ours,
        }
    }
    fn to_value(self) -> Value {
        json!({"code": self.word(), "at": self.level().word()})
    }
}

/// Every `not_launched` path in `attempt()`, mapped exhaustively to a distinct `CauseCode` (`specs/ap/run.md` R93).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotLaunched {
    SessionId,
    Stage(pc::StageErr),
    PromptIo,
    StreamFile,
    ErrFile,
    RecordWrite,
    AgyHomeCreate,
    Scratch,
    Door,
    Egress,
    ApiKeyRefused,
    ClaudeHome,
    ClaudeHomeUnsafe,
    ClaudeSignInUnfit,
    ClaudeSignInWrite,
    AgyHomePrepare,
    AgyTokenUnreadable,
    AgyTokenInvalid,
    AgyTokenWrite,
    CodexHome,
    CodexAuthMount,
    CodexConfigRead,
    CodexConfigWrite,
    CodexAuthUnreadable,
    CodexAuthInvalid,
    CodexAuthWrite,
    ClaudeHomeMissing,
    Spawn,
}
impl NotLaunched {
    const fn unmet(self) -> &'static str {
        match self {
            Self::RecordWrite => "write",
            Self::SessionId
            | Self::Stage(_)
            | Self::PromptIo
            | Self::StreamFile
            | Self::ErrFile
            | Self::AgyHomeCreate
            | Self::Scratch
            | Self::Door
            | Self::Egress
            | Self::ApiKeyRefused
            | Self::ClaudeHome
            | Self::ClaudeHomeUnsafe
            | Self::ClaudeSignInUnfit
            | Self::ClaudeSignInWrite
            | Self::AgyHomePrepare
            | Self::AgyTokenUnreadable
            | Self::AgyTokenInvalid
            | Self::AgyTokenWrite
            | Self::CodexHome
            | Self::CodexAuthMount
            | Self::CodexConfigRead
            | Self::CodexConfigWrite
            | Self::CodexAuthUnreadable
            | Self::CodexAuthInvalid
            | Self::CodexAuthWrite
            | Self::ClaudeHomeMissing
            | Self::Spawn => "launch",
        }
    }
    const fn cause(self) -> CauseCode {
        match self {
            Self::SessionId => CauseCode::SessionIdFailed,
            Self::Stage(pc::StageErr::Nonce) => CauseCode::StageNonceFailed,
            Self::Stage(pc::StageErr::Dir) => CauseCode::StageDirFailed,
            Self::Stage(pc::StageErr::OriginNotGithub) => CauseCode::OriginNotGithub,
            Self::Stage(pc::StageErr::NotAWorktree) => CauseCode::NotAWorktree,
            Self::Stage(pc::StageErr::Worktree) => CauseCode::WorktreeFailed,
            Self::Stage(pc::StageErr::PayloadStage) => CauseCode::PayloadStageFailed,
            Self::Stage(pc::StageErr::PayloadBundle) => CauseCode::PayloadBundleFailed,
            Self::Stage(pc::StageErr::PayloadGit) => CauseCode::PayloadGitFailed,
            Self::Stage(pc::StageErr::PayloadTar) => CauseCode::PayloadTarFailed,
            Self::Stage(pc::StageErr::Payload) => CauseCode::PayloadFailed,
            Self::Stage(pc::StageErr::ExtraDir) => CauseCode::PayloadExtraFailed,
            Self::Stage(pc::StageErr::ReadOnlyCopy) => CauseCode::PayloadReadOnlyFailed,
            Self::Stage(pc::StageErr::ExtraTar) => CauseCode::PayloadExtraTarFailed,
            Self::Stage(pc::StageErr::Frame) => CauseCode::PayloadFrameFailed,
            Self::Stage(pc::StageErr::Prompt) => CauseCode::PayloadPromptFailed,
            Self::Stage(pc::StageErr::InputClone) => CauseCode::PayloadIoFailed,
            Self::PromptIo => CauseCode::PromptIoFailed,
            Self::StreamFile => CauseCode::StreamFileFailed,
            Self::ErrFile => CauseCode::ErrFileFailed,
            Self::RecordWrite => CauseCode::RecordWriteFailed,
            Self::AgyHomeCreate => CauseCode::HomeCreateFailed,
            Self::Scratch => CauseCode::ScratchFailed,
            Self::Door => CauseCode::DoorFailed,
            Self::Egress => CauseCode::EgressFailed,
            Self::ApiKeyRefused => CauseCode::ApiKeyRefused,
            Self::ClaudeHome => CauseCode::ClaudeHomeFailed,
            Self::ClaudeHomeUnsafe => CauseCode::ClaudeHomeUnsafe,
            Self::ClaudeSignInUnfit => CauseCode::ClaudeSignInUnfit,
            Self::ClaudeSignInWrite => CauseCode::ClaudeSignInWriteFailed,
            Self::AgyHomePrepare => CauseCode::AgyHomeFailed,
            Self::AgyTokenUnreadable => CauseCode::AgyTokenUnreadable,
            Self::AgyTokenInvalid => CauseCode::AgyTokenInvalid,
            Self::AgyTokenWrite => CauseCode::AgyTokenWriteFailed,
            Self::CodexHome => CauseCode::CodexHomeFailed,
            Self::CodexAuthMount => CauseCode::CodexAuthMountFailed,
            Self::CodexConfigRead => CauseCode::CodexConfigReadFailed,
            Self::CodexConfigWrite => CauseCode::CodexConfigWriteFailed,
            Self::CodexAuthUnreadable => CauseCode::CodexAuthUnreadable,
            Self::CodexAuthInvalid => CauseCode::CodexAuthInvalid,
            Self::CodexAuthWrite => CauseCode::CodexAuthWriteFailed,
            Self::ClaudeHomeMissing => CauseCode::ClaudeHomeMissing,
            Self::Spawn => CauseCode::SpawnFailed,
        }
    }
}

fn place_cause(reason: &str) -> CauseCode {
    match reason {
        "no_pc_in_policy" => CauseCode::NoPcInPolicy,
        "pc_held" => CauseCode::PcHeld,
        "pc_hold_unread" => CauseCode::PcHoldUnread,
        "pc_unreachable" => CauseCode::PcUnreachable,
        "pc_not_ready" => CauseCode::PcNotReady,
        "pc_signed_out" => CauseCode::PcSignedOut,
        "pc_memory_low" => CauseCode::PcMemoryLow,
        "pc_busy" => CauseCode::PcBusy,
        "pc_patch_owed" => CauseCode::PcPatchOwed,
        _ => CauseCode::PcLost,
    }
}

fn patch_cause(reason: &str) -> Option<CauseCode> {
    match reason {
        "pc_patch_unsafe" => Some(CauseCode::PcPatchUnsafe),
        "pc_patch_refused" => Some(CauseCode::PcPatchRefused),
        "pc_patch_too_large" => Some(CauseCode::PcPatchTooLarge),
        "pc_patch_kept_on_pc" => Some(CauseCode::PcPatchKeptOnPc),
        "pc_patch_lost" => Some(CauseCode::PcPatchLost),
        "pc_patch_waiting" => Some(CauseCode::PcPatchWaiting),
        "front_end_not_yours" => Some(CauseCode::FrontEndNotYours),
        _ => None,
    }
}

/// The CLI a stage runs on. The only value of the request's `runtime` after it is read: every
/// place that depends on it matches on it with one arm per variant.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) enum Runtime {
    #[default]
    Claude,
    Agy,
    Codex,
}
impl Runtime {
    pub(crate) fn of(word: Option<&Value>) -> Option<Self> {
        match word.map(Value::as_str) {
            None | Some(Some("claude")) => Some(Self::Claude),
            Some(Some("agy")) => Some(Self::Agy),
            Some(Some("codex")) => Some(Self::Codex),
            Some(_) => None,
        }
    }
    /// The word of the record, made here only.
    pub(crate) fn word(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agy => "agy",
            Self::Codex => "codex",
        }
    }
    /// The members of the request this runtime does not build (each refuses by its name).
    fn unbuilt(self) -> &'static [&'static str] {
        match self {
            Self::Claude | Self::Agy => &[],
            Self::Codex => &["resume"],
        }
    }
    /// The roles this runtime builds: Claude, `agy`, and `codex` run every stage role
    /// (`reviewer`, `implementer`, `fixer`), with `codex` confined under `bwrap` (R47, R65).
    fn role_ok(self, _role: &str) -> bool {
        match self {
            Self::Claude | Self::Agy | Self::Codex => true,
        }
    }
    /// No approval and no sandbox of the CLI's own, and one account.
    fn bare(self) -> bool {
        match self {
            Self::Claude => false,
            Self::Agy | Self::Codex => true,
        }
    }
    /// The names `env` may not hold, so that the account named in the record is the one that answers.
    fn reserved(self, name: &str) -> bool {
        match self {
            Self::Claude => false,
            Self::Agy => name.starts_with("AGY_") || name.starts_with("GEMINI_"),
            Self::Codex => name.starts_with("CODEX_") || name.starts_with("OPENAI_"),
        }
    }
    /// A value that reaches the CLI as an argument of its own must not read as a flag there.
    fn argument_ok(self, value: &str) -> bool {
        match self {
            Self::Claude => true,
            Self::Agy | Self::Codex => !value.starts_with('-'),
        }
    }
    /// An `agy` slug carries the level of its stage, which the CLI is not given apart from it;
    /// `codex` takes `low`, `medium` or `high` (R65).
    pub(crate) fn effort_ok(self, model: &str, effort: &str) -> bool {
        match self {
            Self::Claude => true,
            Self::Agy => LEVELS.contains(&effort) && model.rsplit('-').next() == Some(effort),
            Self::Codex => matches!(effort, "low" | "medium" | "high"),
        }
    }
    /// The prompt reaches an `agy` stage as one argument of the program.
    fn prompt_argument(self) -> bool {
        match self {
            Self::Claude | Self::Codex => false,
            Self::Agy => true,
        }
    }
    /// An `agy` account is the template of the stage's homes: it holds the login token (regular
    /// file, link followed); any `.gemini/config` in the template is never linked into a stage's
    /// home. A `codex` account holds `auth.json` (regular file, link followed) and no
    /// `config.toml` (R47, R65).
    fn account_named(self, account: &str) -> bool {
        match self {
            Self::Claude => true,
            Self::Agy => Path::new(account)
                .join(".gemini")
                .join(AGY_TOKEN)
                .metadata()
                .is_ok_and(|m| m.is_file()),
            Self::Codex => {
                let dir = Path::new(account);
                let config = std::fs::symlink_metadata(dir.join("config.toml"));
                dir.join("auth.json").metadata().is_ok_and(|m| m.is_file())
                    && config.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            }
        }
    }
}

struct Request {
    role: String,
    accounts: Vec<String>,
    model: String,
    effort: String,
    cwd: String,
    prompt: String,
    prompt_sha256: String,
    out: String,
    timeout: u64,
    expect_line: Option<String>,
    /// The call must read: its role is an implementer or a fixer. An answer with no tool run in any
    /// launch of the call is then not `ok` (R17).
    must_read: bool,
    /// The session, account and record path of the earlier run this one continues.
    resume: Option<(String, String, String)>,
    /// The line a launch after a cut one of this resumed call reads first; None when the resumed
    /// record's paths do not allow it (then a cut ends the call).
    moved: Option<String>,
    /// The environment of the CLI (and of `git`), without `CLAUDE_CONFIG_DIR`.
    base_env: Vec<(String, String)>,
    runtime: Runtime,
    /// An `agy` stage on a resume: the conversation's tokens before this run.
    spent: Option<[u64; 4]>,
    /// The policy's `stage_tokens` ceiling of the stage's role, and the tokens of the records the
    /// call resumes (`specs/ap/run.md` R86).
    token_ceiling: Option<u64>,
    token_before: u64,
    /// An `agy` stage: the prompt's text, the one argument that carries it.
    argument: String,
    /// An `agy` stage on a resume: the home of the record, where the conversation lives.
    home: Option<String>,
    /// The policy file as read: its path and digest (`specs/ap/policy.md`), None without one.
    policy: Option<(String, String)>,
    /// The policy's `api_key_accounts` (account directory, key file) and the `api.key_file` it
    /// names, if any (`specs/ap/run.md` R54); empty and None without a policy or the members.
    key_accounts: Vec<(String, String)>,
    batch_key_file: Option<String>,
    /// The key of the `intent` the stage works for (`specs/ap/run-object.md`); the store its calls
    /// name.
    intent: Option<String>,
    store: Option<String>,
    /// The scratch directory of `limits`, as written, and the home its hidden paths are under
    /// (`specs/ap/run-limits.md`).
    limits: Limits,
    /// `host` `pc` (R57, R78): the stage may run on the PC; the policy's `hosts.pc` as read for it (None
    /// without a file or without `hosts`).
    host: bool,
    /// Relative paths of the five instruction files an author on the PC may touch (R84).
    instruction_files: Vec<String>,
    pc: Option<crate::check::Pc>,
    /// What the look's environment on the PC holds of this request: its `env`, `ONT_ROLE` and
    /// `ONT_AGENT` (R59).
    pc_env: Vec<(String, String)>,
    /// How long an author waits for a place on the PC when refused `pc_busy` or `pc_memory_low` (R58).
    place_wait_seconds: u64,
    /// For an author with `host` `pc`, `HEAD` read at admission so a post-wait recheck detects movement (R58, R84).
    initial_head: Option<String>,
    /// Front-end notice line prepended to the prompt for non-writers with a writable tree (R92).
    front_end_note: Option<String>,
    /// Allowed writers from policy `front_end.writers` for refusal messages (R92).
    front_end_writers: Vec<String>,
    /// Resolved front-end list for a PC author patch check (R92).
    front_end_list: Option<FrontEndList>,
    /// Resolved `(toplevel, list)` pairs for local writable Git trees checked once in `execute` (R92).
    front_end_trees: Vec<(String, FrontEndList)>,
}
#[derive(Clone, Debug)]
struct FrontEndList {
    paths: Vec<String>,
    not: Vec<String>,
}
impl FrontEndList {
    fn matches(&self, path: &str) -> bool {
        if path == crate::policy::FRONT_END_LIST_PATH {
            return true;
        }
        if self
            .not
            .iter()
            .any(|p| crate::policy::front_end_matches(p, path))
        {
            return false;
        }
        self.paths
            .iter()
            .any(|p| crate::policy::front_end_matches(p, path))
    }
}
struct TreeSnap {
    top: String,
    list: FrontEndList,
    over_objects: Option<String>,
    head: Option<String>,
    files: std::collections::BTreeMap<String, String>,
}
/// What a request with `limits` holds: its scratch directory, the paths it writes, binds over or
/// reads only (R1, R5), whether `~/.config/gh` is shown (R10), and the home of the passwd entry of
/// the user `ap run` runs as, where the hidden list's `~` points (R10).
struct Limits {
    scratch: String,
    home: String,
    write: Vec<String>,
    over: Vec<(String, String)>,
    /// Each `read_only` entry as a pair: a path `p` is `(p, p)`, a pair binds its source at its
    /// target (R1, R5).
    read_only: Vec<(String, String)>,
    show: bool,
    /// `over`, `read_only` and `show` as the request gave them, for the record (R7).
    given: serde_json::Map<String, Value>,
}
/// The one path `show` may name (R1, R10).
const SHOWN: &str = "~/.config/gh";
impl Limits {
    /// The paths of the hidden list that exist now and are equal to, inside or hold the target of
    /// a bind of the launch (`targets`), but the one `show` names (R10).
    fn hidden(&self, workspace_root: &Path, targets: &[String]) -> Vec<(String, bool)> {
        let shown = Path::new(&self.home).join(&SHOWN[2..]);
        let mut hidden = hidden_now(&self.home, workspace_root);
        hidden.retain(|(p, _)| !self.show || Path::new(p) != shown);
        hidden.retain(|(p, _)| targets.iter().any(|t| related(p, t)));
        hidden
    }
    /// The targets of the binds the request names, beside the scratch directory: the `write`
    /// paths, the `over` targets and the `read_only` paths (R5, R10).
    fn targets(&self) -> Vec<String> {
        let targets = self.over.iter().map(|(_, t)| t.clone());
        [self.scratch.clone()]
            .into_iter()
            .chain(self.write.iter().cloned())
            .chain(targets)
            .chain(self.read_only.iter().map(|(_, t)| t.clone()))
            .collect()
    }
    /// The `bwrap` words of the paths the request names, after the scratch directory: `write`,
    /// then `over`, then `read_only`, each in its order (R5).
    fn named(&self) -> Vec<String> {
        let mut words = vec![];
        for p in &self.write {
            words.extend(args(&["--bind", p, p]));
        }
        for (source, target) in &self.over {
            words.extend(args(&["--bind", source, target]));
        }
        for (source, target) in &self.read_only {
            words.extend(args(&["--ro-bind", source, target]));
        }
        words
    }
    /// What the stage can write beside its home: the scratch directory, the `write` paths and the
    /// `over` targets (R7).
    fn writable(&self) -> Vec<&str> {
        let targets = self.over.iter().map(|(_, t)| t.as_str());
        let write = self.write.iter().map(String::as_str);
        [self.scratch.as_str()]
            .into_iter()
            .chain(write)
            .chain(targets)
            .collect()
    }
    /// The paths R11 reads, in its order, each with whether a regular file may stand there.
    fn named_paths(&self) -> impl Iterator<Item = (&str, bool)> {
        let write = self.write.iter().map(|p| (p.as_str(), false));
        let over = self
            .over
            .iter()
            .flat_map(|(a, b)| [(a.as_str(), false), (b.as_str(), false)]);
        // Both members of a pair; a path is its own pair (R11).
        let read_only =
            (self.read_only.iter()).flat_map(|(a, b)| [(a.as_str(), true), (b.as_str(), true)]);
        write.chain(over).chain(read_only)
    }
}
/// The hidden list's paths under the home, in the list's order (R10).
const HIDDEN_HOME: [&str; 8] = [
    ".config/gh",
    ".git-credentials",
    ".netrc",
    ".ssh",
    ".gnupg",
    ".google_authenticator",
    ".gemini",
    ".codex",
];
/// Additional home secret paths hidden from acceptance checks and non-account request paths
/// (never an `agy` account or `write`/`read_only`/`scratch`/`cwd`).
const HIDDEN_EXTRA_HOME: [&str; 3] = [".claude", ".claude-api", ".claude.json"];
/// The hidden list's host paths, after those under the home (R10).
const HIDDEN_HOST: [&str; 8] = [
    "/etc/agent-platform/credentials",
    "/etc/agent-platform/ci",
    "/run/user",
    "/run/docker.sock",
    "/run/containerd/containerd.sock",
    "/run/tailscale",
    "/run/systemd/private",
    "/run/dbus/system_bus_socket",
];
/// The private directory under the workspace root (`<workspace_root>/private`), hidden by R10.
const PRIVATE_DIR: &str = "private";
/// Effective workspace root for `s`: respects `System::work_root()` overrides in tests whose
/// `work_root` ends in `/work` without overriding `workspace_root`.
fn effective_workspace_root(s: &impl System) -> PathBuf {
    let work = s.work_root();
    if work.file_name().is_some_and(|n| n == "work")
        && let Some(parent) = work.parent()
        && !parent.as_os_str().is_empty()
    {
        return parent.to_path_buf();
    }
    s.workspace_root()
}
/// Canonicalizes `path`, or its longest existing ancestor plus remaining tail components, so a
/// symlink bridge (such as `/home/palantirkc -> /root/workspace`) cannot bypass `in_hidden()`.
fn resolve_for_check(path: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    let mut tail = vec![];
    let mut cur = path;
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        if let Ok(mut real) = std::fs::canonicalize(parent) {
            for part in tail.into_iter().rev() {
                real.push(part);
            }
            return real;
        }
        if parent == cur {
            break;
        }
        cur = parent;
    }
    path.to_path_buf()
}
/// The fixed paths of the hidden list, `~` replaced by `home`, in the list's order (R10).
fn hidden_fixed(home: &str) -> Vec<String> {
    let at = |rel: &str| Path::new(home).join(rel).to_string_lossy().into_owned();
    (HIDDEN_HOME.iter().map(|r| at(r)))
        .chain(HIDDEN_HOST.iter().map(|p| (*p).to_owned()))
        .collect()
}
/// Whether `p` is equal to or inside a path of the hidden list, checked both as written and after
/// resolving symlinks through `resolve_for_check`: a fixed path or `<workspace_root>/private`
/// (R1, R10).
fn in_hidden(p: &str, home: &str, workspace_root: &Path) -> bool {
    let raw_p = Path::new(p);
    let real_p = resolve_for_check(raw_p);
    let candidates = [raw_p, real_p.as_path()];

    let priv_raw = workspace_root.join(PRIVATE_DIR);
    let priv_real = resolve_for_check(&priv_raw);
    if candidates
        .iter()
        .any(|cand| cand.starts_with(&priv_raw) || cand.starts_with(&priv_real))
    {
        return true;
    }

    let real_home = resolve_for_check(Path::new(home));
    let real_home_s = lossy(&real_home);
    let fixed: Vec<String> = hidden_fixed(home)
        .into_iter()
        .chain(hidden_fixed(&real_home_s))
        .collect();
    candidates
        .iter()
        .any(|cand| fixed.iter().any(|h| cand.starts_with(h)))
}
/// Whether `p` is equal to or inside an extra home secret directory (`.claude`, `.claude-api`,
/// `.claude.json`), for non-account request paths and acceptance checks.
fn in_hidden_extra_home(p: &str, home: &str) -> bool {
    let raw_p = Path::new(p);
    let real_p = resolve_for_check(raw_p);
    let real_home = resolve_for_check(Path::new(home));
    let homes = [Path::new(home), real_home.as_path()];
    [raw_p, real_p.as_path()].iter().any(|cand| {
        homes.iter().any(|h| {
            HIDDEN_EXTRA_HOME
                .iter()
                .any(|rel| cand.starts_with(h.join(rel)))
        })
    })
}
/// The paths of the hidden list that exist now, each with whether it is a directory (a link
/// followed): the fixed paths in the list's order, then `<workspace_root>/private` when present
/// (R10).
fn hidden_now(home: &str, workspace_root: &Path) -> Vec<(String, bool)> {
    let private = std::iter::once(lossy(&workspace_root.join(PRIVATE_DIR)));
    hidden_fixed(home)
        .into_iter()
        .chain(private)
        .filter_map(|p| {
            let dir = std::fs::metadata(&p).ok()?.is_dir();
            Some((p, dir))
        })
        .collect()
}
/// The allow-list `bwrap` command for an acceptance check (`specs/ap/run-limits.md` R12):
/// unshares user, pid and net namespaces, disables nested userns, builds the root from nothing
/// with explicit read-only binds (`/usr`, `VIEW_TOP`, `VIEW_ETC`, `VIEW_HOME`, `BUILD_LOCK`,
/// corpus, bun cache, linked Git dirs), binds `dir` read-write with `dir/.git` read-only, overlays
/// any related hidden path (including `.claude*`, `.gemini`, `.ssh`, `.gnupg`,
/// `.google_authenticator`, `/etc/agent-platform/credentials`, `private/`), remounts `/`
/// read-only, and drops all capabilities. None without a passwd entry for this user (R10).
#[cfg(test)]
pub(crate) fn check_view(s: &impl System, dir: &str) -> Option<Vec<String>> {
    let home = s.home()?.to_string_lossy().into_owned();
    let workspace_root = effective_workspace_root(s);
    let env = s.environment();
    let mut v = View::default();
    v.words.extend(args(&["--tmpfs", "/tmp"]));
    v.bind_present("/usr");
    for p in VIEW_TOP {
        match top_words(p) {
            words if words.first().is_some_and(|w| w == "--ro-bind") => v.bind(p, p),
            words => v.words.extend(words),
        }
    }
    for name in VIEW_ETC {
        v.bind_present(&format!("/etc/{name}"));
    }
    let at_home = |rel: &str| lossy(&Path::new(&home).join(rel));
    for rel in VIEW_HOME {
        v.bind_present(&at_home(rel));
    }
    v.bind_present(BUILD_LOCK);
    if let Some(corpus) = corpus_shown(&workspace_root, &home) {
        v.bind(&corpus, &corpus);
    }
    if let Some(cache) = bun_cache_shown(&env, &home, &workspace_root) {
        v.bind(&cache, &cache);
    }
    let real_dir = std::fs::canonicalize(dir).ok();
    for p in git_dirs(dir) {
        if p == dir || real_dir.as_ref().is_some_and(|r| lossy(r) == p) {
            continue;
        }
        v.bind(&p, &p);
    }

    let mut targets = v.targets.clone();
    targets.push(dir.to_owned());
    let mut hidden = hidden_now(&home, &workspace_root);
    for rel in HIDDEN_EXTRA_HOME {
        let p = at_home(rel);
        if let Ok(m) = std::fs::metadata(&p) {
            hidden.push((p, m.is_dir()));
        }
    }
    hidden.retain(|(p, _)| targets.iter().any(|t| related(p, t)));

    let git = format!("{dir}/.git");
    let mut words = args(&[
        BWRAP,
        "--unshare-user",
        "--disable-userns",
        "--unshare-pid",
        "--unshare-net",
    ]);
    words.extend(v.words);
    words.extend(args(&[
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--ro-bind",
        "/proc/sys",
        "/proc/sys",
        "--bind",
        dir,
        dir,
    ]));
    if Path::new(&git).symlink_metadata().is_ok() {
        words.extend(args(&["--ro-bind", &git, &git]));
    }
    words.extend(hiding(&hidden));
    words.extend(args(&[
        "--remount-ro",
        "/",
        "--cap-drop",
        "ALL",
        "--chdir",
        dir,
        "--",
    ]));
    Some(words)
}
/// Whether one path is equal to or inside the other, by components as written (R10).
fn related(a: &str, b: &str) -> bool {
    Path::new(a).starts_with(b) || Path::new(b).starts_with(a)
}
/// The top directories beside `/usr` that R16 (b) places, each as a link or a directory.
const VIEW_TOP: [&str; 4] = ["/bin", "/lib", "/lib64", "/sbin"];
/// The marker that systemd is the host's init and the host's control groups, each read-only when
/// it exists (R16 (b)): so a check in the stage that asks whether systemd is init or reads its own
/// control group runs as on the host. Nothing else of `/run` or `/sys`: `/run/systemd/private`, the
/// manager's socket, stays out of the view, so the stage still starts no unit.
const VIEW_INIT: [&str; 2] = ["/run/systemd/system", "/sys/fs/cgroup"];
/// The names of `/etc` a stage sees, in this order (R16 (c)); no other name of `/etc`.
const VIEW_ETC: &[&str] = &[
    "passwd",
    "group",
    "nsswitch.conf",
    "hosts",
    "host.conf",
    "gai.conf",
    "resolv.conf",
    "services",
    "protocols",
    "networks",
    "ssl/certs",
    "ssl/openssl.cnf",
    "ca-certificates",
    "ca-certificates.conf",
    "localtime",
    "timezone",
    "ld.so.cache",
    "ld.so.conf",
    "ld.so.conf.d",
    "alternatives",
    "os-release",
    "lsb-release",
    "bash.bashrc",
    "profile",
    "inputrc",
    "shells",
    "gitconfig",
    "mime.types",
    "magic",
    "magic.mime",
    "python3",
    "terminfo",
    "locale.alias",
];
/// The paths under the home a stage sees: the toolchain, the instructions and Git's own
/// configuration (R16 (d)); nothing else of the home.
const VIEW_HOME: [&str; 5] = [
    ".rustup",
    ".cargo/bin",
    ".agents",
    ".gitconfig",
    ".config/git",
];
/// The host's build lock (`specs/ap/check.md` R5's default), which the stage's `ap check` takes
/// (R16 (f)).
const BUILD_LOCK: &str = "/var/lib/agent-platform/build.lock";
/// The host's default offline Bun cache directory (`p04-03`), bound read-only when present.
pub(crate) const BUN_CACHE_DEFAULT: &str = "/var/lib/agent-platform/bun-cache";
/// The policy file without `AP_POLICY_FILE` (`specs/ap/policy.md` R1; R16 (i)).
const POLICY_DEFAULT: &str = "/etc/agent-platform/policy.json";
/// The store's directory (`specs/ap/deliver.md` R37): no policy file inside it is shown (R16 (i)).
const STORE_DIR: &str = "/var/lib/ontology-platform";
/// What R16 places in place of `--ro-bind / /`: its words, the source of each read-only bind in
/// the words' order (the record's `view`, R7) and the target of each (R10).
#[derive(Default)]
struct View {
    words: Vec<String>,
    sources: Vec<String>,
    targets: Vec<String>,
    bun_cache: Option<String>,
}
impl View {
    fn bind(&mut self, source: &str, target: &str) {
        self.words.extend(args(&["--ro-bind", source, target]));
        self.sources.push(source.to_owned());
        self.targets.push(target.to_owned());
    }
    /// `--ro-bind <p> <p>` when `p` exists now, a link followed.
    fn bind_present(&mut self, p: &str) {
        if std::fs::metadata(p).is_ok() {
            self.bind(p, p);
        }
    }
}
fn lossy(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}
/// The last value of `name` in an environment list.
fn variable<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
    env.iter()
        .rev()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}
/// The reference corpus directory under the workspace root (`<workspace_root>/external/reference-docs`),
/// bound read-only when present (`lead-stage-limits-hide-skills`).
fn corpus_shown(workspace_root: &Path, home: &str) -> Option<String> {
    let path = workspace_root.join("external/reference-docs");
    if !std::fs::metadata(&path).ok()?.is_dir() {
        return None;
    }
    let resolved = std::fs::canonicalize(&path).ok()?;
    let p_str = lossy(&path);
    let r_str = lossy(&resolved);
    let barred = |s: &str, p: &Path| {
        in_hidden(s, home, workspace_root)
            || in_hidden_extra_home(s, home)
            || p.starts_with(STORE_DIR)
            || p.starts_with("/etc")
    };
    (!barred(&p_str, &path) && !barred(&r_str, &resolved)).then_some(p_str)
}
/// The offline Bun cache directory (`AP_BUN_CACHE` when set and non-empty, else `BUN_CACHE_DEFAULT`),
/// bound read-only when it is an existing directory and not in a barred location (`p04-03`).
fn bun_cache_shown(env: &[(String, String)], home: &str, workspace_root: &Path) -> Option<String> {
    let p = variable(env, "AP_BUN_CACHE")
        .filter(|p| !p.is_empty())
        .unwrap_or(BUN_CACHE_DEFAULT);
    let path = Path::new(p);
    if !path.is_absolute() || !std::fs::metadata(path).ok()?.is_dir() {
        return None;
    }
    let resolved = std::fs::canonicalize(path).ok()?;
    let r_str = lossy(&resolved);
    let barred = |s: &str, x: &Path| {
        in_hidden(s, home, workspace_root)
            || in_hidden_extra_home(s, home)
            || x.starts_with(STORE_DIR)
            || x.starts_with("/etc")
    };
    (!barred(p, path) && !barred(&r_str, &resolved)).then(|| p.to_owned())
}
/// The stage's root, built from nothing (R16): a `/tmp` of its own, `/usr` and its links, the
/// marker of systemd as init and the control groups, the fixed names of `/etc`, the toolchain and
/// skills of the home, the CLI's program, the build lock, the working directory with its Git
/// directories, the door, the policy file, the state of `gh` when `show` names it, the reference
/// corpus and offline bun cache when present.
fn view(q: &Request, l: &Limits, workspace_root: &Path, hooks: Option<&Path>) -> View {
    let mut v = View::default();
    v.words.extend(args(&["--tmpfs", "/tmp"]));
    v.bind_present("/usr");
    for p in VIEW_TOP {
        match top_words(p) {
            words if words.first().is_some_and(|w| w == "--ro-bind") => v.bind(p, p),
            words => v.words.extend(words),
        }
    }
    for p in VIEW_INIT {
        v.bind_present(p);
    }
    for name in VIEW_ETC {
        v.bind_present(&format!("/etc/{name}"));
    }
    let at_home = |rel: &str| lossy(&Path::new(&l.home).join(rel));
    for rel in VIEW_HOME {
        v.bind_present(&at_home(rel));
    }
    if let Some((found, file)) = program(q.runtime.word(), variable(&q.base_env, "PATH"), &q.cwd) {
        v.bind(&file, &found);
        if q.runtime == Runtime::Codex {
            use std::os::unix::fs::PermissionsExt;
            let installed = Path::new(&file);
            let visible = Path::new(&found);
            for name in ["codex-code-mode-host", "codex-exec-server"] {
                let helper = installed.with_file_name(name);
                if std::fs::symlink_metadata(&helper)
                    .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
                {
                    v.bind(&lossy(&helper), &lossy(&visible.with_file_name(name)));
                }
            }
        }
    }
    v.bind_present(BUILD_LOCK);
    for p in git_dirs(&q.cwd) {
        v.bind(&p, &p);
    }
    v.bind_present(&crate::door::path_of(&l.scratch));
    if let Some(p) = policy_shown(&q.base_env, &l.home, workspace_root) {
        v.bind(&p, &p);
    }
    if l.show {
        v.bind_present(&at_home(&SHOWN[2..]));
    }
    // (k): the host's hook is the script `ap run` made, which asks the door.
    if let Some(hooks) = hooks {
        let script = Path::new(&l.scratch).join("hooks/pre-commit");
        v.bind(&lossy(&script), &lossy(&hooks.join("pre-commit")));
    }
    // (l): reference corpus (`<workspace_root>/external/reference-docs`) read-only when present.
    if let Some(corpus) = corpus_shown(workspace_root, &l.home) {
        v.bind(&corpus, &corpus);
    }
    // (m): offline Bun cache read-only when present (`p04-03`).
    if let Some(cache) = bun_cache_shown(&q.base_env, &l.home, workspace_root) {
        v.bind(&cache, &cache);
        v.bun_cache = Some(cache);
    }
    v
}
/// The words of one top directory beside `/usr` (`specs/ap/run-limits.md` R16 (b)): `--symlink
/// <its link text> <p>` when it is a link, else `--ro-bind <p> <p>` when it exists, else none.
pub fn top_words(p: &str) -> Vec<String> {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.file_type().is_symlink() => std::fs::read_link(p)
            .map(|to| args(&["--symlink", &lossy(&to), p]))
            .unwrap_or_default(),
        _ if std::fs::metadata(p).is_ok() => args(&["--ro-bind", p, p]),
        _ => vec![],
    }
}
/// Where `execvp` finds the CLI's `word` (the runtime's: `claude` or `agy`) on `path` (the default
/// search path without one), and the file it resolves to through every link: the path found and
/// the file (R16 (e)).
fn program(word: &str, path: Option<&str>, cwd: &str) -> Option<(String, String)> {
    use std::os::unix::fs::PermissionsExt;
    for dir in path.unwrap_or("/bin:/usr/bin").split(':') {
        let dir = if dir.is_empty() { cwd } else { dir };
        let found = Path::new(cwd).join(dir).join(word);
        let Ok(m) = std::fs::metadata(&found) else {
            continue;
        };
        if !m.is_file() || m.permissions().mode() & 0o111 == 0 {
            continue;
        }
        let file = std::fs::canonicalize(&found).ok()?;
        return Some((lossy(&found), lossy(&file)));
    }
    None
}
/// The working directory and its Git directories, each resolved through its links and named once:
/// the common directory of a worktree whose `.git` is a file, then each directory its object
/// store borrows from (`objects/info/alternates`) (R16 (g)).
fn git_dirs(cwd: &str) -> Vec<String> {
    let mut dirs: Vec<PathBuf> = vec![];
    let mut add = |p: PathBuf| {
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    };
    let Ok(top) = std::fs::canonicalize(cwd) else {
        return vec![];
    };
    add(top);
    let dot = Path::new(cwd).join(".git");
    let common = match std::fs::metadata(&dot) {
        Ok(m) if m.is_dir() => Some(dot),
        Ok(m) if m.is_file() => gitdir(&dot, cwd).and_then(|a| {
            let common = match std::fs::read_to_string(a.join("commondir")) {
                Ok(c) => a.join(c.strip_suffix('\n').unwrap_or(&c)),
                Err(_) => a,
            };
            let common = std::fs::canonicalize(common).ok()?;
            common.is_dir().then(|| {
                add(common.clone());
                common
            })
        }),
        _ => None,
    };
    if let Some(common) = common {
        let objects = common.join("objects");
        let text = std::fs::read_to_string(objects.join("info/alternates")).unwrap_or_default();
        for line in text
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            if let Ok(p) = std::fs::canonicalize(objects.join(line))
                && p.is_dir()
            {
                add(p);
            }
        }
    }
    dirs.iter().map(|p| lossy(p)).collect()
}
/// The directory a `.git` file names in its one line `gitdir: <A>`, read against `cwd`.
fn gitdir(dot: &Path, cwd: &str) -> Option<PathBuf> {
    let text = std::fs::read_to_string(dot).ok()?;
    let line = text.strip_suffix('\n').unwrap_or(&text);
    let a = line
        .strip_prefix("gitdir: ")
        .filter(|a| !a.contains('\n'))?;
    Some(Path::new(cwd).join(a))
}
/// The policy file the stage's own `ap check` reads (`AP_POLICY_FILE` of the launch's environment
/// when set and not empty, else the default), when it is a regular file and neither the path as
/// written nor the file it resolves to is a hidden path or inside one, inside the store's
/// directory, or under `/etc` but the default (R16 (i)).
fn policy_shown(env: &[(String, String)], home: &str, workspace_root: &Path) -> Option<String> {
    let p = variable(env, "AP_POLICY_FILE")
        .filter(|p| !p.is_empty())
        .unwrap_or(POLICY_DEFAULT);
    let path = Path::new(p);
    if !path.is_absolute() || !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let resolved = std::fs::canonicalize(path).ok()?;
    let barred = |x: &Path| {
        let xs = lossy(x);
        in_hidden(&xs, home, workspace_root)
            || in_hidden_extra_home(&xs, home)
            || x.starts_with(STORE_DIR)
            || (x.starts_with("/etc") && x != Path::new(POLICY_DEFAULT))
    };
    (!barred(path) && !barred(&resolved)).then(|| p.to_owned())
}
/// The `bwrap` arguments that hide these paths: a directory becomes an empty one the stage cannot
/// write, any other path `/dev/null` (R10).
fn hiding(hidden: &[(String, bool)]) -> Vec<String> {
    let mut words = vec![];
    for (p, dir) in hidden {
        match dir {
            true => words.extend(args(&["--tmpfs", p, "--remount-ro", p])),
            false => words.extend(args(&["--ro-bind", "/dev/null", p])),
        }
    }
    words
}

fn path(r: &Value, key: &str) -> Result<String, Failure> {
    let p = text(r, key)?;
    require!(Path::new(p).is_absolute() && !p.contains('\0') => "invalid_input", key);
    Ok(p.to_owned())
}
fn word(r: &Value, key: &str, max: usize) -> Result<String, Failure> {
    let value = text(r, key)?;
    require!(word_ok(value, max) => "invalid_input", key);
    Ok(value.to_owned())
}
/// A model or an effort as a request may name it: at most `max` bytes of letters, digits and `._-[]`.
pub(crate) fn word_ok(value: &str, max: usize) -> bool {
    value.len() <= max
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-[]".contains(&c))
}
fn paths(r: &Value, key: &str, max: usize) -> Result<Vec<String>, Failure> {
    let Some(v) = r.get(key) else {
        return Ok(vec![]);
    };
    let list = v.as_array().ok_or_else(|| error("invalid_input", key))?;
    require!(list.len() <= max => "invalid_input", key);
    list.iter()
        .map(|p| {
            p.as_str()
                .filter(|p| Path::new(p).is_absolute() && !p.contains('\0'))
                .map(str::to_owned)
                .ok_or_else(|| error("invalid_input", key))
        })
        .collect()
}
/// The account rule: an existing directory, whichever it is: `/root/.claude` is an account like any other.
fn admit(s: &impl System, account: &str, field: &str) -> Result<(), Failure> {
    s.directory(account)
        .map(|_| ())
        .map_err(|_| error("account_missing", field))
}
fn environment(r: &Value, runtime: Runtime) -> Result<Vec<(String, String)>, Failure> {
    let Some(v) = r.get("env") else {
        return Ok(vec![]);
    };
    let map = v.as_object().ok_or_else(|| error("invalid_input", "env"))?;
    require!(map.len() <= 32 => "invalid_input", "env");
    map.iter()
        .map(|(k, v)| {
            let name_ok = !k.is_empty()
                && k.len() <= 64
                && k.bytes()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
                && !k.as_bytes()[0].is_ascii_digit();
            require!(name_ok => "invalid_input", "env");
            // The account named in the record must be the account that answers.
            require!(!k.starts_with("HERDR_") && !k.starts_with("CLAUDE_")
                && !k.starts_with("ANTHROPIC_") && k != "HOME" => "env_forbidden", "env");
            require!(!runtime.reserved(k) => "env_forbidden", "env");
            // `BASH_ENV` and `ENV` name a file a shell sources before the stage's own command.
            require!(!["ONT_ROLE", "ONT_AGENT", "GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL",
                "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL", "BASH_ENV", "ENV"]
                .contains(&k.as_str()) => "env_forbidden", "env");
            let v = v
                .as_str()
                .filter(|v| !v.contains('\0') && v.len() <= 4096)
                .ok_or_else(|| error("invalid_input", "env"))?;
            Ok((k.clone(), v.to_owned()))
        })
        .collect()
}
/// The key of `intent` (`specs/ap/run-object.md` R1).
fn intent(r: &Value) -> Result<Option<String>, Failure> {
    match r.get("intent") {
        None => Ok(None),
        Some(v) => v
            .as_str()
            .filter(|k| {
                (1..=64).contains(&k.len())
                    && k.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            })
            .map(|k| Some(k.to_owned()))
            .ok_or_else(|| error("invalid_input", "intent")),
    }
}
/// A path of the lists of `limits`: absolute, not `/` and without a `..` component (R1).
fn listed(p: &Value) -> Option<String> {
    let p = p.as_str().filter(|p| !p.contains('\0'))?;
    let at = Path::new(p);
    let root = at.components().all(|c| c == Component::RootDir);
    let up = at.components().any(|c| c == Component::ParentDir);
    (at.is_absolute() && !root && !up).then(|| p.to_owned())
}
/// A list of `limits` of 1 to `max` paths; empty when the member is absent (R1).
fn listed_paths(o: &serde_json::Map<String, Value>, key: &str, max: usize) -> Option<Vec<String>> {
    let Some(v) = o.get(key) else {
        return Some(vec![]);
    };
    let list = v.as_array().filter(|a| (1..=max).contains(&a.len()))?;
    list.iter().map(listed).collect()
}
/// The `limits` of a request: a reviewer, an implementer or a fixer on the Claude, the `agy` or the
/// Codex CLI; a `scratch`, an absolute path without `..`, apart from the accounts, the cwd, the out, the prompt
/// and the paths it writes by its components as written; the optional `write`, `over`, `read_only`
/// and `show` (`specs/ap/run-limits.md` R1).
fn scratch(
    s: &impl System,
    v: &Value,
    (role, runtime): (&str, Runtime),
    accounts: &[String],
    [cwd, out, prompt]: [&str; 3],
) -> Result<Limits, Failure> {
    let bad = || error("invalid_input", "limits");
    let o = v.as_object().ok_or_else(bad)?;
    let known = ["scratch", "write", "over", "read_only", "show"];
    require!(o.keys().all(|k| known.contains(&k.as_str())) => "invalid_input", "limits");
    let p = path(v, "scratch").map_err(|_| bad())?;
    let write = listed_paths(o, "write", 8).ok_or_else(bad)?;
    let pair = |p: &Value| {
        let p = p.as_array().filter(|p| p.len() == 2)?;
        Some((listed(&p[0])?, listed(&p[1])?))
    };
    // A `read_only` entry is a path, its own pair, or a pair that binds its source at its target.
    let read_only = match o.get("read_only") {
        None => vec![],
        Some(v) => {
            let list = v.as_array().filter(|a| (1..=8).contains(&a.len()));
            let entry = |e: &Value| match e {
                Value::Array(_) => pair(e).map(|(a, b)| (a, b, true)),
                _ => listed(e).map(|p| (p.clone(), p, false)),
            };
            let entries = list.and_then(|l| l.iter().map(entry).collect::<Option<Vec<_>>>());
            entries.ok_or_else(bad)?
        }
    };
    let over = match o.get("over") {
        None => vec![],
        Some(v) => {
            let list = v.as_array().filter(|a| (1..=6).contains(&a.len()));
            let pairs = list.and_then(|l| l.iter().map(pair).collect::<Option<Vec<_>>>());
            pairs.ok_or_else(bad)?
        }
    };
    // The members of the `read_only` pairs, which R1's checks of the hidden list and of the
    // accounts take as they take an `over` pair's.
    let paired: Vec<String> = (read_only.iter())
        .filter(|(_, _, pair)| *pair)
        .flat_map(|(a, b, _)| [a.clone(), b.clone()])
        .collect();
    let read_only: Vec<(String, String)> =
        (read_only.into_iter()).map(|(a, b, _)| (a, b)).collect();
    let show = match o.get("show") {
        None => false,
        Some(v) => {
            require!(*v == json!([SHOWN]) => "invalid_input", "limits");
            true
        }
    };
    let at = Path::new(&p);
    let up = at.components().any(|c| c == Component::ParentDir);
    // What the stage writes beside its home and scratch directory: the `write` paths, the `over`
    // sources and targets.
    let writes: Vec<&str> = (write.iter().map(String::as_str))
        .chain(over.iter().flat_map(|(a, b)| [a.as_str(), b.as_str()]))
        .collect();
    let inside = (accounts.iter().map(String::as_str))
        .chain([cwd])
        .chain(writes.iter().copied())
        .any(|a| at.starts_with(a));
    let holds = [cwd, out, prompt]
        .iter()
        .any(|h| Path::new(h).starts_with(at));
    let held = [out, prompt]
        .iter()
        .any(|h| writes.iter().any(|w| Path::new(h).starts_with(w)));
    // The view hides every account of the request but the home of the launch (R5, R14): no path
    // the stage works in or names may lie in one.
    let in_account = ([cwd].into_iter())
        .chain(writes.iter().copied())
        .chain(read_only.iter().flat_map(|(a, b)| [a.as_str(), b.as_str()]))
        .any(|p| accounts.iter().any(|a| Path::new(p).starts_with(a)));
    let roles = ["reviewer", "implementer", "fixer"];
    let runs = matches!(runtime, Runtime::Claude | Runtime::Agy | Runtime::Codex);
    let stage = roles.contains(&role) && runs;
    require!(stage && !up && !inside && !holds && !held && !in_account => "invalid_input", "limits");
    // The hidden list's `~`: without a passwd entry for this user there is no list to hide (R10).
    let home = s.home().map(|h| h.to_string_lossy().into_owned());
    let home = home.ok_or_else(|| error("limits_unavailable", "limits"))?;
    let workspace_root = effective_workspace_root(s);
    let hidden = (accounts.iter().map(String::as_str))
        .chain([cwd, p.as_str()])
        .chain(writes.iter().copied())
        .chain(paired.iter().map(String::as_str))
        .any(|a| in_hidden(a, &home, &workspace_root))
        || [cwd, p.as_str()]
            .into_iter()
            .chain(writes.iter().copied())
            .chain(paired.iter().map(String::as_str))
            .any(|a| in_hidden_extra_home(a, &home));
    require!(!hidden => "invalid_input", "limits");
    let mut given = serde_json::Map::new();
    for k in ["over", "read_only", "show"] {
        if let Some(v) = o.get(k) {
            given.insert(k.to_owned(), v.clone());
        }
    }
    Ok(Limits {
        scratch: p,
        home,
        write,
        over,
        read_only,
        show,
        given,
    })
}
/// The script of a stage's `core.hooksPath` in its view (R4): it asks the stage's door.
const HOOK_SCRIPT: &str = "#!/bin/sh\nexec ap hook pre-commit\n";
/// The host's Git hooks of a call (R4): the port's directory, when the stage's role, as its door
/// knows it, is an implementer or a fixer and `<hooks>/pre-commit` is a regular file (a link
/// followed). Read once in the call.
fn host_hooks(s: &impl System, q: &Request) -> Option<PathBuf> {
    if !matches!(q.role.as_str(), "implementer" | "fixer") {
        return None;
    }
    let hooks = s.git_hooks()?;
    std::fs::metadata(hooks.join("pre-commit"))
        .is_ok_and(|m| m.is_file())
        .then_some(hooks)
}
/// `hooks/` in the scratch directory (mode 0700) and in it `pre-commit` (mode 0755) of
/// `HOOK_SCRIPT` (R4).
fn make_hook(scratch: &str) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    let dir = Path::new(scratch).join("hooks");
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let file = dir.join("pre-commit");
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(&file)?
        .write_all(HOOK_SCRIPT.as_bytes())?;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))
}
/// One `mkdir` of the scratch directory that fails when the path exists (mode 0700), then its
/// `tmp`, `target` and `fixtures`, and with `hook` its `hooks/pre-commit`: whether this call made
/// it, and whether everything was made (R4).
fn make_scratch(scratch: &str, hook: bool) -> (bool, bool) {
    use std::os::unix::fs::DirBuilderExt;
    let mut dirs = std::fs::DirBuilder::new();
    dirs.mode(0o700);
    if dirs.create(scratch).is_err() {
        return (false, false);
    }
    let made =
        ["tmp", "target", "fixtures"].map(|d| dirs.create(Path::new(scratch).join(d)).is_ok());
    let hooked = !hook || make_hook(scratch).is_ok();
    (true, made == [true, true, true] && hooked)
}
/// Removes the scratch directory this call made: only a directory that is not a link, and
/// nothing through a link inside it (`remove_dir_all` does not follow one) (R8).
fn remove_scratch(scratch: &str) {
    if std::fs::symlink_metadata(scratch).is_ok_and(|m| m.is_dir()) {
        let _ = std::fs::remove_dir_all(scratch);
    }
}
/// What every stage's environment gets: its role and agent as the actor's claim (R3, R4).
fn identity(runtime: Runtime, (role, model): (&str, &str)) -> Vec<(String, String)> {
    let clean = |text: String, kept: &str| -> String {
        let keep = |c: &char| c.is_ascii_alphanumeric() || kept.contains(*c);
        text.chars()
            .map(|c| if keep(&c) { c } else { '-' })
            .collect()
    };
    let agent: String = clean(format!("{}:{model}", runtime.word()), "._:-")
        .chars()
        .take(64)
        .collect();
    vec![
        ("ONT_ROLE".into(), role.into()),
        ("ONT_AGENT".into(), agent),
    ]
}
/// The host's policy as read (`specs/ap/policy.md`).
pub(crate) struct Policy {
    path: String,
    sha256: String,
    allowed: Vec<String>,
    never: Vec<String>,
    accounts: Vec<(String, Vec<String>)>,
    /// `api_key_accounts` (R17): account directory and key file, in the file's order.
    key_accounts: Vec<(String, String)>,
    /// The string `api.key_file`, when the policy has one.
    batch_key_file: Option<String>,
    /// `hosts.pc`, read only for a request with `host` (`specs/ap/run.md` R57, R78).
    pc: Option<crate::check::Pc>,
    /// `stage_tokens`: the token ceiling of a stage's role (`specs/ap/policy.md` R29).
    stage_tokens: Vec<(String, u64)>,
    /// `front_end`: writers and default front-end globs (`specs/ap/policy.md` R31).
    front_end: Option<crate::policy::FrontEnd>,
}
fn invalid(member: &str, why: &str) -> Failure {
    fail("policy_invalid", "policy", json!(format!("{member} {why}")))
}
/// A model name, or with `star` a pattern of at most two `*`: what `word` takes for a model.
pub(crate) fn model_name(n: &str, star: bool) -> bool {
    let stars = n.matches('*').count();
    !n.is_empty()
        && n.len() <= 40
        && stars <= if star { 2 } else { 0 }
        && n.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-[]*".contains(&c))
}
fn names(
    v: Option<&Value>,
    member: &str,
    count: std::ops::RangeInclusive<usize>,
    ok: impl Fn(&str) -> bool,
) -> Result<Vec<String>, Failure> {
    let list = v.and_then(Value::as_array);
    let list = list.filter(|l| count.contains(&l.len()));
    let list = list.ok_or_else(|| invalid(member, "is not an array of the allowed length"))?;
    list.iter()
        .map(|e| e.as_str().filter(|e| ok(e)).map(str::to_owned))
        .collect::<Option<_>>()
        .ok_or_else(|| invalid(member, "holds an entry of the wrong form"))
}
/// The policy file the host names, read once at admission. None: no path or no such file.
pub(crate) fn policy(s: &impl System) -> Result<Option<Policy>, Failure> {
    policy_for(s, false)
}
/// The policy, with `hosts.pc` read by the reader of `ap check` when the request has `host`.
fn policy_for(s: &impl System, hosts: bool) -> Result<Option<Policy>, Failure> {
    let Some(file) = s.policy_file() else {
        return Ok(None);
    };
    // A path that is not text cannot be read through `read` or named in the record: no file there
    // is no policy, a file there is a policy that cannot be used.
    let Some(path) = file.to_str().map(str::to_owned) else {
        let missing =
            std::fs::metadata(&file).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        return if missing {
            Ok(None)
        } else {
            Err(invalid("file", "path is not valid UTF-8"))
        };
    };
    let bytes = match s.read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(invalid("file", "is unreadable")),
    };
    if bytes.len() as u64 > LIMIT {
        return Err(invalid("file", "is too large"));
    }
    let sha256 = digest(&bytes);
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| invalid("file", "is not JSON"))?;
    let object = value.as_object();
    let object = object.ok_or_else(|| invalid("file", "is not one JSON object"))?;
    let models = object.get("models").and_then(Value::as_object);
    let models =
        models.filter(|m| m.len() == 2 && m.contains_key("allowed") && m.contains_key("never"));
    let models =
        models.ok_or_else(|| invalid("models", "is not an object of allowed and never"))?;
    let allowed = names(models.get("allowed"), "models.allowed", 1..=64, |n| {
        model_name(n, false)
    })?;
    let never = names(models.get("never"), "models.never", 0..=16, |n| {
        model_name(n, true)
    })?;
    let map = object.get("accounts").and_then(Value::as_object);
    let map = map.ok_or_else(|| invalid("accounts", "is not an object"))?;
    let mut accounts = vec![];
    for (key, list) in map {
        let member = format!("accounts.{key}");
        let (runtime, rest) = key
            .split_once('/')
            .map_or((key.as_str(), None), |(r, x)| (r, Some(x)));
        let shaped = Runtime::of(Some(&json!(runtime))).is_some()
            && rest.is_none_or(|x| ROLES.iter().any(|(r, _)| *r == x) || model_name(x, false));
        if !shaped {
            return Err(invalid(
                &member,
                "is not a runtime, runtime/role or runtime/model",
            ));
        }
        let list = names(Some(list), &member, 1..=5, |p| {
            Path::new(p).is_absolute() && !p.contains('\0')
        })?;
        accounts.push((key.clone(), list));
    }
    let batch_key_file = object
        .get("api")
        .and_then(|a| a.get("key_file"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let key_accounts = key_accounts(object.get("api_key_accounts"), batch_key_file.as_deref())?;
    let pc = if hosts {
        crate::check::hosts(&value)?
    } else {
        None
    };
    let stage_tokens = crate::policy::stage_tokens(&value)?;
    let front_end = crate::policy::front_end(&value)?;
    Ok(Some(Policy {
        path,
        sha256,
        allowed,
        never,
        accounts,
        key_accounts,
        batch_key_file,
        pc,
        stage_tokens,
        front_end,
    }))
}
/// An account directory as `api_key_accounts` names it (`specs/ap/policy.md` R17): absolute, no NUL
/// byte, no `..` component and no final `/`.
fn account_dir(p: &str) -> bool {
    p.starts_with('/') && !p.contains('\0') && !p.ends_with('/') && !p.split('/').any(|c| c == "..")
}
/// The member `api_key_accounts` (`specs/ap/policy.md` R17, R18): 1 to 5 entries, each an account
/// directory and a key file of the form of `api.key_file`, never that file itself.
fn key_accounts(
    member: Option<&Value>,
    batch: Option<&str>,
) -> Result<Vec<(String, String)>, Failure> {
    let Some(member) = member else {
        return Ok(vec![]);
    };
    let name = "api_key_accounts";
    let all = member
        .as_object()
        .filter(|m| (1..=5).contains(&m.len()))
        .ok_or_else(|| invalid(name, "is not an object of 1 to 5 entries"))?;
    let mut found = vec![];
    for (key, value) in all {
        let at = format!("{name}.{key}");
        if !account_dir(key) {
            return Err(invalid(
                &at,
                "is not an account directory (absolute, no `..`, no final `/`)",
            ));
        }
        let file = value.as_str().filter(|f| crate::host::credentials_file(f));
        let file = file.ok_or_else(|| {
            invalid(
                &at,
                "is not a path directly under /etc/agent-platform/credentials/",
            )
        })?;
        if Some(file) == batch {
            return Err(invalid(
                &at,
                "is the key file of api, which no stage may hold",
            ));
        }
        found.push((key.clone(), file.to_owned()));
    }
    Ok(found)
}
impl Policy {
    /// The model rule and the account rule for every account the stage may start on.
    fn admit(
        &self,
        runtime: Runtime,
        role: &str,
        model: &str,
        accounts: &[String],
    ) -> Result<(), Failure> {
        let named = self.allowed.iter().any(|a| a == model);
        let barred = self.never.iter().any(|p| glob(p, model));
        require!(named && !barred => "model_not_allowed", "model");
        let word = runtime.word();
        let keys = [
            format!("{word}/{role}"),
            format!("{word}/{model}"),
            word.to_owned(),
        ];
        let list = keys
            .iter()
            .find_map(|k| self.accounts.iter().find(|(name, _)| name == k))
            .map(|(_, list)| list);
        let list = list.ok_or_else(|| error("account_not_allowed", "account"))?;
        let bare = |p: &str| {
            if p.len() > 1 {
                p.trim_end_matches('/').to_owned()
            } else {
                p.to_owned()
            }
        };
        for (i, a) in accounts.iter().enumerate() {
            let field = if i == 0 { "account" } else { "next_accounts" };
            require!(list.iter().any(|l| bare(l) == bare(a)) => "account_not_allowed", field);
        }
        Ok(())
    }
}
/// The record's `policy`: the file as read, or null.
fn policy_member(q: &Request) -> Value {
    let read = q.policy.as_ref();
    json!(read.map(|(path, sha256)| json!({"path": path, "sha256": sha256})))
}
fn record_path(out: &str) -> String {
    format!("{out}.run.json")
}
/// What `systemctl is-active` answered for `unit`: false unless it answered a state in which
/// nothing of the unit lives (a call that fails, times out or prints nothing is no answer).
fn ended(s: &mut impl System, unit: &str) -> bool {
    let reply = s.call(
        "systemctl",
        &args(&["is-active", unit]),
        &Value::Null,
        10_000,
    );
    let state = reply.map(|r| String::from_utf8_lossy(&r.stdout).trim().to_owned());
    state.is_ok_and(|st| !st.is_empty() && !ALIVE.contains(&st.as_str()))
}
/// The fixed short list of this process's variables, then the request's `env`.
fn base_env(s: &impl System, extra: &[(String, String)]) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = s
        .environment()
        .into_iter()
        .filter(|(k, _)| KEEP.contains(&k.as_str()))
        .filter(|(k, _)| !extra.iter().any(|(name, _)| name == k))
        .collect();
    env.extend(extra.iter().cloned());
    env
}
/// Bound for front-end path-list Git commands (`ls-files -z`, `ls-tree -r -z --name-only`,
/// `status --porcelain=v1 -z`, `diff --name-only -z`) that can exceed `LIMIT` (1 MiB) in
/// large repositories without raising `host::LIMIT`.
const FE_PATH_LIST_LIMIT: u64 = 128 * 1024 * 1024;
/// Whether a `System::call_limit` failure from Git ended at its time bound (`specs/ap/run.md` R93).
fn is_git_timeout(f: &Failure) -> bool {
    f.detail["cause"] == "timeout"
}
fn worktree_unreadable_git(f: &Failure) -> Failure {
    let detail = if is_git_timeout(f) {
        "git_timeout"
    } else {
        "git_failed"
    };
    fail("worktree_unreadable", "cwd", json!(detail))
}
/// Read-only `git -C <cwd> …` in the CLI's clean environment (no `GIT_DIR` of the caller),
/// messages in C, with `--no-optional-locks` and one retry on timeout (`specs/ap/run.md` R93).
fn git(
    s: &mut impl System,
    env: &[(String, String)],
    cwd: &str,
    command: &[&str],
) -> Result<crate::host::Reply, Failure> {
    git_call(s, env, cwd, command, LIMIT, true)
}
/// Mutating `git -C <cwd> …` in the CLI's clean environment (no `--no-optional-locks`, no retry).
fn git_rw(
    s: &mut impl System,
    env: &[(String, String)],
    cwd: &str,
    command: &[&str],
) -> Result<crate::host::Reply, Failure> {
    git_call(s, env, cwd, command, LIMIT, false)
}
/// Like `git`, with an explicit stdout byte bound (stderr stays capped at `LIMIT`).
fn git_limit(
    s: &mut impl System,
    env: &[(String, String)],
    cwd: &str,
    command: &[&str],
    out_limit: u64,
) -> Result<crate::host::Reply, Failure> {
    git_call(s, env, cwd, command, out_limit, true)
}
fn git_call(
    s: &mut impl System,
    env: &[(String, String)],
    cwd: &str,
    command: &[&str],
    out_limit: u64,
    read_only: bool,
) -> Result<crate::host::Reply, Failure> {
    git_call_in(
        s,
        env,
        cwd,
        command,
        out_limit,
        read_only,
        (10_000, read_only),
    )
}
/// Bounded lineage Git call: 4 s limit and no retry so all lineage Git calls stay under 30 s
/// before launch (4 calls, 16 s) and after end (7 calls, 28 s) (`specs/ap/run-object.md` R10).
const LINEAGE_GIT_MS: u64 = 4_000;
/// Total deadline for resolving an author lineage run's intent from the directory before launch.
const LINEAGE_INTENT_MS: u64 = 5_000;
fn git_lineage(
    s: &mut impl System,
    env: &[(String, String)],
    cwd: &str,
    command: &[&str],
    read_only: bool,
) -> Result<crate::host::Reply, Failure> {
    git_call_in(
        s,
        env,
        cwd,
        command,
        LIMIT,
        read_only,
        (LINEAGE_GIT_MS, false),
    )
}
fn git_call_in(
    s: &mut impl System,
    env: &[(String, String)],
    cwd: &str,
    command: &[&str],
    out_limit: u64,
    read_only: bool,
    (timeout_ms, retry): (u64, bool),
) -> Result<crate::host::Reply, Failure> {
    let mut a = vec!["-i".to_owned()];
    a.extend(
        env.iter()
            .filter(|(k, _)| k != "LC_ALL")
            .map(|(k, v)| format!("{k}={v}")),
    );
    a.extend(args(&["LC_ALL=C", "git", "-C", cwd]));
    // No hook or fsmonitor program of the worktree runs.
    a.extend(args(&crate::review::GIT_SAFE));
    if read_only {
        a.push("--no-optional-locks".to_owned());
    }
    a.extend(args(command));
    match s.call_limit("env", &a, &Value::Null, timeout_ms, out_limit) {
        Err(f) if retry && is_git_timeout(&f) => {
            s.call_limit("env", &a, &Value::Null, timeout_ms, out_limit)
        }
        other => other,
    }
}
fn request(s: &mut impl System, r: &Value) -> Result<Request, Failure> {
    request_at(s, r, true)
}
/// `at_cwd`: the stage's `cwd` is checked as it exists now. Every runtime is admitted for every
/// role (`reviewer`, `implementer`, `fixer`).
fn request_at(s: &mut impl System, r: &Value, at_cwd: bool) -> Result<Request, Failure> {
    let object = r
        .as_object()
        .ok_or_else(|| error("invalid_input", "stdin"))?;
    // `permission_mode` was a member once: `ap run` sets it now (R2), and says so.
    if object.contains_key("permission_mode") {
        return Err(fail(
            "invalid_input",
            "permission_mode",
            json!({"hint": "leave it out: ap run sets it"}),
        ));
    }
    if let Some(k) = object.keys().find(|k| !MEMBERS.contains(&k.as_str())) {
        return Err(error("invalid_input", k));
    }
    let runtime = Runtime::of(r.get("runtime")).ok_or_else(|| error("invalid_input", "runtime"))?;
    let role = text(r, "role")?;
    require!(runtime.role_ok(role) => "invalid_input", "role");
    if let Some(k) = (runtime.unbuilt().iter()).find(|k| r.get(**k).is_some()) {
        return Err(error("invalid_input", k));
    }
    let default = ROLES
        .iter()
        .find(|(name, _)| *name == role)
        .map(|(_, t)| *t)
        .ok_or_else(|| error("invalid_input", "role"))?;
    let resume = match r.get("resume") {
        None => None,
        Some(v) => {
            let keys = v.as_object().map(|o| o.keys().all(|k| k == "record"));
            require!(keys == Some(true) => "invalid_input", "resume");
            Some(path(v, "record").map_err(|_| error("invalid_input", "resume"))?)
        }
    };
    // `host` is the string `pc` (R57); its other conditions (R78) are checked once `limits` is read.
    let host = match r.get("host") {
        None => false,
        Some(v) if v == "pc" => true,
        Some(_) => return Err(error("invalid_input", "host")),
    };
    // `instruction_files` (R84): admitted only for host `pc` with an author role.
    let instruction_files = match r.get("instruction_files") {
        None => vec![],
        Some(v) => {
            require!(host && pc::author(role) => "invalid_input", "instruction_files");
            pc::parse_instruction_files(v)
                .map_err(|()| error("invalid_input", "instruction_files"))?
        }
    };
    let (model, effort) = (word(r, "model", 40)?, word(r, "effort", 16)?);
    for (key, value) in [("model", &model), ("effort", &effort)] {
        require!(runtime.argument_ok(value) => "invalid_input", key);
    }
    require!(runtime.effort_ok(&model, &effort) => "invalid_input", "effort");
    let timeout = match r.get("timeout_seconds") {
        None => default,
        Some(v) => v
            .as_u64()
            .filter(|t| (1..=MAX_TIMEOUT).contains(t))
            .ok_or_else(|| error("invalid_input", "timeout_seconds"))?,
    };
    let place_wait_seconds = match r.get("place_wait_seconds") {
        None => pc::DEFAULT_PLACE_WAIT,
        Some(v) => v
            .as_u64()
            .filter(|t| *t <= pc::MAX_PLACE_WAIT)
            .ok_or_else(|| error("invalid_input", "place_wait_seconds"))?,
    };
    let (account, cwd, prompt, out) = (
        path(r, "account")?,
        path(r, "cwd")?,
        path(r, "prompt")?,
        path(r, "out")?,
    );
    let mut accounts = vec![account];
    accounts.extend(paths(r, "next_accounts", 4)?);
    require!(!runtime.bare() || accounts.len() == 1 => "invalid_input", "next_accounts");
    let env = environment(r, runtime)?;
    let intent = intent(r)?;
    let store = match r.get("store") {
        None => None,
        Some(_) => {
            require!(intent.is_some() => "invalid_input", "store");
            Some(path(r, "store")?)
        }
    };
    // `expect` holds `first_line` alone; the three members it had are refused by their names.
    let mut expect_line = None;
    if let Some(e) = r.get("expect") {
        let o = e
            .as_object()
            .filter(|o| !o.is_empty())
            .ok_or_else(|| error("invalid_input", "expect"))?;
        if let Some(k) = ["file", "second_line", "tool_call"]
            .into_iter()
            .find(|k| o.contains_key(*k))
        {
            return Err(error("invalid_input", &format!("expect.{k}")));
        }
        if o.keys().any(|k| k != "first_line") {
            return Err(error("invalid_input", "expect"));
        }
        let line = text(e, "first_line").map_err(|_| error("invalid_input", "expect"))?;
        require!(line.len() <= 200 && !line.contains('\n') => "invalid_input", "expect");
        expect_line = Some(line.to_owned());
    }
    let limits = match r.get("limits") {
        None => None,
        Some(v) => Some(scratch(
            s,
            v,
            (role, runtime),
            &accounts,
            [&cwd, &out, &prompt],
        )?),
    };
    // No stage without `limits`, of any role or runtime, here or on the PC: a stage started
    // without them runs unsandboxed and sees every login of the host (`specs/ap/run-limits.md` R1).
    let Some(limits) = limits else {
        return Err(fail(
            "limits_required",
            "limits",
            json!({"hint": LIMITS_HINT}),
        ));
    };
    // An author here with `limits` writes its worktree only when `limits.write` (or the target of
    // an `over`) is `cwd` or a directory that holds it, by whole path components (`/a/wt2` does not
    // hold `/a/wt`): else its worktree is mounted read-only and the stage runs on for minutes (R23).
    if !host && matches!(role, "implementer" | "fixer") {
        let held = (limits.write.iter())
            .chain(limits.over.iter().map(|(_, target)| target))
            .any(|w| Path::new(&cwd).starts_with(w));
        if !held {
            return Err(fail(
                "cwd_read_only",
                "limits",
                json!({"cwd": cwd, "hint": "add cwd to limits.write"}),
            ));
        }
    }
    // A stage on the PC (R57, R78, R79, R84): a reviewer's, or an author's whose work comes back as
    // one patch, with `limits` of `scratch` and `read_only` files of at most 1 MiB, and without
    // `resume`.
    if host {
        let regular =
            |p: &String| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() <= 1 << 20);
        let fits = {
            let paths = limits.read_only.iter().all(|(a, b)| a == b && regular(a));
            limits.write.is_empty() && limits.over.is_empty() && !limits.show && paths
        };
        let plain = fits && resume.is_none();
        let admitted =
            pc::admitted(runtime, role, plain) || pc::author_admitted(runtime, role, plain);
        require!(admitted => "invalid_input", "host");
    }
    for (i, a) in accounts.iter().enumerate() {
        admit(s, a, if i == 0 { "account" } else { "next_accounts" })?;
    }
    require!(runtime.account_named(&accounts[0]) => "invalid_input", "account");
    if at_cwd {
        s.directory(&cwd).map_err(|_| error("cwd_missing", "cwd"))?;
    }
    let bytes = s
        .read(&prompt)
        .map_err(|_| error("prompt_unreadable", "prompt"))?;
    require!(!bytes.is_empty() && bytes.len() as u64 <= LIMIT => "prompt_unreadable", "prompt");
    // Whole and before any effect: an argument cannot hold a NUL byte or more than its limit.
    let argument = String::from_utf8(bytes.clone()).ok();
    let argument = argument.filter(|a| a.len() <= ARGUMENT_MAX && !a.contains('\0'));
    require!(!runtime.prompt_argument() || argument.is_some() => "invalid_input", "prompt");
    let out_path = Path::new(&out);
    let name = out_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| error("invalid_input", "out"))?;
    // No run's answer path can be another run's derived file.
    let derived = [".run.json", ".stream.jsonl", ".err", ".ap-tmp"];
    require!(!derived.iter().any(|d| name.ends_with(d)) => "invalid_input", "out");
    let parent = out_path
        .parent()
        .and_then(|p| p.to_str())
        .ok_or_else(|| error("invalid_input", "out"))?;
    s.directory(parent)
        .map_err(|_| error("out_unwritable", "out"))?;
    require!(!out_path.is_dir() && out != prompt => "out_unwritable", "out");
    // A prompt that names the out file could make the session write the answer it is judged by.
    require!(!bytes.windows(name.len()).any(|w| w == name.as_bytes()) => "out_named_in_prompt", "prompt");
    // Every run has its own files: nothing of an earlier run is run over.
    let names = [
        &out,
        &record_path(&out),
        &format!("{out}.stream.jsonl"),
        &format!("{out}.err"),
        &format!("{out}.patch"),
    ];
    require!(names.iter().all(|n| std::fs::symlink_metadata(n).is_err()) => "out_exists", "out");
    {
        // The host's state for `limits`, before the policy step: nothing at the path, a parent
        // that is a directory with no link in its path (R2), the named paths (R11), and a `bwrap`
        // that answers (R3).
        let scratch = &limits.scratch;
        require!(std::fs::symlink_metadata(scratch).is_err() => "scratch_exists", "limits");
        let parent = Path::new(scratch).parent().is_some_and(|p| {
            // Resolved through every link, the parent is the path as written, component by
            // component: a repeated `/` or a `.` is no difference, a link anywhere is.
            let resolved = std::fs::canonicalize(p);
            resolved.is_ok_and(|r| r.is_dir() && r.components().eq(p.components()))
        });
        require!(parent => "scratch_parent_missing", "limits");
        let l = &limits;
        // The paths the request names exist: a directory (a `read_only` path may be a regular
        // file), with no link in its path (R11).
        let real = |p: &str, file: bool| {
            let at = Path::new(p);
            let kind = std::fs::metadata(at).is_ok_and(|m| m.is_dir() || (file && m.is_file()));
            let resolved = std::fs::canonicalize(at);
            kind && resolved.is_ok_and(|r| r.components().eq(at.components()))
        };
        if let Some((p, _)) = l.named_paths().find(|(p, file)| !real(p, *file)) {
            return Err(fail("invalid_input", "limits", json!({ "path": p })));
        }
        let probe = s.call(BWRAP, &args(&["--version"]), &Value::Null, 10_000);
        require!(probe.is_ok_and(|r| r.success) => "limits_unavailable", "limits");
    }
    let mut home = None;
    let earlier = match &resume {
        None => None,
        Some(file) => {
            let (rec, session, account, at) =
                resumed_record(s, file, runtime, &accounts, &cwd, role)?;
            home = at;
            Some((rec, (session, account, file.clone())))
        }
    };
    if at_cwd && earlier.is_none() && role == "implementer" {
        // Fails closed: only "not a repository" lets an implementer start without the check. Git
        // gets the fixed short list only: the request's `env` (a `GIT_DIR`) cannot skip it.
        let clean = self::base_env(s, &[]);
        let inside = git(s, &clean, &cwd, &["rev-parse", "--is-inside-work-tree"])
            .map_err(|f| worktree_unreadable_git(&f))?;
        if inside.success && inside.stdout == b"true\n" {
            let status = git(
                s,
                &clean,
                &cwd,
                &["status", "--porcelain", "--ignore-submodules=all"],
            )
            .map_err(|f| worktree_unreadable_git(&f))?;
            if !status.success {
                return Err(fail("worktree_unreadable", "cwd", json!("git_failed")));
            }
            require!(status.stdout.is_empty() => "worktree_dirty", "cwd");
        } else {
            let not_a_repository = !inside.success
                && String::from_utf8_lossy(&inside.bytes).contains("not a git repository");
            if !not_a_repository {
                return Err(fail("worktree_unreadable", "cwd", json!("git_failed")));
            }
        }
    }
    // An author with `host` (R84): its `cwd` is a Git worktree with nothing to commit, so that its
    // patch applies to the commit it was sent and a way back finds `cwd` as it was.
    let initial_head = if at_cwd && host && pc::author(role) {
        check_pc_author_worktree(s, &cwd, None)?
    } else {
        None
    };
    // A move names the resumed record's two paths: only strings that cannot steer the prompt, and
    // that do not name the out file (as `out_named_in_prompt` for the prompt itself).
    let moved = earlier.as_ref().and_then(|(rec, _)| {
        let fit = |k: &'static str| {
            let p = rec[k]["path"].as_str()?;
            (!p.contains(name) && !p.chars().any(char::is_control)).then_some(p)
        };
        let (p, a) = (fit("prompt")?, fit("answer")?);
        let work = if first_result(role) { "" } else { MOVED_WORK };
        // One pass: a path that holds the literal `{A}` stays as the record has it.
        let (head, rest) = MOVED.split_once("{P}")?;
        let (middle, tail) = rest.split_once("{A}")?;
        Some(format!("{head}{p}{middle}{a}{tail}{work}\n\n"))
    });
    let mut base_env = base_env(s, &env);
    base_env.extend(identity(runtime, (role, &model)));
    require!(s.units() => "systemd_absent", "host");
    // The host's policy is the last check of admission: after every refusal `ap run` had before it,
    // the checks of the host's state included, and before any effect. A resumed call's record
    // account is one of `accounts` (`resume_account_differs`).
    let policy = policy_for(s, host)?;
    if let Some(p) = &policy {
        p.admit(runtime, role, &model, &accounts)?;
    }
    let has_writable = if host {
        pc::author(role)
    } else {
        !limits.write.is_empty() || !limits.over.is_empty()
    };
    let mut front_end_note = None;
    let mut front_end_writers = Vec::new();
    let mut front_end_list = None;
    let mut front_end_trees = Vec::new();
    let mut argument = argument
        .filter(|_| runtime.prompt_argument())
        .unwrap_or_default();
    if let Some(fe) = policy.as_ref().and_then(|p| p.front_end.as_ref())
        && has_writable
        && !fe.writers.iter().any(|w| w == &model)
    {
        front_end_writers = fe.writers.clone();
        let clean = self::base_env(s, &[]);
        let mut note_paths = std::collections::BTreeSet::new();
        if host {
            let list = resolve_front_end_list(s, &clean, &cwd, &fe.paths)?;
            note_paths.extend(list.paths.iter().cloned());
            front_end_list = Some(list);
        } else {
            let mut writable: Vec<&str> = Vec::new();
            writable.extend(limits.write.iter().map(String::as_str));
            writable.extend(limits.over.iter().map(|(_, t)| t.as_str()));
            let mut candidates: Vec<String> = Vec::new();
            if writable.iter().any(|w| path_covers(w, &cwd)) {
                candidates.push(cwd.clone());
            }
            candidates.extend(writable.into_iter().map(str::to_owned));
            let mut seen_tops = std::collections::BTreeSet::new();
            for dir in candidates {
                if let Some(top) = git_toplevel(s, &clean, &dir)?
                    && seen_tops.insert(top.clone())
                {
                    let list = resolve_front_end_list(s, &clean, &top, &fe.paths)?;
                    note_paths.extend(list.paths.iter().cloned());
                    front_end_trees.push((top, list));
                }
            }
            if note_paths.is_empty() {
                note_paths.extend(fe.paths.iter().cloned());
            }
        }
        note_paths.insert(crate::policy::FRONT_END_LIST_PATH.to_owned());
        let joined = note_paths.into_iter().collect::<Vec<_>>().join(", ");
        let note = format!("Not yours: {joined}. If the work needs one of them, stop and say so.");
        if runtime.prompt_argument() {
            let combined_len = note.len() + 2 + argument.len();
            require!(combined_len <= ARGUMENT_MAX => "invalid_input", "prompt");
            argument = format!("{note}\n\n{argument}");
        }
        front_end_note = Some(note);
    }
    let pc = policy.as_ref().and_then(|p| p.pc.clone());
    let token_ceiling = policy.as_ref().and_then(|p| {
        let found = p.stage_tokens.iter().find(|(r, _)| r == role);
        found.map(|(_, n)| *n)
    });
    let token_before = earlier
        .as_ref()
        .and_then(|(_, (_, _, file))| spent(file))
        .map_or(0, |t| t.iter().sum());
    let pc_env: Vec<(String, String)> = if host {
        let mut all = env.clone();
        all.extend(
            identity(runtime, (role, &model))
                .into_iter()
                .filter(|(k, _)| k == "ONT_ROLE" || k == "ONT_AGENT"),
        );
        all
    } else {
        vec![]
    };
    Ok(Request {
        role: role.to_owned(),
        accounts,
        model,
        effort,
        cwd,
        prompt,
        prompt_sha256: digest(&bytes),
        out,
        timeout,
        expect_line,
        must_read: matches!(role, "implementer" | "fixer"),
        spent: match (runtime, &earlier) {
            (Runtime::Agy, Some((_, (_, _, file)))) => spent(file),
            (Runtime::Agy, None) | (Runtime::Claude | Runtime::Codex, _) => Some([0; 4]),
        },
        token_ceiling,
        token_before,
        resume: earlier.map(|(_, r)| r),
        moved,
        base_env,
        runtime,
        argument,
        home,
        key_accounts: policy
            .as_ref()
            .map(|p| p.key_accounts.clone())
            .unwrap_or_default(),
        batch_key_file: policy.as_ref().and_then(|p| p.batch_key_file.clone()),
        policy: policy.map(|p| (p.path, p.sha256)),
        intent,
        store,
        limits,
        pc,
        host,
        instruction_files,
        pc_env,
        place_wait_seconds,
        initial_head,
        front_end_note,
        front_end_writers,
        front_end_list,
        front_end_trees,
    })
}
/// Checks that `cwd` is a clean Git worktree for a PC author (R84) and, when `expected_head` is
/// given (after waiting for a place, R58), that `HEAD` has not moved. Returns the current `HEAD`.
fn check_pc_author_worktree(
    s: &mut impl System,
    cwd: &str,
    expected_head: Option<&str>,
) -> Result<Option<String>, Failure> {
    let clean = base_env(s, &[]);
    let inside = git(s, &clean, cwd, &["rev-parse", "--is-inside-work-tree"])
        .map_err(|f| worktree_unreadable_git(&f))?;
    if !(inside.success && inside.stdout == b"true\n") {
        let not_a_repository = inside.success
            || String::from_utf8_lossy(&inside.bytes).contains("not a git repository");
        require!(!not_a_repository => "invalid_input", "host");
        return Err(fail("worktree_unreadable", "cwd", json!("git_failed")));
    }
    let status = git(
        s,
        &clean,
        cwd,
        &["status", "--porcelain", "--ignore-submodules=all"],
    )
    .map_err(|f| worktree_unreadable_git(&f))?;
    if !status.success {
        return Err(fail("worktree_unreadable", "cwd", json!("git_failed")));
    }
    require!(status.stdout.is_empty() => "worktree_dirty", "cwd");
    let head = git(
        s,
        &clean,
        cwd,
        &["rev-parse", "-q", "--verify", "HEAD^{commit}"],
    )
    .ok()
    .filter(|r| r.success)
    .and_then(|r| crate::check::line(r.stdout));
    if let Some(want) = expected_head
        && head.as_deref() != Some(want)
    {
        return Err(fail(
            "worktree_dirty",
            "cwd",
            json!({"hint": "HEAD changed while waiting for a place on the pc"}),
        ));
    }
    Ok(head)
}
/// The checks of admission on a resumed record (`specs/ap/run.md` R10, `specs/ap/run-limits.md` R14), in
/// their order: the record, its runtime, its session and account, its `cwd`, its role, the end of its
/// unit, and the home its session continues in. The record, its session and account, and for `agy`
/// the home of the record.
fn resumed_record(
    s: &mut impl System,
    file: &str,
    runtime: Runtime,
    accounts: &[String],
    cwd: &str,
    role: &str,
) -> Result<(Value, String, String, Option<String>), Failure> {
    let rec: Value = std::fs::read(file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(|| error("resume_record_missing", "resume"))?;
    let missing = |_| error("resume_record_missing", "resume");
    require!(Runtime::of(rec.get("runtime")) == Some(runtime) => "resume_runtime_differs", "runtime");
    require!(runtime != Runtime::Codex => "invalid_input", "resume");
    let (session, account) = (
        text(&rec, "session").map_err(missing)?,
        text(&rec, "account").map_err(missing)?,
    );
    // A CLI takes the session as an argument of its own: never one it reads as a flag.
    require!(!session.starts_with('-') => "resume_record_missing", "resume");
    require!(accounts.iter().any(|a| a == account) => "resume_account_differs", "account");
    require!(rec["cwd"] == cwd => "resume_cwd_differs", "cwd");
    let fixes = role == "fixer" && (rec["role"] == "implementer" || rec["role"] == "fixer");
    require!(rec["role"] == role || fixes => "resume_role_differs", "role");
    // Whatever the record says (`failed` with `unmet: stop` too): nothing of its unit may live.
    if let Some(unit) = rec["unit"].as_str() {
        require!(ended(s, unit) => "run_still_active", "resume");
    }
    // A session continues in its home, which a session that ran without one (before `limits` was
    // required) has not (`specs/ap/run-limits.md` R14).
    if runtime == Runtime::Claude {
        require!(session_home(account, session).is_some() => "invalid_input", "resume");
    }
    let home = match runtime {
        Runtime::Agy => {
            Some(resumed_home(&rec, account).ok_or_else(|| error("invalid_input", "resume"))?)
        }
        Runtime::Claude | Runtime::Codex => None,
    };
    let (session, account) = (session.to_owned(), account.to_owned());
    Ok((rec, session, account, home))
}
/// The `home` of an `agy` record that a resume runs in: a directory under `<account>/homes` (links
/// and `..` resolved), the `homes` directory itself excluded. None otherwise.
fn resumed_home(record: &Value, account: &str) -> Option<String> {
    let named = record["home"].as_str()?;
    let home = std::fs::canonicalize(named).ok()?;
    let homes = std::fs::canonicalize(Path::new(account).join("homes")).ok()?;
    (home.is_dir() && home.starts_with(&homes) && home != homes).then(|| named.to_owned())
}
/// The home of a session of a stage with `limits`, `<account>/homes/<session>`, when it is an existing
/// directory below `<account>/homes` (links and `..` resolved), `homes` itself excluded
/// (`specs/ap/run-limits.md` R14). None otherwise.
fn session_home(account: &str, session: &str) -> Option<PathBuf> {
    let homes = Path::new(account).join("homes");
    let named = homes.join(session);
    let home = std::fs::canonicalize(&named).ok()?;
    let homes = std::fs::canonicalize(homes).ok()?;
    (home.is_dir() && home.starts_with(&homes) && home != homes).then_some(named)
}
/// A new session's home under `limits`: `<account>/homes` when it is absent, then the home by one
/// `mkdir` that fails when the name exists, each with mode 0700 (`specs/ap/run-limits.md` R14).
fn make_stage_home(home: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let mut dirs = std::fs::DirBuilder::new();
    dirs.mode(0o700);
    if let Some(homes) = home.parent() {
        match dirs.create(homes) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
            _ => (),
        }
    }
    dirs.create(home)
}
/// The cache directories directly below a Claude stage's home that the CLI fetches anew and
/// `ap run` removes after the launch's scope has ended (`specs/ap/run-limits.md` R24).
const STAGE_CACHE_DIRS: [&str; 2] = ["plugins", "skills"];

/// Decodes `/proc/self/mountinfo` octal escapes (`\ooo`) into raw bytes.
fn unescape_mountinfo(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4].iter().all(|b| matches!(b, b'0'..=b'7'))
        {
            let mut v = 0u32;
            for &b in &bytes[i + 1..i + 4] {
                v = v * 8 + u32::from(b - b'0');
            }
            if let Ok(byte) = u8::try_from(v) {
                out.push(byte);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// Whether `path` (an existing non-symlink directory) is a mount point on this host: either its
/// device differs from its parent's or its canonical path appears in `/proc/self/mountinfo`.
fn is_mount_point(
    path: &Path,
    meta: &std::fs::Metadata,
    parent_meta: &std::fs::Metadata,
) -> std::io::Result<bool> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    if meta.dev() != parent_meta.dev() {
        return Ok(true);
    }
    let target = std::fs::canonicalize(path)?;
    let target_bytes = target.as_os_str().as_bytes();
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo")?;
    Ok(mountinfo.lines().any(|line| {
        line.split(' ')
            .nth(4)
            .is_some_and(|mp| unescape_mountinfo(mp) == target_bytes)
    }))
}

/// Removes `plugins` and `skills` directly below a finished Claude stage's home
/// `<account>/homes/<session>`, and nothing else (`specs/ap/run-limits.md` R24). Called only
/// after `stop` confirmed the scope is no longer active. Never follows links, never empties a
/// mount point, and never changes the launch's outcome or exit; any failure writes one line on
/// standard error.
fn remove_stage_caches(account: &str, session: &str, home: &Path) {
    let mut comps = Path::new(session).components();
    if !matches!(
        (comps.next(), comps.next()),
        (Some(std::path::Component::Normal(_)), None)
    ) {
        return;
    }
    if home != Path::new(account).join("homes").join(session) {
        return;
    }
    let home_meta = match std::fs::symlink_metadata(home) {
        Ok(m) if m.file_type().is_dir() => m,
        Ok(_) => return,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            eprintln!("ap run: home cleanup {}: {e}", home.display());
            return;
        }
    };
    if session_home(account, session).is_none() {
        return;
    }
    for name in STAGE_CACHE_DIRS {
        let path = home.join(name);
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_dir() => m,
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                eprintln!("ap run: home cleanup {}: {e}", path.display());
                continue;
            }
        };
        match is_mount_point(&path, &meta, &home_meta) {
            Ok(true) => continue,
            Ok(false) => (),
            Err(e) => {
                eprintln!("ap run: home cleanup {}: {e}", path.display());
                continue;
            }
        }
        if let Err(e) = std::fs::remove_dir_all(&path) {
            eprintln!("ap run: home cleanup {}: {e}", path.display());
        }
    }
}
/// The names of a home that the binds of R5 cover: `.credentials.json` and `CLAUDE.md` must be
/// absent or a regular file (no link), and `skills` absent or a regular directory (no link), read
/// without following one (`specs/ap/run-limits.md` R15).
fn plain_names(home: &Path) -> bool {
    let files_ok = [CREDENTIALS, "CLAUDE.md"].iter().all(|name| {
        match std::fs::symlink_metadata(home.join(name)) {
            Ok(m) => m.file_type().is_file(),
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        }
    });
    let skills_ok = match std::fs::symlink_metadata(home.join("skills")) {
        Ok(m) => m.file_type().is_dir(),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    };
    files_ok && skills_ok
}
/// The `bwrap` words of the home of a launch on `account` (`specs/ap/run-limits.md` R5): each
/// account of the request hidden by an empty directory, the home bound, with a sign-in the derived
/// file over its `.credentials.json`, the account's `CLAUDE.md` when it is a regular file (a link
/// followed), the host's `<passwd_home>/.agents/skills` read-only at `<home>/skills` when it is a
/// directory (`lead-stage-limits-hide-skills`), and each account read-only.
fn home_words(
    accounts: &[String],
    account: &str,
    home: &Path,
    passwd_home: &str,
    signed: bool,
) -> Vec<String> {
    let mut once: Vec<&str> = vec![];
    for a in accounts {
        if !once.contains(&a.as_str()) {
            once.push(a);
        }
    }
    let at = |name: &str| home.join(name).to_string_lossy().into_owned();
    let home_text = home.to_string_lossy();
    let mut words = vec![];
    for a in &once {
        words.extend(args(&["--tmpfs", a]));
    }
    words.extend(args(&["--bind", &home_text, &home_text]));
    if signed {
        let derived = sign_in_path(home);
        words.extend(args(&["--ro-bind", &derived, &at(CREDENTIALS)]));
    }
    let md = Path::new(account).join("CLAUDE.md");
    if std::fs::metadata(&md).is_ok_and(|m| m.is_file()) {
        words.extend(args(&[
            "--ro-bind",
            &md.to_string_lossy(),
            &at("CLAUDE.md"),
        ]));
    }
    let skills = Path::new(passwd_home).join(".agents/skills");
    if std::fs::metadata(&skills).is_ok_and(|m| m.is_dir()) {
        words.extend(args(&["--ro-bind", &lossy(&skills), &at("skills")]));
    }
    for a in &once {
        words.extend(args(&["--remount-ro", a]));
    }
    words
}
/// The `bwrap` words of the home of an `agy` launch (`specs/ap/run-limits.md` R5, R14): the account
/// an empty directory, then `<account>/.gemini/AGENTS.md` and `<account>/.gemini/GEMINI.md`
/// read-only when each is a regular file (a link followed; never binding `<account>/.gemini` as a
/// whole or any raw host `/root/.gemini` symlink target), the launch's home writable (so no
/// sibling home under `<account>/homes` is seen), the derived scoped token (without
/// `refresh_token`) bound read-only over `<home>/.gemini/antigravity-cli/antigravity-oauth-token`,
/// the host's `<passwd_home>/.agents/skills` bound read-only at `<home>/.gemini/config/skills`
/// when present, and the account read-only.
fn agy_home_words(account: &str, home: &Path, passwd_home: &str, derived: &str) -> Vec<String> {
    let gemini = Path::new(account).join(".gemini");
    let home_text = lossy(home);
    let mut words = args(&["--tmpfs", account]);
    for name in ["AGENTS.md", "GEMINI.md"] {
        let md = gemini.join(name);
        if std::fs::metadata(&md).is_ok_and(|m| m.is_file()) {
            let md_text = lossy(&md);
            words.extend(args(&["--ro-bind", &md_text, &md_text]));
        }
    }
    words.extend(args(&["--bind", &home_text, &home_text]));
    let token_dst = lossy(&home.join(".gemini").join(AGY_TOKEN));
    words.extend(args(&["--ro-bind", derived, &token_dst]));
    let skills = Path::new(passwd_home).join(".agents/skills");
    if std::fs::metadata(&skills).is_ok_and(|m| m.is_dir()) {
        let dst = lossy(&home.join(".gemini/config/skills"));
        words.extend(args(&["--ro-bind", &lossy(&skills), &dst]));
    }
    words.extend(args(&["--remount-ro", account]));
    words
}
/// The `bwrap` words of the home of a Codex launch (`specs/ap/run.md` R67): the account as an
/// empty directory, the launch's home writable, the derived `auth.json` (without `refresh_token`)
/// bound read-only at `<home>/auth.json`, and the account read-only.
fn codex_home_words(account: &str, home: &Path, derived: &str) -> Vec<String> {
    let home_text = lossy(home);
    let auth_dst = lossy(&home.join("auth.json"));
    args(&[
        "--tmpfs",
        account,
        "--bind",
        &home_text,
        &home_text,
        "--ro-bind",
        derived,
        &auth_dst,
        "--remount-ro",
        account,
    ])
}
/// The derived auth file path of a Codex launch: `<home>.codex-auth` (`specs/ap/run.md` R67).
fn codex_sign_in_path(home: &Path) -> String {
    format!("{}.codex-auth", home.to_string_lossy())
}
/// Creates the empty regular mountpoint `<home>/auth.json` (mode 0600, exclusive) for the
/// read-only bind of the derived Codex auth file (`specs/ap/run.md` R67).
fn create_codex_auth_mount(home: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(OWNER_ONLY)
        .open(home.join("auth.json"))?;
    Ok(())
}
/// Derives a scoped Codex `auth.json` without any usable refresh token. The CLI requires
/// `tokens.refresh_token` to be present as a string even when it uses only the access token.
fn derive_codex(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() > SIGN_IN_MAX {
        return None;
    }
    let mut v: Value = serde_json::from_slice(bytes).ok()?;
    let obj = v.as_object_mut()?;
    obj.remove("refresh_token");
    if let Some(tokens) = obj.get_mut("tokens").and_then(Value::as_object_mut) {
        tokens.insert("refresh_token".into(), json!(""));
    }
    serde_json::to_vec(&v).ok()
}
/// The derived scoped token path of an `agy` launch under `limits`: `<home>.agy-token`.
fn agy_sign_in_path(home: &Path) -> String {
    format!("{}.agy-token", home.to_string_lossy())
}
/// Derives a scoped `agy` OAuth token file by stripping `refresh_token` from JSON payloads
/// (top-level and inside `token`) while preserving `access_token` and metadata; non-JSON fixtures
/// within `SIGN_IN_MAX` are preserved as-is. Returns None when larger than `SIGN_IN_MAX`.
fn derive_agy(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() > SIGN_IN_MAX {
        return None;
    }
    if let Ok(mut v) = serde_json::from_slice::<Value>(bytes)
        && let Some(obj) = v.as_object_mut()
    {
        obj.remove("refresh_token");
        if let Some(tok) = obj.get_mut("token").and_then(Value::as_object_mut) {
            tok.remove("refresh_token");
        }
        return serde_json::to_vec(&v).ok();
    }
    Some(bytes.to_vec())
}
/// The suffix of the renewal home of an `agy` launch, `<home>.renew`, a sibling of the home under
/// `<account>/homes` (`specs/ap/run-limits.md` R21 (c)).
const AGY_RENEW_SUFFIX: &str = ".renew";
/// The end written into the renewal home's copy of the account's token, so that the CLI must
/// refresh it (`specs/ap/run-limits.md` R21 (c)).
const AGY_PAST_END: &str = "2000-01-01T00:00:00Z";
/// The bound of the call `agy --print /usage` that renews the copy, in milliseconds
/// (`specs/ap/run-limits.md` R21 (d)).
const AGY_RENEW_MS: u64 = 60_000;
/// Parses an RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS`, optional `.` and 1 to 9 digits, then `Z`
/// or `+HH:MM`/`-HH:MM` with hours to 23 and minutes to 59) into whole seconds since the Unix
/// epoch (`1970-01-01T00:00:00Z`), dropping any fraction and applying the offset; `None` for any
/// other text.
pub fn parse_rfc3339(t: &str) -> Option<u64> {
    if t.len() < 20 || !t.is_char_boundary(19) {
        return None;
    }
    let (head, mut rest) = t.split_at(19);
    if let Some(after) = rest.strip_prefix('.') {
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if !(1..=9).contains(&digits) {
            return None;
        }
        rest = &after[digits..];
    }
    let offset: i64 = match rest.as_bytes() {
        [b'Z'] => 0,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2]
            if [h1, h2, m1, m2].iter().all(|c| c.is_ascii_digit()) =>
        {
            let h = i64::from((h1 - b'0') * 10 + (h2 - b'0'));
            let m = i64::from((m1 - b'0') * 10 + (m2 - b'0'));
            if h > 23 || m > 59 {
                return None;
            }
            let secs = h * 3_600 + m * 60;
            if *sign == b'+' { secs } else { -secs }
        }
        _ => return None,
    };
    let local = crate::watch::epoch(&format!("{head}Z"))?;
    u64::try_from(i64::try_from(local).ok()? - offset).ok()
}
/// Whole seconds from a run record's RFC 3339 `start` to its `end`, or to `close_at` (for an
/// orphan close whose record has no `end`, an upper bound), clamped to 0 if `end` precedes
/// `start`; `None` when `start` is absent or malformed, `end` is non-null and malformed, or
/// neither `end` nor `close_at` is available (`specs/ap/run-object.md` R9, R14).
pub(crate) fn duration_seconds(rec: &Value, close_at: Option<SystemTime>) -> Option<i64> {
    let start = rec["start"].as_str().and_then(parse_rfc3339)?;
    let end = match rec.get("end") {
        None | Some(Value::Null) => close_at?.duration_since(UNIX_EPOCH).ok()?.as_secs(),
        Some(v) => v.as_str().and_then(parse_rfc3339)?,
    };
    i64::try_from(end.saturating_sub(start)).ok()
}
/// The end of an `agy` token (`specs/ap/run-limits.md` R21 (a)): the whole seconds since 1970 of a
/// string `YYYY-MM-DDTHH:MM:SS`, optionally `.` and 1 to 9 digits, then `Z` or `+HH:MM`/`-HH:MM`
/// (hours to 23, minutes to 59), the fraction dropped and the offset applied; None for any other
/// value.
fn agy_end(v: &Value) -> Option<u64> {
    v.as_str().and_then(parse_rfc3339)
}
/// Where the end of an `agy` token object is (`specs/ap/run-limits.md` R21 (a)): `token.expiry`
/// when `token` is an object that holds `expiry`, else the top-level `expiry`.
fn agy_end_pointer(v: &Value) -> Option<&'static str> {
    let obj = v.as_object()?;
    let inner = obj.get("token").and_then(Value::as_object);
    if inner.is_some_and(|t| t.contains_key("expiry")) {
        Some("/token/expiry")
    } else if obj.contains_key("expiry") {
        Some("/expiry")
    } else {
        None
    }
}
/// An `agy` token of at most `SIGN_IN_MAX` bytes that is one JSON object with an end: the object,
/// where its end is, and the end (`specs/ap/run-limits.md` R21 (a)).
fn agy_token_end(bytes: &[u8]) -> Option<(Value, &'static str, u64)> {
    if bytes.len() > SIGN_IN_MAX {
        return None;
    }
    let v: Value = serde_json::from_slice(bytes).ok()?;
    let at = agy_end_pointer(&v)?;
    let end = agy_end(v.pointer(at)?)?;
    Some((v, at, end))
}
/// The text of the renewal home's copy (`specs/ap/run-limits.md` R21 (c)): the account's object
/// with only its end replaced by `AGY_PAST_END`.
fn agy_renewal_copy(mut v: Value, at: &str) -> Option<Vec<u8>> {
    *v.pointer_mut(at)? = Value::String(AGY_PAST_END.to_owned());
    serde_json::to_vec(&v).ok()
}
/// The access token of an `agy` token object, when it is a nonempty string: `token.access_token`
/// when `token` is an object that holds `access_token`, else the top-level `access_token`.
fn agy_access(v: &Value) -> Option<&str> {
    let inner = v.get("token").and_then(Value::as_object);
    let at = if inner.is_some_and(|t| t.contains_key("access_token")) {
        "/token/access_token"
    } else {
        "/access_token"
    };
    v.pointer(at)?.as_str().filter(|a| !a.is_empty())
}
/// Removes what is at `path` without following a link: a directory recursively, anything else by
/// unlink; nothing there is no error.
fn remove_entry(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}
/// Makes the renewal home `r` (`specs/ap/run-limits.md` R21 (c)): what a killed call left at its
/// name removed, then `r`, `r/.gemini` and `r/.gemini/antigravity-cli` each by one `mkdir` with
/// mode 0700, and the copy `copy` created anew with mode 0600; nothing else.
fn make_renewal_home(r: &Path, copy: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    remove_entry(r)?;
    let mut dirs = std::fs::DirBuilder::new();
    dirs.mode(0o700);
    for d in [
        r.to_path_buf(),
        r.join(".gemini"),
        r.join(".gemini/antigravity-cli"),
    ] {
        dirs.create(d)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(OWNER_ONLY)
        .open(r.join(".gemini").join(AGY_TOKEN))?;
    file.write_all(copy)
}
/// The seconds since 1970 of the port's wall clock.
fn wall_secs(s: &impl System) -> u64 {
    s.wall()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
/// The renewal of an `agy` launch's token (`specs/ap/run-limits.md` R21): when the account's token
/// `bytes` ends within the launch's bound `bound` (seconds) plus `GRACE`, the CLI outside the limits
/// refreshes a copy of it in the renewal home `<home>.renew`, which is removed again. Returns the
/// bytes to derive the stage's token from (the renewed copy, else the account's as read) and
/// whether a due renewal failed to produce a newer valid token (`specs/ap/run.md` R93). The
/// account's file is never written; the call's exit and output are not read.
fn agy_renewal(s: &mut impl System, home: &Path, bytes: Vec<u8>, bound: u64) -> (Vec<u8>, bool) {
    let Some((v, at, end)) = agy_token_end(&bytes) else {
        return (bytes, false);
    };
    if end > wall_secs(s).saturating_add(bound).saturating_add(GRACE) {
        return (bytes, false);
    }
    let Some(copy) = agy_renewal_copy(v, at) else {
        return (bytes, true);
    };
    let r = PathBuf::from(format!("{}{AGY_RENEW_SUFFIX}", home.to_string_lossy()));
    let renewed = if make_renewal_home(&r, &copy).is_ok() {
        let mut words = vec!["-i".to_owned()];
        let kept = base_env(s, &[("HOME".to_owned(), lossy(&r))]);
        words.extend(kept.into_iter().map(|(k, v)| format!("{k}={v}")));
        words.push("AGY_CLI_DISABLE_AUTO_UPDATE=1".to_owned());
        words.extend(args(&["agy", "--print", "/usage"]));
        let _ = s.call("env", &words, &Value::Null, AGY_RENEW_MS);
        let made = s.read(&lossy(&r.join(".gemini").join(AGY_TOKEN))).ok();
        made.filter(|b| {
            agy_token_end(b).is_some_and(|(v, _, new)| {
                new > wall_secs(s) && new > end && agy_access(&v).is_some()
            })
        })
    } else {
        None
    };
    let _ = remove_entry(&r);
    match renewed {
        Some(newer) => (newer, false),
        None => (bytes, true),
    }
}
/// Prepares `<home>/.gemini/antigravity-cli/antigravity-oauth-token` as a regular file (never a
/// symlink pointing to host `/root/.gemini`) and `<home>/.gemini/config` when needed, so `bwrap`
/// mounts the derived token and RO skills cleanly without following symlinks outside `<home>`.
fn prepare_agy_limited_home(home: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let mut dirs = std::fs::DirBuilder::new();
    dirs.mode(0o700);
    for rel in [".gemini", ".gemini/antigravity-cli", ".gemini/config"] {
        let d = home.join(rel);
        match std::fs::symlink_metadata(&d) {
            Ok(m) if m.file_type().is_dir() => (),
            Ok(_) => return Err(std::io::ErrorKind::InvalidInput.into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => dirs.create(&d)?,
            Err(e) => return Err(e),
        }
    }
    let dst = home.join(".gemini").join(AGY_TOKEN);
    match std::fs::symlink_metadata(&dst) {
        Ok(m) if m.file_type().is_symlink() => {
            std::fs::remove_file(&dst)?;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(OWNER_ONLY)
                .open(&dst)?;
        }
        Ok(m) if m.file_type().is_file() => (),
        Ok(_) => return Err(std::io::ErrorKind::InvalidInput.into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(OWNER_ONLY)
                .open(&dst)?;
        }
        Err(e) => return Err(e),
    }
    let skills = home.join(".gemini/config/skills");
    match std::fs::symlink_metadata(&skills) {
        Ok(m) if m.file_type().is_dir() => (),
        Ok(_) => return Err(std::io::ErrorKind::InvalidInput.into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    Ok(())
}
/// The token of an `agy` account, below its `.gemini` (`specs/ap/run.md` R47).
pub(crate) const AGY_TOKEN: &str = "antigravity-cli/antigravity-oauth-token";
/// The name of an account's sign-in, and of the derived file in a home.
const CREDENTIALS: &str = ".credentials.json";
/// The largest sign-in `ap run` derives from (`specs/ap/run-limits.md` R15).
const SIGN_IN_MAX: usize = 65_536;
/// A derived sign-in is padded with spaces to a multiple of this.
const SIGN_IN_BLOCK: usize = 4_096;
/// A reading of the sign-in while a launch runs is due this long after the last one.
const READING: Duration = Duration::from_secs(30);
/// A reading of a launch's CPU is due this long after the last one, for every launch (R64).
const CPU_READING: Duration = Duration::from_secs(30);
/// The CPU counters of a launch's scope (R64): `unit` is the scope's name, `ap-run-<uuid>.scope`.
fn cpu_stat(unit: &str) -> String {
    format!("/sys/fs/cgroup/{SLICE}/{unit}/cpu.stat")
}
/// The CPU seconds `cpu.stat` holds: its first line whose first word is `usage_usec`, with exactly
/// one more word, a `u64` of microseconds; None for any other content (R64).
fn usage_seconds(bytes: &[u8]) -> Option<f64> {
    let text = std::str::from_utf8(bytes).ok()?;
    let line = text
        .lines()
        .find(|l| l.split_whitespace().next() == Some("usage_usec"))?;
    let mut words = line.split_whitespace().skip(1);
    let usec: u64 = words.next()?.parse().ok()?;
    if words.next().is_some() {
        return None;
    }
    Some(usec as f64 / 1_000_000.0)
}
/// The record's `cpu_seconds`: the sum of the numbers its entries hold, null when none holds one
/// (R64).
fn cpu_sum(attempts: &Value) -> Value {
    let numbers: Vec<f64> = attempts
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["cpu_seconds"].as_f64())
        .collect();
    match numbers.is_empty() {
        true => Value::Null,
        false => json!(numbers.iter().sum::<f64>()),
    }
}
/// One reading of the launch's CPU (R64): a number sets the launch's entry and the record's sum;
/// anything else changes nothing.
fn read_cpu(s: &impl System, unit: &str, record: &mut Value, at: usize) {
    if let Some(x) = s.read(&cpu_stat(unit)).ok().and_then(|b| usage_seconds(&b)) {
        record["attempts"][at]["cpu_seconds"] = json!(x);
        record["cpu_seconds"] = cpu_sum(&record["attempts"]);
    }
}
/// At most one call of `claude auth status` for one account in this long.
const RENEWAL_GAP: Duration = Duration::from_secs(60);
/// An end this near (in milliseconds), or past, has the CLI outside `limits` renew the sign-in.
const NEAR_END_MS: f64 = 210_000.0;
/// The derived sign-in of a home: `<account>/homes/<session>.sign-in`.
fn sign_in_path(home: &Path) -> String {
    format!("{}.sign-in", home.to_string_lossy())
}
/// The derived text of a sign-in: one JSON object of at most 65,536 bytes whose `claudeAiOauth` is
/// an object with a nonempty string `accessToken`, without `refreshToken` and
/// `refreshTokenExpiresAt`, padded with spaces to the least multiple of 4,096 bytes that holds it.
/// None for any other content (`specs/ap/run-limits.md` R15).
fn derive(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() > SIGN_IN_MAX {
        return None;
    }
    let mut v: Value = serde_json::from_slice(bytes).ok()?;
    let oauth = v
        .as_object_mut()?
        .get_mut("claudeAiOauth")?
        .as_object_mut()?;
    let token = oauth.get("accessToken").and_then(Value::as_str);
    if token.is_none_or(str::is_empty) {
        return None;
    }
    oauth.remove("refreshToken");
    oauth.remove("refreshTokenExpiresAt");
    let mut text = serde_json::to_vec(&v).ok()?;
    text.resize(text.len().div_ceil(SIGN_IN_BLOCK) * SIGN_IN_BLOCK, b' ');
    Some(text)
}
/// What one reading of an account's sign-in gives.
enum Reading {
    /// The account has no sign-in.
    Absent,
    /// The derived text.
    Derived(Vec<u8>),
    /// A sign-in of another form, or one that cannot be read.
    Unfit,
}
/// When `claude auth status` ran last for each account in this call of `ap run`.
#[derive(Default)]
struct Renewed(Vec<(String, Instant)>);
/// One reading of the account's sign-in through the port (`specs/ap/run-limits.md` R15): when its
/// `expiresAt` is near or past, and no call ran for the account in the last 60 seconds, first the
/// CLI outside `limits` is asked for its status, which renews it; its answer is not read.
fn reading(s: &mut impl System, account: &str, renewed: &mut Renewed) -> Reading {
    let path = Path::new(account).join(CREDENTIALS);
    let path = path.to_string_lossy().into_owned();
    let mut bytes = read_sign_in(s, &path);
    let near = |b: &[u8], wall: SystemTime| {
        let v: Option<Value> = (b.len() <= SIGN_IN_MAX)
            .then(|| serde_json::from_slice(b).ok())
            .flatten();
        let end = v.and_then(|v| v["claudeAiOauth"]["expiresAt"].as_f64());
        let now = wall.duration_since(UNIX_EPOCH).unwrap_or_default();
        end.is_some_and(|end| end - now.as_millis() as f64 <= NEAR_END_MS)
    };
    let due = matches!(&bytes, Ok(Some(b)) if near(b, s.wall()));
    let last = renewed
        .0
        .iter()
        .find(|(a, _)| a == account)
        .map(|(_, t)| *t);
    if due && last.is_none_or(|t| s.now().duration_since(t) >= RENEWAL_GAP) {
        renewed.0.retain(|(a, _)| a != account);
        renewed.0.push((account.to_owned(), s.now()));
        let mut words = vec!["-i".to_owned()];
        let kept = base_env(s, &[])
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"));
        words.extend(kept);
        words.push(format!("CLAUDE_CONFIG_DIR={account}"));
        words.extend(args(&["claude", "auth", "status"]));
        let _ = s.call("env", &words, &Value::Null, 30_000);
        bytes = read_sign_in(s, &path);
    }
    match bytes {
        Ok(None) => Reading::Absent,
        Ok(Some(b)) => derive(&b).map_or(Reading::Unfit, Reading::Derived),
        Err(()) => Reading::Unfit,
    }
}
/// The account's sign-in as it is now, through the port: None when there is none, Err when it
/// cannot be read.
fn read_sign_in(s: &impl System, path: &str) -> Result<Option<Vec<u8>>, ()> {
    match s.read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}
/// The derived sign-in of a running launch: its path, the open file, the text it holds and when it
/// was last read. Dropped, it is removed (`specs/ap/run-limits.md` R15).
struct SignIn {
    path: String,
    file: File,
    text: Vec<u8>,
    last: Instant,
}
impl SignIn {
    /// Creates the file anew, mode 0600, after removing a file a killed call left at its name.
    fn create(path: String, text: Vec<u8>, last: Instant) -> std::io::Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let _ = std::fs::remove_file(&path);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(OWNER_ONLY)
            .open(&path)?;
        let mut sign = Self {
            path,
            file,
            text: vec![],
            last,
        };
        sign.file.write_all(&text)?;
        sign.text = text;
        Ok(sign)
    }
    /// Rewrites the file in place when `text` differs: the same inode, one write of the whole text
    /// from the first byte, the length set only when it differs.
    fn rewrite(&mut self, text: Vec<u8>) {
        if text == self.text || self.file.write_all_at(&text, 0).is_err() {
            return;
        }
        if text.len() != self.text.len() {
            let _ = self.file.set_len(text.len() as u64);
        }
        self.text = text;
    }
}
impl Drop for SignIn {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
/// A fresh `agy` stage's home: a new directory (mode 0700) under `<account>/homes` that holds
/// links to `AGENTS.md` and `GEMINI.md` (`prepare_agy_limited_home` creates a regular mountpoint
/// over which `bwrap` binds the derived token without `refresh_token`).
fn make_home(account: &str, home: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, symlink};
    let mut dirs = std::fs::DirBuilder::new();
    dirs.mode(0o700);
    if let Some(homes) = home.parent() {
        match dirs.create(homes) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
            _ => (),
        }
    }
    for dir in ["", ".gemini", ".gemini/antigravity-cli"] {
        dirs.create(home.join(dir))?;
    }
    let (from, to) = (Path::new(account).join(".gemini"), home.join(".gemini"));
    for link in ["AGENTS.md", "GEMINI.md"] {
        symlink(from.join(link), to.join(link))?;
    }
    Ok(())
}
const TOKENS: [&str; 4] = ["input", "output", "cache_read", "cache_creation"];
/// The tokens of an `agy` conversation up to the end of the run of `file`: that record's and those of
/// every record it resumes (the CLI reports the thread's usage, a record its own part). None when
/// the chain cannot be followed to its end: a record that cannot be read, a record met twice, or
/// more than 256 records.
fn spent(file: &str) -> Option<[u64; 4]> {
    let (mut sum, mut next, mut met) = ([0; 4], file.to_owned(), vec![]);
    while met.len() < 256 && !met.contains(&next) {
        let rec: Value = serde_json::from_slice(&std::fs::read(&next).ok()?).ok()?;
        for (s, k) in sum.iter_mut().zip(TOKENS) {
            *s += rec["tokens"][k].as_u64().unwrap_or(0);
        }
        met.push(next);
        match &rec["resumes"] {
            Value::Null => return Some(sum),
            v => next = v.as_str()?.to_owned(),
        }
    }
    None
}

/// UTC RFC 3339 to the second.
pub(crate) fn stamp(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    // Days since 1970-01-01 to the civil date (proleptic Gregorian).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60
    )
}
/// `*` matches any run of characters; every other character matches itself.
pub(crate) fn glob(pattern: &str, line: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), line.chars().collect());
    let (mut i, mut j, mut star, mut mark) = (0, 0, None, 0);
    while j < t.len() {
        if i < p.len() && p[i] == '*' {
            star = Some(i);
            mark = j;
            i += 1;
        } else if i < p.len() && p[i] == t[j] {
            i += 1;
            j += 1;
        } else if let Some(at) = star {
            i = at + 1;
            mark += 1;
            j = mark;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}
/// Writes through a temporary name and a rename: a reader never sees half a file.
/// The temporary name is unique per write and created exclusively, so it is never a file of
/// another run (whose `out` may be any name).
pub(crate) fn write(path: &str, bytes: &[u8]) -> Result<(), Failure> {
    write_with(path, bytes, None, false)
}
#[cfg(test)]
type RecordHook = Box<dyn FnMut(&str, &Path) -> std::io::Result<()>>;
#[cfg(test)]
std::thread_local! {
    static RECORD_HOOK: std::cell::RefCell<Option<RecordHook>> =
        const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
fn record_check(kind: &str, path: &Path) -> std::io::Result<()> {
    RECORD_HOOK
        .with(|h| h.borrow_mut().as_mut().map(|cb| cb(kind, path)))
        .unwrap_or(Ok(()))
}
#[cfg(not(test))]
fn record_check(_kind: &str, _path: &Path) -> std::io::Result<()> {
    Ok(())
}
#[cfg(test)]
fn record_sync_file(path: &Path, f: &File) -> std::io::Result<()> {
    record_check("sync_file", path)?;
    f.sync_all()
}
#[cfg(not(test))]
fn record_sync_file(_path: &Path, f: &File) -> std::io::Result<()> {
    f.sync_all()
}
#[cfg(test)]
fn record_sync_dir(path: &Path) -> std::io::Result<()> {
    record_check("sync_dir", path)?;
    sync_parent(path)
}
#[cfg(not(test))]
fn record_sync_dir(path: &Path) -> std::io::Result<()> {
    sync_parent(path)
}
/// Snapshot of a regular file's timestamps, size and inode for dead-record checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    pub(crate) mtime_sec: i64,
    pub(crate) mtime_nsec: i64,
    pub(crate) size: u64,
    pub(crate) ino: u64,
}
impl FileStamp {
    pub(crate) fn from_meta(m: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            mtime_sec: m.mtime(),
            mtime_nsec: m.mtime_nsec(),
            size: m.len(),
            ino: m.ino(),
        }
    }
    fn same_time_and_size(self, other: Self) -> bool {
        self.mtime_sec == other.mtime_sec
            && self.mtime_nsec == other.mtime_nsec
            && self.size == other.size
    }
    fn mtime(self) -> SystemTime {
        let nsec = self.mtime_nsec.clamp(0, 999_999_999) as u32;
        if self.mtime_sec >= 0 {
            UNIX_EPOCH + Duration::new(self.mtime_sec as u64, nsec)
        } else {
            let secs = self.mtime_sec.unsigned_abs();
            if nsec == 0 {
                UNIX_EPOCH - Duration::from_secs(secs)
            } else {
                UNIX_EPOCH - Duration::new(secs - 1, 1_000_000_000 - nsec)
            }
        }
    }
}
/// Outcome error when closing a dead `"running"` record file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CloseFileErr {
    /// The file changed or is no longer dead; leave it untouched and do not record a failure.
    Skipped,
    /// The parent directory cannot be written (permission denied or read-only filesystem).
    DirUnwritable,
    /// Any other I/O or serialization failure.
    Io,
}
fn is_dir_unwritable(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
    )
}
/// `write` with the mode every temporary name is created with (the default options' when none),
/// optionally preserving the existing file's uid/gid across the atomic rename.
fn write_with(
    path: &str,
    bytes: &[u8],
    mode: Option<u32>,
    keep_owner: bool,
) -> Result<(), Failure> {
    write_with_checked(path, bytes, mode, keep_owner, None).map_err(|_| error("io_error", "out"))
}
/// Like `write_with`, optionally re-checking `path` (mtime in nanoseconds, size, inode) directly
/// before the atomic rename and classifying unwritable directories.
fn write_with_checked(
    path: &str,
    bytes: &[u8],
    mode: Option<u32>,
    keep_owner: bool,
    before_rename: Option<FileStamp>,
) -> Result<(), CloseFileErr> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let existing_owner = if keep_owner {
        std::fs::symlink_metadata(path)
            .ok()
            .filter(|m| m.file_type().is_file())
            .map(|m| (m.uid(), m.gid()))
    } else {
        None
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    for n in 0..8 {
        let tmp = format!("{path}.{}-{nanos}-{n}.ap-tmp", std::process::id());
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        if let Some(mode) = mode {
            options.mode(mode);
        }
        match options.open(&tmp) {
            Ok(mut f) => {
                let done = (|| -> Result<(), CloseFileErr> {
                    if let Some((uid, gid)) = existing_owner
                        && let Ok(tm) = f.metadata()
                        && (tm.uid() != uid || tm.gid() != gid)
                    {
                        std::os::unix::fs::fchown(&f, Some(uid), Some(gid))
                            .map_err(|_| CloseFileErr::Io)?;
                    }
                    f.write_all(bytes).map_err(|_| CloseFileErr::Io)?;
                    record_sync_file(Path::new(&tmp), &f).map_err(|_| CloseFileErr::Io)?;
                    if let Some(expected) = before_rename {
                        let unchanged = std::fs::symlink_metadata(path)
                            .ok()
                            .filter(|m| m.file_type().is_file())
                            .is_some_and(|m| FileStamp::from_meta(&m) == expected);
                        if !unchanged {
                            return Err(CloseFileErr::Skipped);
                        }
                    }
                    std::fs::rename(&tmp, path).map_err(|e| {
                        if is_dir_unwritable(&e) {
                            CloseFileErr::DirUnwritable
                        } else {
                            CloseFileErr::Io
                        }
                    })
                })();
                if let Err(err) = done {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(err);
                }
                return record_sync_dir(Path::new(path)).map_err(|_| CloseFileErr::Io);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) if is_dir_unwritable(&e) => return Err(CloseFileErr::DirUnwritable),
            Err(_) => break,
        }
    }
    Err(CloseFileErr::Io)
}
/// The mode of the record, the stream and the error file: readable by their owner alone, asked
/// for at the creation (`specs/ap/run.md` R11).
const OWNER_ONLY: u32 = 0o600;
/// The stream and the error text of a launch on the PC that did not end `ok`, copied from the
/// call's own open files to `<out>.pc.stream.jsonl` and `<out>.pc.err` (owner-only, created anew)
/// and named in the last attempt of host `pc` as `evidence`; null when either could not be kept,
/// and then neither file is left. Nothing here fails the call (`specs/ap/run.md` R83).
fn keep_pc_evidence(out: &str, (output, errs): &(File, File), record: &mut Value) {
    use std::os::unix::fs::OpenOptionsExt;
    let keep = |mut from: &File, to: &str| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(OWNER_ONLY)
            .open(to)?;
        from.seek(SeekFrom::Start(0))?;
        std::io::copy(&mut from, &mut file).map(drop)
    };
    let (stream, err) = (format!("{out}.pc.stream.jsonl"), format!("{out}.pc.err"));
    let mut made = vec![];
    let mut kept = true;
    for (from, to) in [(output, &stream), (errs, &err)] {
        match keep(from, to) {
            Ok(()) => made.push(to),
            Err(e) => {
                // A file this call created and could not fill goes; one it found is not its own.
                if e.kind() != std::io::ErrorKind::AlreadyExists && Path::new(to).exists() {
                    made.push(to);
                }
                kept = false;
                break;
            }
        }
    }
    let evidence = if kept {
        json!({"stream": stream, "err": err})
    } else {
        for path in made {
            let _ = std::fs::remove_file(path);
        }
        Value::Null
    };
    if let Some(entry) = record["attempts"]
        .as_array_mut()
        .and_then(|a| a.iter_mut().rev().find(|e| e["host"] == "pc"))
    {
        entry["evidence"] = evidence;
    }
}
/// Syncs the parent directory of `path` so a newly created or verified entry is durable.
fn sync_parent(path: &Path) -> std::io::Result<()> {
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    File::open(dir).and_then(|d| d.sync_all())
}
#[cfg(test)]
type HoldSyncHook = Box<dyn FnMut(&str, &Path) -> std::io::Result<()>>;
#[cfg(test)]
std::thread_local! {
    static HOLD_SYNC_HOOK: std::cell::RefCell<Option<HoldSyncHook>> =
        const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
fn hold_sync_file(path: &Path, f: &File) -> std::io::Result<()> {
    let hook = HOLD_SYNC_HOOK.with(|h| h.borrow_mut().as_mut().map(|cb| cb("sync_file", path)));
    if let Some(res) = hook {
        res?;
    }
    f.sync_all()
}
#[cfg(test)]
fn hold_sync_dir(path: &Path) -> std::io::Result<()> {
    let hook = HOLD_SYNC_HOOK.with(|h| h.borrow_mut().as_mut().map(|cb| cb("sync_dir", path)));
    if let Some(res) = hook {
        res?;
    }
    sync_parent(path)
}
/// A fetched patch on this host's disk under the nonce of its launch (owner-only, created anew),
/// `<out>.<nonce>.patch`, else `aside`: the PC keeps its copy until `PATCH_DROP` removes it after
/// this host has written it whole and synced both the file and its directory (`specs/ap/run.md`
/// R88 (g)). An existing regular file holding the exact same bytes is accepted as written only
/// after both it and its directory are synced. A failed sync counts as not held. None, and said,
/// when neither file could be held.
fn hold_patch_with(
    out: &str,
    nonce: &str,
    aside: &Path,
    bytes: &[u8],
    sync_file: impl Fn(&Path, &File) -> std::io::Result<()>,
    sync_dir: impl Fn(&Path) -> std::io::Result<()>,
) -> Option<String> {
    use rustix::fs::{Mode, OFlags, open};
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    for path in [
        format!("{out}.{nonce}.patch"),
        aside.to_string_lossy().into_owned(),
    ] {
        let p = Path::new(&path);
        let made = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(OWNER_ONLY)
            .open(&path);
        match made {
            Ok(mut f) => {
                let done = f
                    .write_all(bytes)
                    .and_then(|()| sync_file(p, &f))
                    .and_then(|()| sync_dir(p));
                match done {
                    Ok(()) => return Some(path),
                    Err(e) => {
                        // Only a file this call made is removed.
                        let _ = std::fs::remove_file(&path);
                        eprintln!("ap run: the patch could not be written to {path}: {e}");
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let synced = std::fs::symlink_metadata(&path)
                    .is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
                    .then(|| {
                        open(
                            &path,
                            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                            Mode::empty(),
                        )
                        .ok()
                    })
                    .flatten()
                    .map(|fd| -> std::io::Result<bool> {
                        let mut f = File::from(fd);
                        let meta = f.metadata()?;
                        if !meta.is_file() || meta.len() != bytes.len() as u64 {
                            return Ok(false);
                        }
                        let mut existing = Vec::with_capacity(bytes.len());
                        f.read_to_end(&mut existing)?;
                        if existing != bytes {
                            return Ok(false);
                        }
                        sync_file(p, &f)?;
                        sync_dir(p)?;
                        Ok(true)
                    });
                match synced {
                    Some(Ok(true)) => return Some(path),
                    Some(Err(e)) => {
                        eprintln!("ap run: the patch could not be synced at {path}: {e}");
                    }
                    _ => eprintln!("ap run: the patch could not be written to {path}: {e}"),
                }
            }
            Err(e) => eprintln!("ap run: the patch could not be written to {path}: {e}"),
        }
    }
    None
}
#[cfg(test)]
type ApplySyncHook = Box<dyn FnMut(&str, &Path) -> std::io::Result<()>>;
#[cfg(test)]
std::thread_local! {
    static APPLY_SYNC_HOOK: std::cell::RefCell<Option<ApplySyncHook>> =
        const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
fn apply_sync_file(path: &Path, f: &File) -> std::io::Result<()> {
    let hook = APPLY_SYNC_HOOK.with(|h| {
        h.borrow_mut()
            .as_mut()
            .map(|cb| cb("apply_sync_file", path))
    });
    if let Some(res) = hook {
        res?;
    }
    f.sync_all()
}
#[cfg(test)]
fn apply_sync_dir(path: &Path, d: &File) -> std::io::Result<()> {
    let hook =
        APPLY_SYNC_HOOK.with(|h| h.borrow_mut().as_mut().map(|cb| cb("apply_sync_dir", path)));
    if let Some(res) = hook {
        res?;
    }
    d.sync_all()
}
#[cfg(not(test))]
fn apply_sync_file(_: &Path, f: &File) -> std::io::Result<()> {
    f.sync_all()
}
#[cfg(not(test))]
fn apply_sync_dir(_: &Path, d: &File) -> std::io::Result<()> {
    d.sync_all()
}
/// What happened to a fetched author patch (`pc::Fetched::Patch`) before deciding whether the PC
/// drops its copy and whether the local debt settles (`specs/ap/run.md` R88 (g)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PatchOutcome {
    empty: bool,
    applied: bool,
    applied_synced: bool,
    held_synced: bool,
}
/// What follows from handling a fetched author patch (`specs/ap/run.md` R88 (g)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PatchDisposition {
    drop_pc: bool,
    settle: bool,
}
/// The single decision table for dropping a fetched author patch on the PC and settling its local
/// debt (R88 (g)): empty patch, applied and synced, or copy held and synced -> drop and settle;
/// everything else -> no drop and the debt stays.
fn patch_disposition(o: PatchOutcome) -> PatchDisposition {
    let done = o.empty || (o.applied && o.applied_synced) || o.held_synced;
    PatchDisposition {
        drop_pc: done,
        settle: done,
    }
}
/// Makes an already-applied author patch durable before `PATCH_DROP` (R88 (g)): syncs every file
/// the patch wrote or created and the directory of every modified, created, renamed or deleted
/// path (and its parents up to the worktree top). On any sync failure, holds the patch's bytes
/// through `hold_patch` without taking `<out>.patch` (R84 (6) reserves that name for patches
/// never applied). Returns the disposition from `patch_disposition` and, when the sync failed and
/// a copy was held, the `patch_detail` naming that copy.
fn settle_applied_patch(
    out: &str,
    nonce: &str,
    aside: &Path,
    bytes: &[u8],
    applied: (&Path, &[pc::PatchPath]),
) -> (PatchDisposition, Option<String>) {
    if bytes.is_empty() {
        return (
            patch_disposition(PatchOutcome {
                empty: true,
                applied: true,
                applied_synced: true,
                held_synced: false,
            }),
            None,
        );
    }
    match pc::sync_applied(applied.0, applied.1, apply_sync_file, apply_sync_dir) {
        Ok(()) => (
            patch_disposition(PatchOutcome {
                empty: false,
                applied: true,
                applied_synced: true,
                held_synced: false,
            }),
            None,
        ),
        Err(e) => match hold_patch(out, nonce, aside, bytes) {
            Some(held) => {
                let detail = pc::sanitize_held_detail(&e.to_string(), &held);
                eprintln!("ap run: {detail}");
                (
                    patch_disposition(PatchOutcome {
                        empty: false,
                        applied: true,
                        applied_synced: false,
                        held_synced: true,
                    }),
                    Some(detail),
                )
            }
            None => {
                eprintln!(
                    "ap run: applied patch could not be synced: {e}; patch could not be held"
                );
                (
                    patch_disposition(PatchOutcome {
                        empty: false,
                        applied: true,
                        applied_synced: false,
                        held_synced: false,
                    }),
                    None,
                )
            }
        },
    }
}
#[cfg(not(test))]
fn hold_patch(out: &str, nonce: &str, aside: &Path, bytes: &[u8]) -> Option<String> {
    hold_patch_with(out, nonce, aside, bytes, |_, f| f.sync_all(), sync_parent)
}
#[cfg(test)]
fn hold_patch(out: &str, nonce: &str, aside: &Path, bytes: &[u8]) -> Option<String> {
    hold_patch_with(out, nonce, aside, bytes, hold_sync_file, hold_sync_dir)
}
/// The held patch that was not applied, under the name `<out>.patch` when nothing has it (else it
/// stays at `held`, and that is said), as the record names it: `applied` false, the `state` its
/// launch had and the commit the screen saw (`specs/ap/run.md` R84, R88).
fn keep_patch(
    out: &str,
    held: String,
    bytes: &[u8],
    state: &str,
    screened_head: Option<&str>,
) -> Value {
    let named = format!("{out}.patch");
    // A link is refused where the name exists, whatever it is; a rename would replace it.
    let path = match std::fs::hard_link(&held, &named) {
        Ok(()) => {
            let _ = std::fs::remove_file(&held);
            named
        }
        Err(e) => {
            eprintln!("ap run: {named}: {e}; the patch is kept as {held}");
            held
        }
    };
    json!({
        "path": path, "sha256": crate::host::digest(bytes), "bytes": bytes.len(), "applied": false,
        "state": state, "screened_head": screened_head
    })
}
/// The state a kept patch is named with (R88): its launch's, never `ok`; `killed` for a record that
/// still says `running`, whose `ap run` did not live to the launch's end.
fn patch_state(record: &Value) -> &str {
    match record["state"].as_str() {
        Some("running") | None => "killed",
        Some("ok") => "failed",
        Some(state) => state,
    }
}
/// Whether the launch of `out` wrote anything to its stream: the CLI on the PC then ran in a tree (R88).
fn stream_began(out: &str) -> bool {
    std::fs::metadata(format!("{out}.stream.jsonl")).is_ok_and(|m| m.len() > 0)
}
/// Formats the stderr line for a late answer whose target record is missing, unreadable, another
/// launch's, or already holds a patch (`specs/ap/run.md` R88 (g)).
fn late_unmatched_line(out: &str, unit: &str, fetched: &pc::Fetched, held: Option<&str>) -> String {
    let kept = match (fetched, held) {
        (_, Some(path)) => format!("; the patch is kept as {path}, not screened"),
        (pc::Fetched::Kept(path), None) => {
            format!(
                "; the tree is kept on the PC as {}",
                pc::sanitize_detail(path)
            )
        }
        _ => String::new(),
    };
    format!(
        "ap run: {}: not the record of {unit}, or it has a patch; it is left{kept}",
        record_path(out)
    )
}
/// Formats the stderr line for a matched late answer after trying to save its record
/// (`specs/ap/run.md` R88 (g)).
fn late_saved_line(
    out: &str,
    reason: &str,
    detail: Option<&str>,
    held_path: Option<&str>,
    saved: bool,
) -> String {
    let more = detail.map_or(String::new(), |d| format!(" ({d})"));
    let held_said = if !saved && let Some(path) = held_path {
        format!("; the patch is kept as {path}")
    } else {
        String::new()
    };
    let said = if saved {
        ""
    } else {
        " (the record could not be written)"
    };
    format!(
        "ap run: {}: patch_reason {reason}{more}{held_said}{said}",
        record_path(out)
    )
}
/// What a later contact with the PC brought for the earlier launch `unit` of `out` (R88): its record
/// alone gains the patch, kept and never applied, or the reason there is none. Returns the
/// disposition decided by `patch_disposition` for a fetched patch (for non-patch answers, no drop;
/// settled unless silent, busy or slow).
fn late_patch(
    s: &mut impl System,
    out: &str,
    unit: &str,
    nonce: &str,
    fetched: pc::Fetched,
) -> PatchDisposition {
    // On the disk before anything is read or judged (R88 (g)).
    let (held, patch_disp) = match &fetched {
        pc::Fetched::Patch { bytes, .. } => {
            let held = if bytes.is_empty() {
                None
            } else {
                hold_patch(out, nonce, &pc::aside(s, nonce), bytes)
            };
            let disp = patch_disposition(PatchOutcome {
                empty: bytes.is_empty(),
                applied: false,
                applied_synced: false,
                held_synced: held.is_some(),
            });
            if !disp.settle {
                return disp;
            }
            (held, Some(disp))
        }
        _ => (None, None),
    };
    let disp = patch_disp.unwrap_or(PatchDisposition {
        drop_pc: false,
        settle: !matches!(
            fetched,
            pc::Fetched::Silent | pc::Fetched::Busy | pc::Fetched::Slow
        ),
    });
    let read = std::fs::read(record_path(out)).ok();
    let record = read.and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    // Another launch may have taken the name `out` since; and its own call may have kept or applied
    // the patch before it ended.
    let own = record.filter(|r| r["unit"] == unit && r["patch"].is_null());
    let Some(mut record) = own else {
        eprintln!(
            "{}",
            late_unmatched_line(out, unit, &fetched, held.as_deref())
        );
        return disp;
    };
    let (reason, detail) = match (fetched, held) {
        (
            pc::Fetched::Patch {
                bytes,
                after_restart,
            },
            Some(held),
        ) => {
            if after_restart {
                let (count, paths) = pc::empty_files(&bytes);
                record["patch_after_restart"] = json!(true);
                record["patch_empty_file_count"] = json!(count);
                record["patch_empty_files"] = json!(paths);
            }
            // Screened against its own `cwd` as it stands now, using its own record's
            // `instruction_files` (never a later request's), and never applied (R88 (f)).
            let (head, refused) = match (
                record["cwd"].as_str(),
                pc::instruction_files_from_record(&record),
            ) {
                (Some(cwd), Some(allowed)) => (
                    pc::head(s, cwd),
                    pc::screened(s, cwd, &bytes, &allowed).err(),
                ),
                _ => (None, Some(pc::PatchErr::of("pc_patch_refused"))),
            };
            let state = patch_state(&record);
            record["patch"] = keep_patch(out, held, &bytes, state, head.as_deref());
            match refused {
                Some(err) => (err.reason, err.detail),
                None => ("pc_patch_late", None),
            }
        }
        (pc::Fetched::Patch { after_restart, .. }, None) => {
            if after_restart {
                record["patch_after_restart"] = json!(true);
                record["patch_empty_file_count"] = json!(0);
                record["patch_empty_files"] = json!([]);
            }
            ("launch", None)
        }
        (pc::Fetched::Gone, _) if stream_began(out) => ("pc_patch_lost", None),
        (pc::Fetched::Gone, _) => ("launch", None),
        (pc::Fetched::Silent | pc::Fetched::Busy | pc::Fetched::Slow, _) => return disp,
        (pc::Fetched::Kept(path), _) => ("pc_patch_kept_on_pc", Some(pc::sanitize_detail(&path))),
        (pc::Fetched::Bad(reason), _) => (reason, None),
    };
    record["patch_reason"] = json!(reason);
    record["patch_detail"] = json!(detail);
    if let Some(entry) = record["attempts"].as_array_mut().and_then(|a| a.last_mut()) {
        entry["patch_reason"] = json!(reason);
        entry["patch_detail"] = json!(detail);
    }
    let saved = persist(out, &record);
    eprintln!(
        "{}",
        late_saved_line(
            out,
            reason,
            detail.as_deref(),
            record["patch"]["path"].as_str(),
            saved,
        )
    );
    disp
}
fn write_record(out: &str, record: &Value) -> Result<(), Failure> {
    let mut bytes = serde_json::to_vec_pretty(record).map_err(|_| error("io_error", "record"))?;
    bytes.push(b'\n');
    write_with(&record_path(out), &bytes, Some(OWNER_ONLY), true)
}
/// After an effect: the record through the rename, else written in place. False when neither
/// write succeeded.
fn persist(out: &str, record: &Value) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    write_record(out, record).is_ok() || {
        let path = record_path(out);
        if record_check("open_fallback", Path::new(&path)).is_err() {
            return false;
        }
        let mut bytes = serde_json::to_vec_pretty(record).unwrap_or_default();
        bytes.push(b'\n');
        let place = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(OWNER_ONLY)
            .open(&path);
        place.is_ok_and(|mut f| {
            let p = Path::new(&path);
            f.write_all(&bytes)
                .and_then(|()| record_sync_file(p, &f))
                .and_then(|()| record_sync_dir(p))
                .is_ok()
        })
    }
}
/// What the stream of one run showed.
#[derive(Default)]
struct Seen {
    /// Keep only the first `result` (a reviewer's stage ends there).
    first_only: bool,
    /// Every `result` event in order; a session that left a shell can emit more than one.
    results: Vec<Value>,
    /// An assistant message used a tool: the session did work.
    worked: bool,
    /// A rate-limit event said `rejected`.
    rejected: bool,
    /// The rate-limit event `limit` is made from: the last rejected one, else the last one.
    limit: Option<Value>,
    /// The CLI the lines come from, with an `agy` stream's conversation tokens before this run (None:
    /// they are unknown, so this run's are too).
    runtime: Runtime,
    spent: Option<[u64; 4]>,
    /// An `agy` stream's conversation.
    thread: Option<String>,
    /// An `agy` stream: the current `agent_response` step index and its accumulated `text_delta`.
    agy_step: Option<u64>,
    agy_text: String,
    /// A Codex stream: the current turn's last `agent_message`, completed items, and pending error.
    codex_message: Option<String>,
    codex_items: u64,
    codex_error: Option<String>,
    /// The ceiling of the call's role, and the tokens the call spent before this launch (the
    /// launches before it and the records it resumes) (`specs/ap/run.md` R86).
    ceiling: Option<u64>,
    before: u64,
    /// The tokens of this launch read from the stream as the lines arrive: input, output, cache
    /// reads and cache creation. A Claude launch sums its assistant messages (`claude_tokens`
    /// keeps what each message id gave), a Codex launch its turns, an `agy` launch the
    /// steps' usage (the greatest read for each step index, floored by the result's conversation
    /// usage less `agy_before`, the tokens of the conversation before the launch).
    streamed: u64,
    claude_tokens: std::collections::HashMap<String, u64>,
    agy_tokens: std::collections::HashMap<u64, u64>,
    agy_before: u64,
}
impl Seen {
    fn done(&self) -> bool {
        self.first_only && !self.results.is_empty()
    }
    /// The tokens of the call so far.
    fn total(&self) -> u64 {
        self.before.saturating_add(self.streamed)
    }
    /// The call's sum has passed the role's ceiling.
    fn over(&self) -> bool {
        self.ceiling.is_some_and(|c| self.total() > c)
    }
    fn line(&mut self, line: &[u8]) {
        if self.done() || self.over() {
            return;
        }
        let Ok(e) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        match self.runtime {
            Runtime::Claude => self.claude_line(e),
            Runtime::Agy => self.agy_line(&e),
            Runtime::Codex => self.codex_line(&e),
        }
    }
    fn claude_line(&mut self, e: Value) {
        match e["type"].as_str() {
            Some("result") => self.results.push(e),
            Some("assistant") => {
                let tools = e["message"]["content"].as_array().into_iter().flatten();
                self.worked |= tools.into_iter().any(|b| b["type"] == "tool_use");
                self.claude_usage(&e["message"]);
            }
            Some("rate_limit_event") => {
                let rejected = e["rate_limit_info"]["status"] == "rejected";
                if rejected || !self.rejected {
                    self.limit = Some(e);
                }
                self.rejected |= rejected;
            }
            _ => (),
        }
    }
    /// The usage of an assistant message, counted once per message id (the events of one message
    /// repeat its usage, the last giving its final output): the greatest sum read for the id.
    fn claude_usage(&mut self, message: &Value) {
        let u = &message["usage"];
        if !u.is_object() {
            return;
        }
        let n = |k: &str| u[k].as_u64().unwrap_or(0);
        let tokens = n("input_tokens")
            .saturating_add(n("output_tokens"))
            .saturating_add(n("cache_read_input_tokens"))
            .saturating_add(n("cache_creation_input_tokens"));
        match message["id"].as_str() {
            Some(id) => {
                let seen = self.claude_tokens.entry(id.to_owned()).or_insert(0);
                if tokens > *seen {
                    self.streamed = self.streamed.saturating_add(tokens - *seen);
                    *seen = tokens;
                }
            }
            None => self.streamed = self.streamed.saturating_add(tokens),
        }
    }
    /// The usage of an `agy` step (`step_update.usage` is the step's own): counted once per step
    /// index, the greatest sum read for it.
    fn agy_step_usage(&mut self, step: &Value) {
        let u = &step["usage"];
        if !u.is_object() {
            return;
        }
        let n = |k: &str| u[k].as_u64().unwrap_or(0);
        let tokens = n("input_tokens")
            .saturating_add(n("output_tokens"))
            .saturating_add(n("cache_read_tokens"));
        match step["step_index"].as_u64() {
            Some(idx) => {
                let seen = self.agy_tokens.entry(idx).or_insert(0);
                if tokens > *seen {
                    self.streamed = self.streamed.saturating_add(tokens - *seen);
                    *seen = tokens;
                }
            }
            None => self.streamed = self.streamed.saturating_add(tokens),
        }
    }
    /// The usage of an `agy` result is the conversation's: this launch's tokens are those less the
    /// ones before it, which floors what the steps gave.
    fn agy_result_usage(&mut self, u: &Value) {
        if !u.is_object() {
            return;
        }
        let n = |k: &str| u[k].as_u64().unwrap_or(0);
        let all = n("input_tokens")
            .saturating_add(n("output_tokens"))
            .saturating_add(n("cache_read_tokens"));
        self.streamed = self.streamed.max(all.saturating_sub(self.agy_before));
    }
    /// An `agy` line, read into the shape of a `result`: `init` names the conversation, a `tool`
    /// step is work, the `result` line is one (its `response` the answer when its `status` is
    /// `SUCCESS`, its `error` the message otherwise). The usage is the conversation's, less what the
    /// earlier records of it hold; `output_tokens` already includes the thinking tokens.
    fn agy_line(&mut self, e: &Value) {
        match e["event"].as_str() {
            Some("init") => {
                let id = e["conversation_id"].as_str().filter(|id| !id.is_empty());
                self.thread = self.thread.take().or(id.map(str::to_owned));
            }
            Some("step_update") => {
                let su = &e["step_update"];
                self.agy_step_usage(su);
                self.worked |= su["step_type"] == "tool";
                if su["step_type"] == "agent_response"
                    && let (Some(idx), Some(delta)) =
                        (su["step_index"].as_u64(), su["text_delta"].as_str())
                    && !delta.is_empty()
                {
                    if self.agy_step != Some(idx) {
                        self.agy_step = Some(idx);
                        self.agy_text.clear();
                    }
                    self.agy_text.push_str(delta);
                }
            }
            Some("result") => {
                let last_text = std::mem::take(&mut self.agy_text);
                self.agy_step = None;
                let r = &e["result"];
                self.agy_result_usage(&r["usage"]);
                let n = |k: &str| r["usage"][k].as_u64().unwrap_or(0);
                let own = |v: u64, i: usize| self.spent.map(|s| v.saturating_sub(s[i]));
                let done = r["status"] == "SUCCESS";
                let result = if done {
                    if r["response"].as_str().is_some_and(|resp| {
                        !resp.is_empty()
                            && !last_text.trim().is_empty()
                            && (resp.ends_with(&last_text)
                                || resp
                                    .trim_end_matches('\n')
                                    .ends_with(last_text.trim_end_matches('\n')))
                    }) {
                        Value::String(last_text)
                    } else {
                        r["response"].clone()
                    }
                } else {
                    r["error"].clone()
                };
                self.results
                    .push(json!({"type": "result", "is_error": !done,
                    "result": result,
                    "num_turns": r["num_turns"], "permission_denials": [],
                    "usage": {"input_tokens": own(n("input_tokens"), 0),
                        "output_tokens": own(n("output_tokens"), 1),
                        "cache_read_input_tokens": own(n("cache_read_tokens"), 2),
                        "cache_creation_input_tokens": own(0, 3)}}));
            }
            _ => (),
        }
    }
    /// A Codex event, read into the shape of a `result`: `thread.started` names the session,
    /// `turn.started` resets the turn's message and item count, `item.started`/`item.completed`
    /// record work and count completed items, `turn.completed` and `turn.failed` push a result,
    /// and `error` holds a pending message that decides nothing while the CLI runs (`specs/ap/run.md` R68).
    fn codex_line(&mut self, e: &Value) {
        let (item, kind) = (&e["item"], e["item"]["type"].as_str());
        match e["type"].as_str() {
            Some("thread.started") => {
                let id = e["thread_id"].as_str().filter(|id| !id.is_empty());
                self.thread = self.thread.take().or(id.map(str::to_owned));
            }
            Some("turn.started") => {
                self.codex_message = None;
                self.codex_items = 0;
            }
            Some(t @ ("item.started" | "item.completed")) => {
                self.worked |= !matches!(kind, Some("agent_message" | "reasoning" | "error"));
                if t == "item.completed" {
                    self.codex_items += 1;
                    if kind == Some("agent_message") {
                        self.codex_message = Some(item["text"].as_str().unwrap_or("").to_owned());
                    }
                }
            }
            Some("turn.completed") => {
                self.codex_error = None;
                let message = self.codex_message.take().unwrap_or_default();
                let turns = std::mem::take(&mut self.codex_items);
                let u = |k: &str| e["usage"][k].as_u64().unwrap_or(0);
                let cached = u("cached_input_tokens");
                let input = u("input_tokens").saturating_sub(cached);
                let output = u("output_tokens");
                self.streamed = self
                    .streamed
                    .saturating_add(input)
                    .saturating_add(output)
                    .saturating_add(cached);
                self.results.push(json!({
                    "type": "result",
                    "is_error": false,
                    "result": message,
                    "num_turns": turns,
                    "permission_denials": [],
                    "usage": {
                        "input_tokens": input,
                        "output_tokens": output,
                        "cache_read_input_tokens": cached,
                        "cache_creation_input_tokens": 0,
                    }
                }));
            }
            Some("turn.failed") => {
                self.codex_error = None;
                self.push_codex_failed(e["error"]["message"].clone());
            }
            Some("error") => {
                self.codex_error = Some(e["message"].as_str().unwrap_or("").to_owned());
            }
            _ => (),
        }
    }
    fn push_codex_failed(&mut self, message: Value) {
        self.codex_message = None;
        let turns = std::mem::take(&mut self.codex_items);
        self.results.push(json!({
            "type": "result",
            "is_error": true,
            "result": message,
            "num_turns": turns,
            "permission_denials": [],
            "usage": {
                "input_tokens": null,
                "output_tokens": null,
                "cache_read_input_tokens": null,
                "cache_creation_input_tokens": null,
            }
        }));
    }
}
/// `status` and `resets_at` of a rate-limit event or of one of its windows, by the shape stated in
/// README "One stage": a member of another shape is null.
fn limit_part(v: &Value) -> Value {
    json!({"status": v["status"].as_str(), "resets_at": v["resetsAt"].as_u64()})
}
/// The record's `limit`: what the one rate-limit event of the launch held. `overageStatus` and
/// every member not named here are not read.
fn limit_of(e: Option<&Value>) -> Value {
    let Some(e) = e else {
        return Value::Null;
    };
    let info = &e["rate_limit_info"];
    let mut limit = limit_part(info);
    limit["kind"] = json!(info["rateLimitType"].as_str());
    let windows = info["unifiedWindows"].as_object().into_iter().flatten();
    // `unifiedWindows` is a sorted map: the first eight objects are the first by name.
    let windows = windows.filter(|(_, w)| w.is_object()).take(8);
    limit["windows"] = windows
        .map(|(name, w)| {
            let mut one = limit_part(w);
            one["utilization"] = if w["utilization"].is_number() {
                w["utilization"].clone()
            } else {
                Value::Null
            };
            (name.clone(), one)
        })
        .collect();
    limit
}
/// Reads what the CLI appended to its output since the last call, through the handle opened
/// before the launch (`read_at` leaves the CLI's file offset alone); whole lines only.
fn follow(file: &File, offset: &mut u64, partial: &mut Vec<u8>, seen: &mut Seen) {
    let mut chunk = vec![0; 1 << 16];
    // At most 16 MiB per call, so the caller's clock is read again.
    for _ in 0..256 {
        let n = match file.read_at(&mut chunk, *offset) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        *offset += n as u64;
        partial.extend_from_slice(&chunk[..n]);
        while let Some(at) = partial.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = partial.drain(..=at).collect();
            seen.line(&line);
        }
    }
}
/// The members of the record that come from the `result` events, and the state the LAST
/// result gives: turns and tokens are the session's totals; the answer and `expect` are the last.
fn judge(
    q: &Request,
    record: &mut Value,
    seen: &Seen,
    e: &Value,
    write_failed: &mut bool,
    worked: bool,
) -> &'static str {
    let sum = |pick: &dyn Fn(&Value) -> &Value| -> Value {
        seen.results
            .iter()
            .map(|r| pick(r).as_u64())
            .sum::<Option<u64>>()
            .map_or(Value::Null, Value::from)
    };
    record["turns"] = sum(&|r| &r["num_turns"]);
    record["tokens"] = json!({
        "input": sum(&|r| &r["usage"]["input_tokens"]),
        "output": sum(&|r| &r["usage"]["output_tokens"]),
        "cache_read": sum(&|r| &r["usage"]["cache_read_input_tokens"]),
        "cache_creation": sum(&|r| &r["usage"]["cache_creation_input_tokens"]),
    });
    let mut denials: Vec<Value> = vec![];
    for d in seen
        .results
        .iter()
        .flat_map(|r| r["permission_denials"].as_array().into_iter().flatten())
    {
        let d = json!({"tool_name": d["tool_name"], "tool_use_id": d["tool_use_id"]});
        if !denials.contains(&d) {
            denials.push(d);
        }
    }
    record["permission_denials"] = json!(denials);
    if let Some(id) = e["session_id"].as_str().filter(|id| !id.is_empty()) {
        record["session"] = json!(id);
    }
    // A result is saved as its text.
    let body = e["result"].as_str().unwrap_or("").as_bytes().to_vec();
    if cut(seen, e) {
        "cut"
    } else if e["is_error"] == true {
        if sign_in_revoked(q, record, e) {
            record["auth_fault"] = json!("sign_in_revoked");
            if !worked {
                record["unmet"] = json!("launch");
            }
        }
        "failed"
    } else if body.is_empty() {
        record["unmet"] = json!("answer");
        "no_result"
    } else if write(&q.out, &body).is_err() {
        *write_failed = true;
        record["unmet"] = json!("write");
        "failed"
    } else {
        record["answer"] = json!({"path": q.out, "sha256": digest(&body)});
        if q.expect_line.as_deref().is_some_and(|p| {
            !glob(
                p,
                e["result"]
                    .as_str()
                    .unwrap_or("")
                    .lines()
                    .next()
                    .unwrap_or(""),
            )
        }) {
            record["unmet"] = json!("first_line");
            "no_result"
        } else if q.must_read && !worked {
            record["unmet"] = json!("no_tool_call");
            "no_result"
        } else {
            "ok"
        }
    }
}
enum End {
    Result,
    Exit,
    Timeout,
    /// The call's tokens passed the role's ceiling (`specs/ap/run.md` R86).
    Ceiling,
}
/// Stops the whole unit (every process in its control group), reaps the CLI and confirms the
/// unit is no longer active. False when that cannot be confirmed.
fn stop(s: &mut impl System, unit: &str, child: &mut Child) -> bool {
    let _ = s.call("systemctl", &args(&["stop", unit]), &Value::Null, 60_000);
    let mut reaped = false;
    for _ in 0..200 {
        if !matches!(child.try_wait(), Ok(None)) {
            reaped = true;
            break;
        }
        s.pause(Duration::from_millis(100));
    }
    if !reaped {
        let _ = child.kill();
        let _ = child.wait();
    }
    ended(s, unit)
}
/// A finished answer is never read as a cut: without `is_error`, the usage-limit text is a cut
/// only when the stream also holds a rejected rate-limit event.
fn cut(seen: &Seen, e: &Value) -> bool {
    let answer = e["result"].as_str().unwrap_or("");
    (limit_text(answer) && seen.rejected)
        || (e["is_error"] == true
            && (seen.rejected || e["api_error_status"] == 429 || limit_text(answer)))
}
/// Whether a CLI error result reports that a Claude account's sign-in was revoked
/// (`specs/ap/run.md` R56).
fn sign_in_revoked(q: &Request, record: &Value, e: &Value) -> bool {
    q.runtime == Runtime::Claude
        && record["auth"] == "account"
        && e["is_error"] == true
        && e["result"]
            .as_str()
            .is_some_and(|s| s.contains("Failed to authenticate: OAuth token revoked"))
}
/// The result the stage is judged by: the last one whose answer meets `expect.first_line` (a later
/// result does not unmake it), else the last one.
fn chosen<'a>(q: &Request, seen: &'a Seen) -> Option<&'a Value> {
    let meets = |e: &&Value| {
        let answer = e["result"].as_str().unwrap_or("");
        e["is_error"] != true
            && !cut(seen, e)
            && !answer.is_empty()
            && q.expect_line
                .as_deref()
                .is_none_or(|p| glob(p, answer.lines().next().unwrap_or("")))
    };
    seen.results
        .iter()
        .rev()
        .find(meets)
        .or(seen.results.last())
}
fn limit_text(text: &str) -> bool {
    let t = text.to_lowercase();
    t.len() < 400
        && (t.contains("usage limit")
            || (t.contains("hit your") && t.contains("limit"))
            || t.contains("resets "))
}
/// The Claude Code CLI after `systemd-run … --`. No hook of any source, no auto-memory, no slash
/// command and no MCP server; the Bash tool runs a 40-minute check in the foreground and never
/// moves a command to the background.
fn claude_args(q: &Request, argv: &mut Vec<String>, resume: Option<&str>, session: &str) {
    let mut settings = json!({"disableAllHooks": true, "env": {
        "BASH_DEFAULT_TIMEOUT_MS": BASH_MS, "BASH_MAX_TIMEOUT_MS": BASH_MS,
        "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS": "1"}});
    settings["autoMemoryEnabled"] = json!(false);
    argv.extend(args(&[
        "--",
        "claude",
        "--print",
        "--output-format",
        "stream-json",
        "--verbose",
        "--model",
        &q.model,
        "--effort",
        &q.effort,
        "--permission-mode",
        CLAUDE_MODE,
        "--permission-prompts",
        "none",
        "--setting-sources",
        SOURCES,
        "--settings",
        &settings.to_string(),
        "--disallowedTools",
        "Monitor",
        "--strict-mcp-config",
        "--disable-slash-commands",
    ]));
    argv.extend(args(&[
        if resume.is_some() {
            "--resume"
        } else {
            "--session-id"
        },
        session,
    ]));
}
/// The Antigravity CLI after `systemd-run … --`: the prompt as one argument, headless, no approval
/// (README "A stage on the Antigravity CLI"); the stage's bound is the CLI's own.
fn agy_args(q: &Request, resume: Option<&str>, prompt: Option<&str>) -> Vec<String> {
    let bound = format!("{}s", q.timeout);
    let mut a = args(&["--", "agy", "--print", prompt.unwrap_or(&q.argument)]);
    a.extend(args(&[
        "--output-format",
        "stream-json",
        "--model",
        &q.model,
    ]));
    a.extend(args(&[
        "--dangerously-skip-permissions",
        "--print-timeout",
        &bound,
    ]));
    if let Some(conversation) = resume {
        a.extend(args(&["--conversation", conversation]));
    }
    a
}
/// The Codex CLI after `systemd-run … --` and the `bwrap` words: ephemeral, headless, prompt on
/// stdin (`specs/ap/run.md` R66).
fn codex_args(q: &Request) -> Vec<String> {
    let effort = format!("model_reasoning_effort={}", q.effort);
    args(&[
        "--",
        "codex",
        "exec",
        "--json",
        "--ephemeral",
        "--ignore-rules",
        "--skip-git-repo-check",
        "--dangerously-bypass-approvals-and-sandbox",
        "-C",
        &q.cwd,
        "--model",
        &q.model,
        "-c",
        &effort,
        "-",
    ])
}
/// The `agy` conversation named at its `init` enters the record at once. False when
/// that write of the record failed, which counts as every failed write of it after the launch.
fn named(out: &str, record: &mut Value, seen: &Seen) -> bool {
    if let (true, Some(thread)) = (record["session"].is_null(), &seen.thread) {
        record["session"] = json!(thread);
        mirror(record, seen.worked);
        return persist(out, record);
    }
    true
}
/// The last entry of `attempts` takes what the record holds of the launch running.
fn mirror(record: &mut Value, worked: bool) {
    let mut entry = json!({"worked": worked});
    for k in [
        "account", "session", "start", "end", "state", "limit", "cause",
    ] {
        entry[k] = record[k].clone();
    }
    // A Claude stage's `auth` and `auth_fault` (R56); no other runtime has them.
    for k in ["auth", "auth_fault"] {
        if let Some(v) = record.get(k) {
            entry[k] = v.clone();
        }
    }
    if let Some(last) = record["attempts"].as_array_mut().and_then(|a| a.last_mut()) {
        for (k, v) in entry.as_object().into_iter().flatten() {
            last[k] = v.clone();
        }
    }
}
fn shell_arg(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./+@=,:".contains(&b))
    {
        s.to_owned()
    } else {
        crate::check::quote(s)
    }
}
/// Escapes glob metacharacters so `git apply --exclude=` matches a literal path.
fn escape_git_apply_pattern(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for ch in path.chars() {
        if matches!(ch, '\\' | '*' | '?' | '[' | ']') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}
fn parse_oid(bytes: &[u8], msg: &str) -> Result<String, Failure> {
    std::str::from_utf8(bytes)
        .ok()
        .map(str::trim)
        .filter(|o| o.len() == 40 && o.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_owned)
        .ok_or_else(|| fe_unread(msg))
}
fn git_merge_base(
    s: &mut impl System,
    clean: &[(String, String)],
    top: &str,
    a: &str,
    b: &str,
) -> Result<Option<String>, Failure> {
    let r = git(s, clean, top, &["merge-base", a, b])
        .map_err(|_| fe_unread("git merge-base failed"))?;
    if r.success {
        Ok(Some(parse_oid(&r.stdout, "merge-base oid unreadable")?))
    } else if r.exit == Some(1) {
        Ok(None)
    } else {
        Err(fe_unread_git("git merge-base failed", &r))
    }
}
fn hash_bytes_no_filters(
    s: &mut impl System,
    clean: &[(String, String)],
    top: &str,
    bytes: &[u8],
) -> Result<String, Failure> {
    struct RemoveOnDrop(PathBuf);
    impl Drop for RemoveOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    use std::os::unix::fs::OpenOptionsExt;
    let nonce =
        new_session_id(s).map_err(|_| fe_unread("cannot generate temp name for symlink hash"))?;
    let tmp = std::env::temp_dir().join(format!("ap-fe-lnk-{}-{nonce}", std::process::id()));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|_| fe_unread("cannot create temp file for symlink hash"))?;
    let _guard = RemoveOnDrop(tmp.clone());
    f.write_all(bytes)
        .and_then(|()| f.flush())
        .map_err(|_| fe_unread("cannot write temp file for symlink hash"))?;
    drop(f);
    let tmp_str = tmp
        .to_str()
        .ok_or_else(|| fe_unread("non-UTF-8 temp path for symlink hash"))?;
    let out = git(
        s,
        clean,
        top,
        &["hash-object", "--no-filters", "--", tmp_str],
    )
    .map_err(|_| fe_unread("hash-object failed for symlink"))?;
    if !out.success {
        return Err(fe_unread_git("hash-object failed for symlink", &out));
    }
    parse_oid(&out.stdout, "bad hash-object oid for symlink")
}
fn git_error_first_line(reply: &crate::host::Reply) -> Option<String> {
    if !reply.stdout.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(&reply.bytes);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next()?;
    let line = std::iter::once(first)
        .chain(lines)
        .find(|l| l.starts_with("fatal:") || l.starts_with("error:"))
        .unwrap_or(first);
    Some(line.chars().take(200).collect())
}
fn fe_unread_git(prefix: &str, reply: &crate::host::Reply) -> Failure {
    match git_error_first_line(reply) {
        Some(line) => fe_unread(format!("{prefix}: {line}")),
        None => fe_unread(prefix),
    }
}
fn with_alternate_objects(clean: &[(String, String)], alt: Option<&str>) -> Vec<(String, String)> {
    let Some(u) = alt else {
        return clean.to_vec();
    };
    let mut env: Vec<(String, String)> = clean
        .iter()
        .filter(|(k, _)| k != "GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .cloned()
        .collect();
    env.push(("GIT_ALTERNATE_OBJECT_DIRECTORIES".to_owned(), u.to_owned()));
    env
}
fn match_over_objects(over: &[(String, String)], resolved_obj: &Path) -> Option<String> {
    over.iter().rev().find_map(|(src, target)| {
        let t = std::fs::canonicalize(target).unwrap_or_else(|_| PathBuf::from(target));
        (t == resolved_obj).then(|| src.clone())
    })
}
fn objects_dir_from_reply(top: &str, reply: &crate::host::Reply) -> Option<PathBuf> {
    let raw = std::str::from_utf8(&reply.stdout)
        .map(|t| t.trim_end_matches(&['\n', '\r'][..]))
        .ok()
        .filter(|t| !t.is_empty())?;
    let p = Path::new(raw);
    let obj_path = if p.is_absolute() {
        p.to_path_buf()
    } else {
        Path::new(top).join(p)
    };
    Some(std::fs::canonicalize(&obj_path).unwrap_or(obj_path))
}
fn front_end_objects_source(
    s: &mut impl System,
    clean: &[(String, String)],
    top: &str,
    over: &[(String, String)],
) -> Result<Option<String>, Failure> {
    if over.is_empty() {
        return Ok(None);
    }
    let reply = git(s, clean, top, &["rev-parse", "--git-path", "objects"])
        .map_err(|_| fe_unread("git rev-parse --git-path objects failed"))?;
    if !reply.success {
        return Err(fe_unread_git(
            "git rev-parse --git-path objects failed",
            &reply,
        ));
    }
    let resolved_obj =
        objects_dir_from_reply(top, &reply).ok_or_else(|| fe_unread("empty git objects path"))?;
    Ok(match_over_objects(over, &resolved_obj))
}
fn fe_unread(detail: impl Into<String>) -> Failure {
    fail("front_end_list_unread", "cwd", json!(detail.into()))
}
fn path_covers(parent: &str, child: &str) -> bool {
    let p = std::fs::canonicalize(parent).unwrap_or_else(|_| PathBuf::from(parent));
    let c = std::fs::canonicalize(child).unwrap_or_else(|_| PathBuf::from(child));
    c.starts_with(&p)
}
fn git_toplevel(
    s: &mut impl System,
    clean: &[(String, String)],
    dir: &str,
) -> Result<Option<String>, Failure> {
    let inside = git(s, clean, dir, &["rev-parse", "--is-inside-work-tree"])
        .map_err(|_| fe_unread("git rev-parse failed"))?;
    if !inside.success {
        let msg = String::from_utf8_lossy(&inside.bytes);
        if msg.contains("not a git repository") {
            return Ok(None);
        }
        return Err(fe_unread(format!("cannot read git tree {dir}")));
    }
    match std::str::from_utf8(&inside.stdout).map(str::trim) {
        Ok("true") => {}
        Ok("false") => return Ok(None),
        _ => return Err(fe_unread(format!("cannot read git tree {dir}"))),
    }
    let reply = git(s, clean, dir, &["rev-parse", "--show-toplevel"])
        .map_err(|_| fe_unread("git rev-parse failed"))?;
    if reply.success {
        let top = std::str::from_utf8(&reply.stdout)
            .map(|t| t.trim())
            .ok()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| fe_unread("empty toplevel"))?;
        return Ok(Some(top.to_owned()));
    }
    let msg = String::from_utf8_lossy(&reply.bytes);
    if msg.contains("not a git repository") {
        Ok(None)
    } else {
        Err(fe_unread(format!("cannot read git tree {dir}")))
    }
}
fn git_origin_main_oid(
    s: &mut impl System,
    clean: &[(String, String)],
    top: &str,
) -> Result<Option<String>, Failure> {
    let om = git(
        s,
        clean,
        top,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "refs/remotes/origin/main^{commit}",
        ],
    )
    .map_err(|_| fe_unread("git rev-parse origin/main failed"))?;
    if om.success
        && let Ok(oid) = std::str::from_utf8(&om.stdout).map(str::trim)
        && oid.len() == 40
        && oid.bytes().all(|b| b.is_ascii_hexdigit())
    {
        Ok(Some(oid.to_owned()))
    } else {
        Ok(None)
    }
}
fn git_head_oid(
    s: &mut impl System,
    clean: &[(String, String)],
    top: &str,
) -> Result<Option<String>, Failure> {
    let r = git(
        s,
        clean,
        top,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
    )
    .map_err(|_| fe_unread("git rev-parse HEAD failed"))?;
    if r.success {
        let oid = std::str::from_utf8(&r.stdout)
            .map(str::trim)
            .ok()
            .filter(|o| o.len() == 40 && o.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| fe_unread("HEAD oid unreadable"))?;
        return Ok(Some(oid.to_owned()));
    }
    // Unborn branch: symbolic-ref HEAD succeeds while HEAD has no commit yet.
    let sym = git(s, clean, top, &["symbolic-ref", "--quiet", "HEAD"])
        .map_err(|_| fe_unread("git symbolic-ref HEAD failed"))?;
    if sym.success {
        Ok(None)
    } else {
        let err_reply = if git_error_first_line(&sym).is_some() {
            &sym
        } else {
            &r
        };
        Err(fe_unread_git("HEAD unreadable", err_reply))
    }
}
struct RawFrontEndList {
    paths: Vec<String>,
    not: std::collections::BTreeSet<String>,
}
fn read_fe_list_at(
    s: &mut impl System,
    clean: &[(String, String)],
    top: &str,
    rev: &str,
) -> Result<Option<RawFrontEndList>, Failure> {
    let list_path = crate::policy::FRONT_END_LIST_PATH;
    let out = git(s, clean, top, &["ls-tree", "-z", rev, "--", list_path])
        .map_err(|_| fe_unread(format!("ls-tree failed at {rev}")))?;
    if !out.success {
        return Err(fe_unread_git(&format!("ls-tree failed at {rev}"), &out));
    }
    if out.stdout.is_empty() {
        return Ok(None);
    }
    let entry = out
        .stdout
        .strip_suffix(b"\0")
        .filter(|b| !b.contains(&b'\0'))
        .ok_or_else(|| fe_unread(format!("bad ls-tree entry at {rev}")))?;
    let (meta, path) = entry
        .iter()
        .position(|b| *b == b'\t')
        .map(|i| (&entry[..i], &entry[i + 1..]))
        .ok_or_else(|| fe_unread(format!("bad ls-tree entry at {rev}")))?;
    if path != list_path.as_bytes() {
        return Err(fe_unread(format!("unexpected ls-tree path at {rev}")));
    }
    let parts: Vec<&[u8]> = meta.split(|b| *b == b' ').collect();
    if parts.len() != 3 || !matches!(parts[0], b"100644" | b"100755") || parts[1] != b"blob" {
        return Err(fe_unread(format!(
            "{list_path} is not a regular file at {rev}"
        )));
    }
    let oid = std::str::from_utf8(parts[2])
        .ok()
        .filter(|o| o.len() == 40 && o.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| fe_unread(format!("bad blob oid at {rev}")))?;
    let cat = git(s, clean, top, &["cat-file", "blob", oid])
        .map_err(|_| fe_unread(format!("cat-file failed at {rev}")))?;
    if !cat.success {
        return Err(fe_unread_git(&format!("cat-file failed at {rev}"), &cat));
    }
    let v: Value = serde_json::from_slice(&cat.stdout)
        .map_err(|_| fe_unread(format!("{list_path} is not valid JSON at {rev}")))?;
    let obj = v
        .as_object()
        .filter(|o| o.contains_key("paths") && o.keys().all(|k| k == "paths" || k == "not"))
        .ok_or_else(|| fe_unread(format!("{list_path} has invalid shape at {rev}")))?;
    let lp = obj["paths"]
        .as_array()
        .filter(|a| (1..=64).contains(&a.len()))
        .ok_or_else(|| fe_unread(format!("{list_path}.paths is invalid at {rev}")))?;
    let mut paths = Vec::with_capacity(lp.len());
    for item in lp {
        let p = item
            .as_str()
            .filter(|x| crate::policy::front_end_glob_ok(x))
            .ok_or_else(|| {
                fe_unread(format!("{list_path}.paths holds an invalid glob at {rev}"))
            })?;
        paths.push(p.to_owned());
    }
    let mut not = std::collections::BTreeSet::new();
    if let Some(nv) = obj.get("not") {
        let arr = nv
            .as_array()
            .filter(|a| a.len() <= 64)
            .ok_or_else(|| fe_unread(format!("{list_path}.not is invalid at {rev}")))?;
        for item in arr {
            let p = item
                .as_str()
                .filter(|x| crate::policy::front_end_glob_ok(x))
                .ok_or_else(|| {
                    fe_unread(format!("{list_path}.not holds an invalid glob at {rev}"))
                })?;
            not.insert(p.to_owned());
        }
    }
    Ok(Some(RawFrontEndList { paths, not }))
}
fn resolve_front_end_list(
    s: &mut impl System,
    clean: &[(String, String)],
    top: &str,
    fallback_paths: &[String],
) -> Result<FrontEndList, Failure> {
    let mut commits = Vec::new();
    if let Some(head) = git_head_oid(s, clean, top)? {
        commits.push(head);
    }
    if let Some(oid) = git_origin_main_oid(s, clean, top)?
        && !commits.contains(&oid)
    {
        commits.push(oid);
    }
    let mut found = Vec::new();
    for c in &commits {
        if let Some(entry) = read_fe_list_at(s, clean, top, c)? {
            found.push(entry);
        }
    }
    if found.is_empty() {
        let mut paths: std::collections::BTreeSet<String> =
            fallback_paths.iter().cloned().collect();
        paths.insert(crate::policy::FRONT_END_LIST_PATH.to_owned());
        return Ok(FrontEndList {
            paths: paths.into_iter().collect(),
            not: Vec::new(),
        });
    }
    let mut paths = std::collections::BTreeSet::new();
    paths.insert(crate::policy::FRONT_END_LIST_PATH.to_owned());
    for entry in &found {
        paths.extend(entry.paths.iter().cloned());
    }
    let mut iter = found.into_iter().map(|entry| entry.not);
    let mut not = iter.next().unwrap_or_default();
    for next in iter {
        not.retain(|p| next.contains(p));
    }
    Ok(FrontEndList {
        paths: paths.into_iter().collect(),
        not: not.into_iter().collect(),
    })
}
fn hash_tree_entry(
    s: &mut impl System,
    clean: &[(String, String)],
    top: &str,
    rel: &str,
) -> Result<Option<String>, Failure> {
    let full = Path::new(top).join(rel);
    let meta = match std::fs::symlink_metadata(&full) {
        Ok(m) => m,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(_) => return Err(fe_unread(format!("cannot stat {rel}"))),
    };
    let ft = meta.file_type();
    if ft.is_symlink() {
        let target = match std::fs::read_link(&full) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(fe_unread(format!("cannot read symlink {rel}"))),
        };
        use std::os::unix::ffi::OsStrExt;
        let oid = hash_bytes_no_filters(s, clean, top, target.as_os_str().as_bytes())?;
        Ok(Some(format!("120000:{oid}")))
    } else if ft.is_file() {
        use std::os::unix::fs::PermissionsExt;
        let mode = if meta.permissions().mode() & 0o111 != 0 {
            "100755"
        } else {
            "100644"
        };
        let path_arg = format!("--path={rel}");
        let out = git(s, clean, top, &["hash-object", &path_arg, "--", rel])
            .map_err(|_| fe_unread(format!("hash-object failed for {rel}")))?;
        if !out.success {
            if std::fs::symlink_metadata(&full)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                return Ok(None);
            }
            return Err(fe_unread_git(
                &format!("hash-object failed for {rel}"),
                &out,
            ));
        }
        let oid = parse_oid(&out.stdout, &format!("bad hash-object oid for {rel}"))?;
        Ok(Some(format!("{mode}:{oid}")))
    } else {
        Ok(Some("other".to_owned()))
    }
}
fn collect_matching_paths(
    s: &mut impl System,
    clean: &[(String, String)],
    top: &str,
    list: &FrontEndList,
    head: Option<&str>,
) -> Result<std::collections::BTreeSet<String>, Failure> {
    let mut matched = std::collections::BTreeSet::new();
    let mut push = |raw: &[u8]| {
        if let Ok(p) = std::str::from_utf8(raw)
            && list.matches(p)
        {
            matched.insert(p.to_owned());
        }
    };
    let tracked = git_limit(s, clean, top, &["ls-files", "-z"], FE_PATH_LIST_LIMIT)
        .map_err(|_| fe_unread("git ls-files failed"))?;
    if !tracked.success {
        return Err(fe_unread_git("git ls-files failed", &tracked));
    }
    for entry in tracked.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        push(entry);
    }
    let st = git_limit(
        s,
        clean,
        top,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
        FE_PATH_LIST_LIMIT,
    )
    .map_err(|_| fe_unread("git status failed"))?;
    if !st.success {
        return Err(fe_unread_git("git status failed", &st));
    }
    let fields: Vec<&[u8]> = st.stdout.split(|b| *b == 0).collect();
    let mut i = 0;
    while i < fields.len() {
        let rec = fields[i];
        i += 1;
        if rec.len() < 4 || rec[2] != b' ' {
            continue;
        }
        let (x, y) = (rec[0], rec[1]);
        push(&rec[3..]);
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            if let Some(old) = fields.get(i)
                && !old.is_empty()
            {
                push(old);
            }
            i += 1;
        }
    }
    if let Some(h) = head {
        let tree = git_limit(
            s,
            clean,
            top,
            &["ls-tree", "-r", "-z", "--name-only", h],
            FE_PATH_LIST_LIMIT,
        )
        .map_err(|_| fe_unread("git ls-tree HEAD failed"))?;
        if tree.success {
            for entry in tree.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
                push(entry);
            }
        }
    }
    Ok(matched)
}
fn snapshot_tree(
    s: &mut impl System,
    clean: &[(String, String)],
    top: &str,
    list: &FrontEndList,
) -> Result<TreeSnap, Failure> {
    let head = git_head_oid(s, clean, top)?;
    let paths = collect_matching_paths(s, clean, top, list, head.as_deref())?;
    let mut files = std::collections::BTreeMap::new();
    for p in paths {
        if let Some(h) = hash_tree_entry(s, clean, top, &p)? {
            files.insert(p, h);
        }
    }
    Ok(TreeSnap {
        top: top.to_owned(),
        list: list.clone(),
        over_objects: None,
        head,
        files,
    })
}
fn hash_rev_entry(
    s: &mut impl System,
    clean: &[(String, String)],
    top: &str,
    rev: &str,
    rel: &str,
) -> Result<Option<String>, Failure> {
    let out = git(s, clean, top, &["ls-tree", "-z", rev, "--", rel])
        .map_err(|_| fe_unread(format!("ls-tree failed at {rev}")))?;
    if !out.success {
        return Err(fe_unread_git(&format!("ls-tree failed at {rev}"), &out));
    }
    if out.stdout.is_empty() {
        return Ok(None);
    }
    let entry = out
        .stdout
        .strip_suffix(b"\0")
        .filter(|b| !b.contains(&b'\0'))
        .ok_or_else(|| fe_unread(format!("bad ls-tree entry at {rev}")))?;
    let (meta, path) = entry
        .iter()
        .position(|b| *b == b'\t')
        .map(|i| (&entry[..i], &entry[i + 1..]))
        .ok_or_else(|| fe_unread(format!("bad ls-tree entry at {rev}")))?;
    if path != rel.as_bytes() {
        return Ok(None);
    }
    let parts: Vec<&[u8]> = meta.split(|b| *b == b' ').collect();
    if parts.len() != 3 || parts[1] != b"blob" {
        return Ok(Some("other".to_owned()));
    }
    let mode = match parts[0] {
        b"100644" => "100644",
        b"100755" => "100755",
        b"120000" => "120000",
        _ => return Ok(Some("other".to_owned())),
    };
    let oid = parse_oid(parts[2], &format!("bad blob oid at {rev}"))?;
    Ok(Some(format!("{mode}:{oid}")))
}
fn diff_tree_snap(
    s: &mut impl System,
    clean: &[(String, String)],
    before: &TreeSnap,
) -> Result<Vec<String>, Failure> {
    let env = with_alternate_objects(clean, before.over_objects.as_deref());
    let clean = env.as_slice();
    let after = snapshot_tree(s, clean, &before.top, &before.list)?;
    let mut changed = std::collections::BTreeSet::new();
    for (p, h) in &before.files {
        if after.files.get(p) != Some(h) {
            changed.insert(p.clone());
        }
    }
    for (p, h) in &after.files {
        if before.files.get(p) != Some(h) {
            changed.insert(p.clone());
        }
    }
    if before.head != after.head {
        match (&before.head, &after.head) {
            (Some(b), Some(a)) => {
                let d = git_limit(
                    s,
                    clean,
                    &before.top,
                    &["diff", "--no-renames", "--name-only", "-z", b, a],
                    FE_PATH_LIST_LIMIT,
                )
                .map_err(|_| fe_unread("git diff failed"))?;
                if !d.success {
                    return Err(fe_unread_git("git diff failed", &d));
                }
                for entry in d.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
                    if let Ok(p) = std::str::from_utf8(entry)
                        && before.list.matches(p)
                    {
                        let committed = hash_rev_entry(s, clean, &before.top, a, p)?;
                        if committed.as_ref() != before.files.get(p) {
                            changed.insert(p.to_owned());
                        }
                    }
                }
            }
            (None, Some(a)) => {
                let d = git_limit(
                    s,
                    clean,
                    &before.top,
                    &["ls-tree", "-r", "-z", "--name-only", a],
                    FE_PATH_LIST_LIMIT,
                )
                .map_err(|_| fe_unread("git ls-tree failed"))?;
                if !d.success {
                    return Err(fe_unread_git("git ls-tree failed", &d));
                }
                for entry in d.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
                    if let Ok(p) = std::str::from_utf8(entry)
                        && before.list.matches(p)
                    {
                        let committed = hash_rev_entry(s, clean, &before.top, a, p)?;
                        if committed.as_ref() != before.files.get(p) {
                            changed.insert(p.to_owned());
                        }
                    }
                }
            }
            (Some(_), None) | (None, None) => {}
        }
    }
    if !changed.is_empty()
        && let Some(om) = git_origin_main_oid(s, clean, &before.top)?
    {
        let mut merge_base: Option<Option<String>> = None;
        let mut kept = std::collections::BTreeSet::new();
        for p in changed {
            let wt_now = after.files.get(&p);
            let om_entry = hash_rev_entry(s, clean, &before.top, &om, &p)?;
            let excused = match (wt_now, om_entry.as_ref()) {
                (Some(wt), Some(om_e)) => {
                    let head_ok = match (&before.head, &after.head) {
                        (b, a) if b == a => true,
                        (_, Some(a)) => {
                            let c = hash_rev_entry(s, clean, &before.top, a, &p)?;
                            c.as_ref() == before.files.get(&p) || c.as_ref() == Some(om_e)
                        }
                        (_, None) => true,
                    };
                    wt == om_e && head_ok
                }
                (None, None) => {
                    let head_ok = match (&before.head, &after.head) {
                        (b, a) if b == a => true,
                        (_, Some(a)) => hash_rev_entry(s, clean, &before.top, a, &p)?.is_none(),
                        (_, None) => true,
                    };
                    if !head_ok {
                        false
                    } else if let Some(bh) = before.head.as_deref() {
                        let mb = match &merge_base {
                            Some(cached) => cached.as_deref(),
                            None => {
                                let computed = git_merge_base(s, clean, &before.top, bh, &om)?;
                                merge_base.insert(computed).as_deref()
                            }
                        };
                        match mb {
                            Some(base_oid) => {
                                hash_rev_entry(s, clean, &before.top, base_oid, &p)?.is_some()
                            }
                            None => false,
                        }
                    } else {
                        false
                    }
                }
                _ => false,
            };
            if !excused {
                kept.insert(p);
            }
        }
        changed = kept;
    }
    Ok(changed.into_iter().collect())
}
/// What the launch reads on stdin: the prompt file, or with a `lead` (the continuation, or the
/// line of a move) that text, an empty line and the file's bytes, through a pipe that a thread
/// fills (no file); an ask reads its sentence alone.
fn input(q: &Request, lead: Option<&str>, ask: bool) -> std::io::Result<File> {
    // An `agy` stage has its text as an argument and does not read stdin.
    let file = match q.runtime {
        Runtime::Agy => return File::open("/dev/null"),
        Runtime::Claude | Runtime::Codex => File::open(&q.prompt)?,
    };
    let note = q.front_end_note.as_deref().filter(|_| !ask);
    if lead.is_none() && note.is_none() {
        return Ok(file);
    }
    let mut bytes = Vec::new();
    if let Some(note) = note {
        bytes.extend_from_slice(note.as_bytes());
        bytes.extend_from_slice(b"\n\n");
    }
    if let Some(lead) = lead {
        bytes.extend_from_slice(lead.as_bytes());
    }
    if !ask {
        file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    }
    let (reader, mut writer) = std::io::pipe()?;
    // The write ends with the pipe: when the CLI is gone, the reader is closed and the write fails.
    std::thread::spawn(move || writer.write_all(&bytes));
    Ok(File::from(std::os::fd::OwnedFd::from(reader)))
}
/// What one launch of a call is given besides the request.
/// An account compared as `specs/ap/policy.md` R8 compares: without a final `/`.
fn bare_path(p: &str) -> &str {
    if p.len() > 1 {
        p.trim_end_matches('/')
    } else {
        p
    }
}
impl Request {
    /// The key file of `account` when it is a key account of the policy the call was admitted
    /// with (`specs/ap/run.md` R54).
    fn key_file(&self, account: &str) -> Option<&str> {
        self.key_accounts
            .iter()
            .find(|(a, _)| bare_path(a) == bare_path(account))
            .map(|(_, file)| file.as_str())
    }
}
/// The checks before a key launch (`specs/ap/run.md` R54): the key file read with every check of
/// `specs/ap/api.md` R4, not the bytes of `api.key_file`, and no sign-in in the account. The key,
/// or the word of `auth_fault` that names the fault.
fn key_of(s: &impl System, q: &Request, file: &str, account: &str) -> Result<String, String> {
    let read = |path: &str| crate::host::key_by(s, path, |p| s.examine_key(p));
    let key = read(file).map_err(|f| f.detail.as_str().unwrap_or("not_found").to_owned())?;
    if let Some(batch) = &q.batch_key_file
        && read(batch).is_ok_and(|b| b == key)
    {
        return Err("batch_key".into());
    }
    let sign_in = Path::new(account).join(".credentials.json");
    match s.examine_key(&lossy(&sign_in)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(key),
        _ => Err("sign_in_present".into()),
    }
}
/// The tokens of one call, shared by its launches: the sum so far, and what the last launch gave.
#[derive(Default)]
struct Tally {
    call: std::cell::Cell<u64>,
    last: std::cell::Cell<u64>,
}
struct Launch<'a> {
    /// The entries of `attempts` of the launches before it.
    earlier: &'a [Value],
    /// The text its input holds first (with `ask`, its whole input).
    lead: Option<&'a str>,
    /// The session it resumes; without one it is a new session.
    resume: Option<&'a str>,
    /// It asks the session of the launch before it again (R20).
    ask: bool,
    /// `None` when the scratch directory, door and proxy could be made; else the step that failed.
    ready: Option<NotLaunched>,
    /// The proxy of a call with `limits` (`specs/ap/run-limits.md` R17), when it could be opened.
    proxy: Option<&'a egress::Proxy>,
    /// The host's Git hooks directory when R4 made the stage's `hooks/pre-commit` (R16 (k)).
    hooks: Option<&'a Path>,
    /// The tokens of the call: what it spent before the launch (the records it resumes, the launches
    /// before it) is read at its start, and what the launch streamed is left at its end, with the
    /// part of it that came from the launch alone (`specs/ap/run.md` R86).
    tally: &'a Tally,
    /// Its time bound.
    bound: Duration,
    /// The stage account of a launch on the PC (`specs/ap/run.md` R59); none for a launch here.
    pc: Option<&'a pc::Placed>,
    /// For a launch here of a request with `host`: the reason it is not on the PC (R63).
    reason: Option<&'static str>,
    /// An `agy` automatic resume's existing stage home, prompt argument, and prior launch's
    /// per-bucket token counts (`specs/ap/run.md` R70, R71, R73).
    agy_resume: Option<(&'a str, &'a str, [u64; 4])>,
    /// Whether the store took the reading of R58's probe (R76); none when no probe was parsed or
    /// the request has no `intent`.
    reading: Option<bool>,
    /// The count of stages in flight the probe found on the PC and the bound of R77 computed from
    /// it (R63); none when no probe was parsed.
    host_bound: Option<(u64, u64)>,
    /// Seconds spent waiting for a place on the PC before placement finished (R58, R63).
    host_wait_seconds: u64,
    /// Fresh Windows free memory reading in MB when `hosts.pc.windows` is configured (R63).
    pc_windows_available_mb: Option<u64>,
    /// Reason Windows free memory was unknown (`absent`, `stale`, `null`), if configured and probed.
    pc_windows_unknown: Option<&'static str>,
}
/// One launch on one account, after the launches `earlier` (their entries of `attempts`); with a
/// `lead` its input holds that text first; it resumes the session `resume` when one is given, else
/// it is a new session. Returns the final record, whether the session did work, and whether every
/// write after the first effect succeeded.
fn attempt(
    s: &mut impl System,
    q: &Request,
    account: &str,
    (output, errs): &(File, File),
    launch: &Launch,
    object: &Object,
    renewed: &mut Renewed,
) -> (Value, bool, bool) {
    let Launch {
        earlier,
        lead,
        resume,
        ask,
        ready,
        proxy,
        hooks,
        tally,
        bound,
        pc,
        reason,
        agy_resume,
        reading: host_reading,
        host_bound,
        host_wait_seconds,
        pc_windows_available_mb,
        pc_windows_unknown,
    } = *launch;
    // The continuation is the text of a fresh call; a resumed call's text is a move's; an ask is
    // neither.
    let continued = lead.is_some() && q.resume.is_none() && !ask;
    let mut record = json!({
        "role": q.role, "runtime": q.runtime.word(),
        "model": q.model, "effort": q.effort,
        "account": account, "session": resume, "cwd": q.cwd, "unit": null,
        "prompt": {"path": q.prompt, "sha256": q.prompt_sha256},
        "answer": null, "start": stamp(SystemTime::now()), "end": null, "state": "running",
        "turns": null,
        "tokens": {"input": null, "output": null, "cache_read": null, "cache_creation": null},
        "permission_denials": [], "results": 0, "expect_met": null, "unmet": null,
        "resumes": q.resume.as_ref().map(|(_, _, file)| file), "limit": null,
        "cause": null,
        "policy": policy_member(q),
        "run_object": object.member(),
        "lineage": object.lineage_member(),
        "driver": current_driver(s),
    });
    // A key launch (R54) runs on the API credit; a Claude stage's every launch says which it is (R56).
    // A launch on the PC runs on that account's sign-in, never on a key (R59).
    let key_file = Some(q.runtime)
        .filter(|r| *r == Runtime::Claude && pc.is_none())
        .and_then(|_| q.key_file(account));
    if q.runtime == Runtime::Claude {
        record["auth"] = json!(if key_file.is_some() {
            "api_key"
        } else {
            "account"
        });
        record["auth_fault"] = Value::Null;
    }
    let mut attempts = earlier.to_vec();
    let mut entry = json!({"continued": continued, "asked": ask, "cpu_seconds": null});
    // A request with `host` says where each launch ran (R63).
    if q.host {
        let host = if pc.is_some() { "pc" } else { "local" };
        record["host"] = json!(host);
        record["host_reason"] = json!(reason);
        record["host_wait_seconds"] = json!(host_wait_seconds);
        // Whether the store took the PC's reading (R76): said, never dropped.
        record["host_reading"] = match host_reading {
            None => Value::Null,
            Some(true) => json!("recorded"),
            Some(false) => json!("not_recorded"),
        };
        // The PC's count of stages and R77's bound at the probe, whatever was decided (R63).
        record["host_bound"] = host_bound.map_or(
            Value::Null,
            |(stages, bound)| json!({"stages": stages, "bound": bound}),
        );
        record["pc_windows_available_mb"] = json!(pc_windows_available_mb);
        record["pc_windows_unknown"] = json!(pc_windows_unknown);
        entry["host"] = json!(host);
        // An author's patch (R84): null until one applied; the reason of the launch on the PC
        // that the way back followed, carried by its entry.
        if pc::author(&q.role) {
            record["patch"] = Value::Null;
            record["instruction_files"] = pc::instruction_files_member(&q.instruction_files);
            let earlier_pc = earlier.iter().rev().find(|e| e["host"] == "pc");
            record["patch_reason"] = earlier_pc.map_or(Value::Null, |e| e["patch_reason"].clone());
            record["patch_detail"] = earlier_pc.map_or(Value::Null, |e| e["patch_detail"].clone());
            if pc.is_some() {
                entry["patch_reason"] = Value::Null;
                entry["patch_detail"] = Value::Null;
            }
        }
        if let Some(p) = pc {
            entry["egress_lines"] = Value::Null;
            entry["pc_config"] = json!(p.config);
            entry["limits"] = pc::limits_member(q);
            record["limits"] = pc::limits_member(q);
        }
    }
    attempts.push(entry);
    record["attempts"] = json!(attempts);
    // The sum of the launches' CPU, the earlier ones' from the first write (R64).
    record["cpu_seconds"] = cpu_sum(&record["attempts"]);
    mirror(&mut record, false);
    let not_launched = |mut record: Value, which: NotLaunched| {
        record["state"] = json!("failed");
        record["unmet"] = json!(which.unmet());
        record["cause"] = which.cause().to_value();
        record["end"] = json!(stamp(SystemTime::now()));
        // The text went to no launch.
        record["attempts"][earlier.len()]["continued"] = json!(false);
        mirror(&mut record, false);
        let saved = persist(&q.out, &record);
        (record, false, saved)
    };
    // The session `start_run` named is the first launch's.
    let before = object.session.as_deref().filter(|_| earlier.is_empty());
    let (Ok(session), Ok(unit)) = (
        resume
            .or(before)
            .map_or_else(|| new_session_id(s), |r| Ok(r.to_owned())),
        new_session_id(s),
    ) else {
        return not_launched(record, NotLaunched::SessionId);
    };
    let unit = format!("ap-run-{unit}.scope");
    // The `agy` and `codex` CLIs name a fresh session themselves (`init` / `thread.started`).
    let names_itself = match q.runtime {
        Runtime::Agy => resume.is_none(),
        Runtime::Codex => true,
        Runtime::Claude => false,
    };
    if !names_itself {
        record["session"] = json!(session);
    }
    // An `agy` or `codex` stage's home: the record's on a resume, else a new one named by the fresh id.
    // A launch on the PC has no home here: its PC-side home is the PC's own (R59, R79).
    let agy_existing_home = agy_resume
        .map(|(h, _, _)| h)
        .or(q.home.as_deref())
        .filter(|_| pc.is_none());
    let home = match q.runtime {
        _ if pc.is_some() => None,
        Runtime::Agy => Some(match agy_existing_home {
            Some(home) => PathBuf::from(home),
            None => Path::new(account).join("homes").join(&session),
        }),
        Runtime::Codex => Some(Path::new(account).join("homes").join(&session)),
        Runtime::Claude => None,
    };
    if let Some(home) = &home {
        record["home"] = json!(home);
    }
    // A stage with `limits` runs in its home of the launch: a Claude stage's `<account>/homes/<session>`
    // (a new session's, or the one of the session it continues), an `agy` or `codex` stage's own home
    // above (`specs/ap/run-limits.md` R14, `specs/ap/run.md` R67).
    let stage_home = pc.is_none().then(|| match (&home, q.runtime) {
        (Some(home), Runtime::Agy | Runtime::Codex) => home.clone(),
        _ => Path::new(account).join("homes").join(&session),
    });
    if let Some(home) = &stage_home {
        record["home"] = json!(home);
    }
    // The stage's view of the host (R16), and the hidden paths of this launch as they exist when
    // it is prepared: those a bind of the launch holds or lies in, but the one shown (R7, R10).
    let workspace_root = effective_workspace_root(s);
    let view = if pc.is_none() {
        view(q, &q.limits, &workspace_root, hooks)
    } else {
        Default::default()
    };
    let hidden = match &stage_home {
        Some(home) => {
            let l = &q.limits;
            let mut targets = view.targets.clone();
            targets.push(account.to_owned());
            targets.extend(l.targets());
            targets.push(lossy(home));
            l.hidden(&workspace_root, &targets)
        }
        None => vec![],
    };
    if let Some(home) = &stage_home {
        let l = &q.limits;
        let paths: Vec<&String> = hidden.iter().map(|(p, _)| p).collect();
        let mut writable = vec![home.to_string_lossy().into_owned()];
        writable.extend(l.writable().into_iter().map(str::to_owned));
        let mut limits = json!({"scratch": l.scratch, "writable": writable,
            "bwrap": BWRAP, "hidden": paths, "view": view.sources});
        for (k, v) in &l.given {
            limits[k] = v.clone();
        }
        // The stage's proxy and the names its role reaches (R7, R17, R18).
        if let Some(proxy) = proxy {
            limits["egress"] = proxy.member();
        }
        record["limits"] = limits;
    }
    record["unit"] = json!(unit);
    mirror(&mut record, false);
    // The run's own stream and error files, emptied for a next account's attempt.
    let empty = |mut f: &File| {
        f.set_len(0)?;
        f.seek(SeekFrom::Start(0))?;
        f.try_clone()
    };
    // A launch on the PC reads one payload on its standard input (R59).
    let _release_place = ReleasePlace(pc);
    let mut staged = None;
    let prompt = match pc {
        Some(p) => {
            // The CLI's own words, no leading `--` (R59, R79): `agy` holds the placeholder of its
            // prompt, which the PC's side replaces with the payload's CLI input.
            let mut words = vec![];
            match q.runtime {
                Runtime::Claude => claude_args(q, &mut words, resume, &session),
                Runtime::Agy => words = agy_args(q, None, Some(pc::AGY_PROMPT)),
                Runtime::Codex => words = codex_args(q),
            }
            match pc::stage(s, q, p, (lead, ask), &session, &words[1..]) {
                Ok(made) => match made.input.try_clone() {
                    Ok(input) => {
                        staged = Some(made);
                        Ok(input)
                    }
                    Err(_) => Err(NotLaunched::Stage(pc::StageErr::InputClone)),
                },
                Err(err) => Err(NotLaunched::Stage(err)),
            }
        }
        None => input(q, lead, ask).map_err(|_| NotLaunched::PromptIo),
    };
    let prompt = match prompt {
        Ok(f) => f,
        Err(which) => return not_launched(record, which),
    };
    let Ok(stdout) = empty(output) else {
        return not_launched(record, NotLaunched::StreamFile);
    };
    let Ok(stderr) = empty(errs) else {
        return not_launched(record, NotLaunched::ErrFile);
    };
    let reader = output;
    // The record names the session BEFORE the launch.
    if !persist(&q.out, &record) {
        return not_launched(record, NotLaunched::RecordWrite);
    }
    if let (Some(home), None, Runtime::Agy) = (&home, agy_existing_home, q.runtime)
        && make_home(account, home).is_err()
    {
        return not_launched(record, NotLaunched::AgyHomeCreate);
    }
    if let Some(fault) = ready {
        return not_launched(record, fault);
    }
    // A key launch: its key, read and examined before any home is made for it (R54).
    let mut key = None;
    if let Some(file) = key_file {
        match key_of(s, q, file, account) {
            Ok(found) => key = Some(found),
            Err(fault) => {
                record["auth_fault"] = json!(fault);
                return not_launched(record, NotLaunched::ApiKeyRefused);
            }
        }
    }
    // The home: made for a new session; the names its binds cover hold no link; then the derived
    // sign-in (Claude without `refreshToken`; `agy` without `refresh_token`, never binding raw
    // host `/root/.gemini`) (R14, R15).
    let mut sign = None;
    let mut agy_sign = None;
    let mut agy_renewal_failed = false;
    let mut codex_sign = None;
    if let (Some(home), Runtime::Claude) = (&stage_home, q.runtime) {
        if resume.is_none() && make_stage_home(home).is_err() {
            return not_launched(record, NotLaunched::ClaudeHome);
        }
        if !plain_names(home) {
            return not_launched(record, NotLaunched::ClaudeHomeUnsafe);
        }
        // A key launch derives no sign-in and calls no `claude auth status` (R55).
        let read = if key.is_some() {
            Reading::Absent
        } else {
            reading(s, account, renewed)
        };
        match read {
            Reading::Absent => (),
            Reading::Unfit => return not_launched(record, NotLaunched::ClaudeSignInUnfit),
            Reading::Derived(text) => match SignIn::create(sign_in_path(home), text, s.now()) {
                Ok(made) => sign = Some(made),
                Err(_) => return not_launched(record, NotLaunched::ClaudeSignInWrite),
            },
        }
    } else if let (Some(home), Runtime::Agy) = (&stage_home, q.runtime) {
        if prepare_agy_limited_home(home).is_err() {
            return not_launched(record, NotLaunched::AgyHomePrepare);
        }
        let src = lossy(&Path::new(account).join(".gemini").join(AGY_TOKEN));
        let Ok(bytes) = s.read(&src) else {
            return not_launched(record, NotLaunched::AgyTokenUnreadable);
        };
        // A token that ends within the launch's bound is renewed on a copy first (R21).
        let (bytes, failed) = agy_renewal(s, home, bytes, q.timeout);
        agy_renewal_failed = failed;
        let Some(derived) = derive_agy(&bytes) else {
            return not_launched(record, NotLaunched::AgyTokenInvalid);
        };
        match SignIn::create(agy_sign_in_path(home), derived, s.now()) {
            Ok(made) => agy_sign = Some(made),
            Err(_) => return not_launched(record, NotLaunched::AgyTokenWrite),
        }
    } else if let (Some(home), Runtime::Codex) = (&stage_home, q.runtime) {
        if make_stage_home(home).is_err() {
            return not_launched(record, NotLaunched::CodexHome);
        }
        if create_codex_auth_mount(home).is_err() {
            return not_launched(record, NotLaunched::CodexAuthMount);
        }
        // Snapshot the invoking user's global Codex configuration into the isolated home.
        let limits = &q.limits;
        let global_config = Path::new(&limits.home).join(".codex/config.toml");
        match std::fs::read(global_config) {
            Ok(config) => {
                if std::fs::write(home.join("config.toml"), config).is_err() {
                    return not_launched(record, NotLaunched::CodexConfigWrite);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return not_launched(record, NotLaunched::CodexConfigRead),
        }
        let src = lossy(&Path::new(account).join("auth.json"));
        let Ok(bytes) = s.read(&src) else {
            return not_launched(record, NotLaunched::CodexAuthUnreadable);
        };
        let Some(derived) = derive_codex(&bytes) else {
            return not_launched(record, NotLaunched::CodexAuthInvalid);
        };
        match SignIn::create(codex_sign_in_path(home), derived, s.now()) {
            Ok(made) => codex_sign = Some(made),
            Err(_) => return not_launched(record, NotLaunched::CodexAuthWrite),
        }
    }
    let mut argv = args(&[
        "systemd-run",
        "--scope",
        "--quiet",
        "--collect",
        &format!("--unit={unit}"),
        &format!("--slice={SLICE}"),
        "-p",
        &format!("RuntimeMaxSec={}s", q.timeout + GRACE),
        "-p",
        "TimeoutStopSec=10s",
    ]);
    let mut env = q.base_env.clone();
    let cli = argv.len();
    match q.runtime {
        _ if pc.is_some() => {
            // The words of the PC's side (R59, R79); the launch's environment is the four
            // variables a `tailscale` child gets, and nothing else of this host.
            if let (Some(p), Some(made)) = (pc, &staged) {
                argv.push("--".into());
                argv.extend(pc::launch_words(p, made));
            }
            env = pc::environment(s);
        }
        Runtime::Claude => {
            claude_args(q, &mut argv, resume, &session);
            // The CLI's configuration directory is its home of the launch, never the account.
            let Some(dir) = stage_home.as_deref() else {
                return not_launched(record, NotLaunched::ClaudeHomeMissing);
            };
            env.push((
                "CLAUDE_CONFIG_DIR".into(),
                dir.to_string_lossy().into_owned(),
            ));
            // The key is in the process's environment and nowhere else (R55).
            if let Some(key) = key.take() {
                env.push(("ANTHROPIC_API_KEY".into(), key));
            }
        }
        Runtime::Agy => {
            argv.extend(agy_args(q, resume, agy_resume.map(|(_, p, _)| p)));
            // The stage's home is the CLI's `HOME`, in place of the caller's.
            env.retain(|(k, _)| k != "HOME");
            env.push((
                "HOME".into(),
                home.as_deref()
                    .and_then(Path::to_str)
                    .unwrap_or_default()
                    .into(),
            ));
            env.push(("AGY_CLI_DISABLE_AUTO_UPDATE".into(), "1".into()));
            // `HOME` is the stage's own home, so the toolchain's and Git's files of the passwd home
            // are named by variables, each unless the request's `env` gave it (`specs/ap/run.md`
            // R49); the state of `gh` only to a stage whose `limits` show it.
            if let Some(passwd) = s.home() {
                let shown = q.limits.show;
                let at = |rel: &str| lossy(&passwd.join(rel));
                let given = [
                    ("RUSTUP_HOME", at(".rustup"), true),
                    ("GIT_CONFIG_GLOBAL", at(".gitconfig"), true),
                    ("GH_CONFIG_DIR", at(".config/gh"), shown),
                ];
                for (name, value, wanted) in given {
                    if wanted && variable(&q.base_env, name).is_none() {
                        env.push((name.into(), value));
                    }
                }
            }
        }
        Runtime::Codex => {
            argv.extend(codex_args(q));
            env.push((
                "CODEX_HOME".into(),
                home.as_deref().map(lossy).unwrap_or_default(),
            ));
        }
    }
    if pc.is_none() {
        let limits = &q.limits;
        let scratch = limits.scratch.as_str();
        // After `systemd-run … --`, in front of the CLI: its own user namespace, in which it can
        // make no other, and its own pid namespace (no other stage in its `/proc`); a root built
        // from nothing but the view of R16, everything read-only but the launch's home, the
        // scratch directory and the paths the request names, no capability (R5); temporary files
        // and builds go to the scratch directory (R6).
        let mut bwrap = args(&[BWRAP, "--unshare-user", "--disable-userns", "--unshare-pid"]);
        bwrap.extend(view.words.iter().cloned());
        bwrap.extend(args(&["--dev", "/dev", "--proc", "/proc"]));
        bwrap.extend(args(&["--ro-bind", "/proc/sys", "/proc/sys"]));
        match (&stage_home, q.runtime) {
            // An `agy` stage sees of its account's `.gemini` only `AGENTS.md` and `GEMINI.md`
            // (when regular files), plus its own home, its derived token (no raw `/root/.gemini`,
            // no `refresh_token`), and RO skills (R5, R14).
            (Some(home), Runtime::Agy) => {
                if let Some(derived) = agy_sign.as_ref() {
                    bwrap.extend(agy_home_words(account, home, &limits.home, &derived.path));
                }
            }
            // A Codex stage sees of its account only its own home and its derived `auth.json`
            // without `refresh_token` (`specs/ap/run.md` R67).
            (Some(home), Runtime::Codex) => {
                if let Some(derived) = codex_sign.as_ref() {
                    bwrap.extend(codex_home_words(account, home, &derived.path));
                }
            }
            _ => bwrap.extend(args(&["--bind", account, account])),
        }
        bwrap.extend(args(&["--bind", scratch, scratch]));
        bwrap.extend(limits.named());
        // Each account of the request hidden but the home of the launch (R5, R14, R15).
        if let (Some(home), Runtime::Claude) = (&stage_home, q.runtime) {
            bwrap.extend(home_words(
                &q.accounts,
                account,
                home,
                &limits.home,
                sign.is_some(),
            ));
        }
        // After the binds: the host's credentials and sockets, hidden (R10).
        bwrap.extend(hiding(&hidden));
        // The root of the view itself, read-only after its last mount (R5).
        bwrap.extend(args(&["--remount-ro", "/"]));
        bwrap.extend(args(&["--cap-drop", "ALL", "--chdir", &q.cwd, "--"]));
        argv.splice(cli + 1..cli + 1, bwrap);
        env.retain(|(k, _)| {
            k != "TMPDIR" && k != "CARGO_TARGET_DIR" && k != "CHECK_FIXTURE_BASE" && k != "AP_DOOR"
        });
        env.push(("TMPDIR".into(), format!("{scratch}/tmp")));
        env.push(("CARGO_TARGET_DIR".into(), format!("{scratch}/target")));
        env.push(("CHECK_FIXTURE_BASE".into(), format!("{scratch}/fixtures")));
        if let Some(cache) = &view.bun_cache
            && !env.iter().any(|(k, _)| k == "BUN_INSTALL_CACHE_DIR")
        {
            env.push(("BUN_INSTALL_CACHE_DIR".into(), cache.clone()));
        }
        // The stage's door, beside its scratch directory (R13).
        env.push(("AP_DOOR".into(), crate::door::path_of(scratch)));
        // The stage's proxy, in place of any the caller or the request names; no name passes by
        // it (R17).
        env.retain(|(k, _)| !PROXY_VARIABLES.contains(&k.as_str()));
        if let Some(proxy) = proxy {
            for name in &PROXY_VARIABLES[..4] {
                env.push(((*name).into(), proxy.url()));
            }
        }
    }
    let started = s.now();
    let namespace = proxy.and_then(egress::Proxy::namespace);
    // An author's launch on the PC owes its patch until the PC has answered (R88).
    let owed = match (pc, &staged) {
        (Some(p), Some(made)) if pc::author(&q.role) => {
            match pc::owe(s, q, p, &made.nonce, &unit) {
                Ok(owed) => Some(owed),
                Err(detail) => {
                    // Refused as an owed patch; nothing is launched (R88 (d)).
                    record["state"] = json!("failed");
                    record["unmet"] = json!("pc_patch_owed");
                    record["cause"] = CauseCode::DebtWriteFailed.to_value();
                    record["host_reason"] = json!("pc_patch_owed");
                    record["patch"] = Value::Null;
                    record["patch_reason"] = Value::Null;
                    record["patch_detail"] = json!(detail);
                    record["unit"] = Value::Null;
                    record["session"] = Value::Null;
                    record["attempts"] = json!([]);
                    record["end"] = json!(stamp(SystemTime::now()));
                    let saved = persist(&q.out, &record);
                    return (record, false, saved);
                }
            }
        }
        _ => None,
    };
    let mut child = match launch_in(s, namespace, &argv, &env, &q.cwd, [prompt, stdout, stderr]) {
        Ok(child) => child,
        Err(_) => {
            if let Some(owed) = owed {
                owed.settle();
            }
            return not_launched(record, NotLaunched::Spawn);
        }
    };
    // A reviewer's stage ends at its first result; an implementer's or a fixer's only
    // at the CLI's exit or the bound, because a result is not final while a shell it started lives.
    // An `agy` launch that resumes its conversation in the same call (R70) reads the conversation's
    // cumulative usage, which includes both earlier records (`q.spent`) and the first launch's
    // tokens (`prev`), so `seen.spent` subtracts both before `add_usage` sums the launches.
    let agy_spent = match (q.spent, agy_resume) {
        (Some(base), Some((_, _, prev))) => {
            Some(std::array::from_fn(|i| base[i].saturating_add(prev[i])))
        }
        (spent, _) => spent,
    };
    let agy_before = q.spent.map_or(0, |t| t.iter().sum::<u64>())
        + if agy_resume.is_some() {
            tally.last.get()
        } else {
            0
        };
    let mut seen = Seen {
        first_only: first_result(&q.role),
        runtime: q.runtime,
        spent: agy_spent,
        ceiling: q.token_ceiling,
        before: tally.call.get(),
        agy_before,
        ..Seen::default()
    };
    let (mut offset, mut partial, mut kept) = (0, vec![], true);
    let (mut err_offset, mut err_partial, mut err_skip) = (0u64, vec![], false);
    let mut place_locked = pc.is_none();
    // The launch's CPU is read every 30 seconds from its start, for every launch (R64).
    let mut cpu_last = started;
    let mut exit_code: Option<i32> = None;
    let end = loop {
        let exited = match child.try_wait() {
            Ok(None) => false,
            Ok(Some(status)) => {
                exit_code = status.code();
                true
            }
            Err(_) => true,
        };
        if !place_locked
            && let (Some(p), Some(made)) = (pc, &staged)
            && saw_pc_locked(
                errs,
                &mut err_offset,
                &mut err_partial,
                &mut err_skip,
                &made.nonce,
            )
        {
            p.release_hold();
            place_locked = true;
        }
        follow(reader, &mut offset, &mut partial, &mut seen);
        kept &= named(&q.out, &mut record, &seen);
        if seen.over() {
            break End::Ceiling;
        }
        if seen.done() {
            break End::Result;
        }
        if exited {
            break if s.now().duration_since(started) >= bound {
                End::Timeout
            } else {
                End::Exit
            };
        }
        if s.now().duration_since(started) >= bound {
            break End::Timeout;
        }
        if s.now().duration_since(cpu_last) >= CPU_READING {
            read_cpu(&*s, &unit, &mut record, earlier.len());
            cpu_last = s.now();
        }
        // The derived sign-in follows the account's, read again every 30 seconds (R15).
        if let Some(sign) = &mut sign
            && s.now().duration_since(sign.last) >= READING
        {
            if let Reading::Derived(text) = reading(s, account, renewed) {
                sign.rewrite(text);
            }
            sign.last = s.now();
        }
        s.pause(Duration::from_millis(100));
    };
    // A last reading before the stop, after which the scope is collected (R64).
    read_cpu(&*s, &unit, &mut record, earlier.len());
    let stopped = stop(s, &unit, &mut child);
    // The launch has ended: its pending-place hold and derived sign-in go (R15, R58, R67).
    if let Some(p) = pc {
        p.release_hold();
    }
    drop(sign);
    drop(agy_sign);
    drop(codex_sign);
    // `stopped` is true only after `stop()` called `systemctl stop`, reaped `child`, and
    // `ended()` confirmed `systemctl is-active` no longer reports the scope alive (R24).
    if stopped
        && pc.is_none()
        && q.runtime == Runtime::Claude
        && let Some(home) = &stage_home
    {
        remove_stage_caches(account, &session, home);
    }
    // An author's one patch, fetched once the launch on the PC has ended (R84): before the lines,
    // since it ends what still runs there and holds the key's lock (R88).
    let fetched = match (pc, &staged) {
        (Some(p), Some(made)) if pc::author(&q.role) => {
            Some(pc::take_patch(s, &p.stages, &p.key, &made.nonce))
        }
        _ => None,
    };
    // The proxy's lines of a launch on the PC, fetched once the launch has ended (R60).
    if let (Some(p), Some(made)) = (pc, &staged) {
        let lines = pc::fetch(s, q, p, &made.nonce);
        record["attempts"][earlier.len()]["egress_lines"] = json!(lines);
    }
    // The writer is stopped: the stream is read to its end, a last line without newline included.
    loop {
        let read = offset;
        follow(reader, &mut offset, &mut partial, &mut seen);
        if offset == read {
            break;
        }
    }
    if !partial.is_empty() {
        seen.line(&partial);
    }
    kept &= named(&q.out, &mut record, &seen);
    // A pending Codex `error` with no turn end after it becomes a failed turn's result when the
    // CLI ended by itself (`specs/ap/run.md` R68).
    if matches!(end, End::Exit)
        && seen.results.is_empty()
        && let Some(message) = seen.codex_error.take()
    {
        seen.push_codex_failed(Value::String(message));
    }
    // The bound decides for every role: a result read during the shutdown gives the saved answer
    // and `expect_met`, never another state.
    let timed_out = matches!(end, End::Timeout);
    record["end"] = json!(stamp(SystemTime::now()));
    record["results"] = json!(seen.results.len());
    let mut write_failed = false;
    let mut is_error_result = false;
    let state = match chosen(q, &seen) {
        None if timed_out => "timeout",
        None => {
            record["unmet"] = json!("result_event");
            "failed"
        }
        Some(e) => {
            is_error_result = e["is_error"] == true;
            // A tool run in this launch or in an earlier one of the call counts (R17).
            let worked = seen.worked || earlier.iter().any(|a| a["worked"] == true);
            let judged = judge(q, &mut record, &seen, e, &mut write_failed, worked);
            record["expect_met"] = json!(judged == "ok");
            // A session that never exits keeps its last answer, but its state is the bound's.
            if timed_out { "timeout" } else { judged }
        }
    };
    record["state"] = json!(state);
    // The ceiling ends the call: the launch is a failed one of its own cause, never moved,
    // continued or resumed (R86).
    if let (true, Some(limit)) = (seen.over(), q.token_ceiling) {
        record["state"] = json!("failed");
        record["unmet"] = json!("token_ceiling");
        record["token_ceiling"] = json!({"limit": limit, "spent": seen.total()});
    }
    tally.call.set(seen.total());
    tally.last.set(seen.streamed);
    if !stopped {
        // Something of the stage may still live: never `ok`.
        record["state"] = json!("failed");
        record["unmet"] = json!("stop");
    }
    record["limit"] = match q.runtime {
        Runtime::Claude => limit_of(seen.limit.as_ref()),
        Runtime::Agy | Runtime::Codex => Value::Null,
    };
    // The patch of an author whose launch on the PC ended `ok` is applied to `cwd`, or refused with
    // `cwd` as it was; one that is not applied is kept apart, named with the launch's state (R84,
    // R88). Whatever ended the launch, the screen comes first (R88 (f)).
    let mut bytes_not_held = false;
    let mut disp = PatchDisposition {
        drop_pc: false,
        settle: !matches!(
            fetched,
            Some(pc::Fetched::Silent | pc::Fetched::Busy | pc::Fetched::Slow)
        ),
    };
    if let (Some(fetched), Some(made)) = (fetched, &staged) {
        let ok = record["state"] == "ok";
        let mut head = None;
        let mut fe_hits: Vec<String> = Vec::new();
        let (reason, detail, unsettled) = match fetched {
            pc::Fetched::Patch {
                bytes,
                after_restart,
            } if bytes.is_empty() && !ok => {
                if after_restart {
                    record["patch_after_restart"] = json!(true);
                    record["patch_empty_file_count"] = json!(0);
                    record["patch_empty_files"] = json!([]);
                }
                (Some("launch"), None, Some(bytes))
            }
            pc::Fetched::Patch {
                bytes,
                after_restart,
            } => {
                if after_restart {
                    let (count, paths) = pc::empty_files(&bytes);
                    record["patch_after_restart"] = json!(true);
                    record["patch_empty_file_count"] = json!(count);
                    record["patch_empty_files"] = json!(paths);
                }
                if !bytes.is_empty() {
                    head = pc::head(s, &q.cwd);
                }
                let applied = match pc::screened(s, &q.cwd, &bytes, &q.instruction_files) {
                    Ok(patch) if ok => {
                        if let Some(fe) = &q.front_end_list {
                            let mut hits: Vec<String> = patch
                                .entries
                                .iter()
                                .filter(|e| fe.matches(&e.path))
                                .map(|e| e.path.clone())
                                .collect();
                            hits.sort();
                            hits.dedup();
                            fe_hits = hits;
                        }
                        if !fe_hits.is_empty() {
                            Err(pc::PatchErr::of("front_end_not_yours"))
                        } else {
                            pc::apply(s, q, made, &patch)
                                .map(|member| (member, patch.top, patch.entries))
                                .map_err(pc::PatchErr::of)
                        }
                    }
                    Ok(_) => Err(pc::PatchErr::of("not_ok")),
                    Err(err) => Err(err),
                };
                match applied {
                    Ok((mut patch, top, entries)) => {
                        if let Some(head) = &head {
                            patch["screened_head"] = json!(head);
                        }
                        record["patch"] = patch;
                        let (applied_disp, sync_detail) = settle_applied_patch(
                            &q.out,
                            &made.nonce,
                            &pc::aside(s, &made.nonce),
                            &bytes,
                            (&top, &entries),
                        );
                        bytes_not_held =
                            !bytes.is_empty() && applied_disp.drop_pc && sync_detail.is_none();
                        disp = applied_disp;
                        (None, sync_detail, None)
                    }
                    Err(err) => (Some(err.reason), err.detail, Some(bytes)),
                }
            }
            pc::Fetched::Gone if offset > 0 => (Some("pc_patch_lost"), None, None),
            pc::Fetched::Gone => (Some("launch"), None, None),
            pc::Fetched::Silent | pc::Fetched::Busy | pc::Fetched::Slow => {
                (Some("pc_patch_waiting"), None, None)
            }
            pc::Fetched::Kept(path) => (
                Some("pc_patch_kept_on_pc"),
                Some(pc::sanitize_detail(&path)),
                None,
            ),
            pc::Fetched::Bad(reason) => (Some(reason), None, None),
        };
        if let Some(bytes) = unsettled {
            let held = if bytes.is_empty() {
                None
            } else {
                let aside = pc::aside(s, &made.nonce);
                hold_patch(&q.out, &made.nonce, &aside, &bytes)
            };
            disp = patch_disposition(PatchOutcome {
                empty: bytes.is_empty(),
                applied: false,
                applied_synced: false,
                held_synced: held.is_some(),
            });
            if let Some(held) = held {
                let state = patch_state(&record);
                record["patch"] = keep_patch(&q.out, held, &bytes, state, head.as_deref());
            }
        }
        let mut fe_detail = detail;
        if reason == Some("front_end_not_yours") && !fe_hits.is_empty() {
            let kept_path = record["patch"]["path"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{}.patch", q.out));
            let excludes = fe_hits
                .iter()
                .map(|p| format!("--exclude={}", shell_arg(&escape_git_apply_pattern(p))))
                .collect::<Vec<_>>()
                .join(" ");
            let apply_rest = format!("git apply {excludes} {}", shell_arg(&kept_path));
            let shown: Vec<String> = fe_hits.into_iter().take(20).collect();
            let message = crate::policy::front_end_refusal_line(&q.front_end_writers);
            let msg = format!("{message} Rest: {apply_rest}");
            record["front_end_not_yours"] = json!({
                "model": q.model,
                "paths": shown,
                "message": message,
                "apply_rest": apply_rest,
            });
            record["state"] = json!("failed");
            record["unmet"] = json!("front_end_not_yours");
            fe_detail = Some(pc::sanitize_detail(&msg));
        }
        record["patch_reason"] = json!(reason);
        record["patch_detail"] = json!(fe_detail);
        record["attempts"][earlier.len()]["patch_reason"] = json!(reason);
        record["attempts"][earlier.len()]["patch_detail"] = json!(fe_detail);
        if let Some(d) = &fe_detail
            && let Some(r) = reason
        {
            eprintln!("ap run: {}: patch_reason {r} ({d})", record_path(&q.out));
        }
    }
    let patch_level_cause = record
        .get("patch_reason")
        .and_then(Value::as_str)
        .and_then(patch_cause);
    let cause = if record["state"] == "ok" && patch_level_cause.is_none() {
        None
    } else if !stopped {
        Some(CauseCode::StopUnconfirmed)
    } else if seen.over() && q.token_ceiling.is_some() {
        Some(CauseCode::TokenCeiling)
    } else if let Some(c) = patch_level_cause {
        Some(c)
    } else if pc.is_some() && matches!(end, End::Exit) && exit_code == Some(255) {
        Some(CauseCode::ConnectionLost)
    } else if timed_out {
        Some(CauseCode::Timeout)
    } else if record["state"] == "cut" {
        Some(CauseCode::RateLimitCut)
    } else if record["state"] == "failed" {
        let no_turn = matches!(record["turns"].as_u64(), None | Some(0));
        if agy_renewal_failed && no_turn {
            Some(CauseCode::AgyRenewalFailed)
        } else if record["auth_fault"] == "sign_in_revoked" {
            Some(CauseCode::SignInRevoked)
        } else if record["unmet"] == "write" {
            Some(CauseCode::AnswerWriteFailed)
        } else if record["unmet"] == "result_event" {
            Some(CauseCode::NoResultEvent)
        } else if is_error_result && record["turns"].as_u64() == Some(0) {
            Some(CauseCode::NoTurn)
        } else {
            Some(CauseCode::ErrorResult)
        }
    } else if record["state"] == "no_result" {
        Some(match record["unmet"].as_str() {
            Some("answer") => CauseCode::EmptyAnswer,
            Some("first_line") => CauseCode::FirstLineMismatch,
            Some("no_tool_call") => CauseCode::NoToolCall,
            _ => CauseCode::EmptyAnswer,
        })
    } else {
        None
    };
    record["cause"] = cause.map_or(Value::Null, CauseCode::to_value);
    mirror(&mut record, seen.worked);
    let saved = persist(&q.out, &record);
    let may_settle = saved || !bytes_not_held;
    if !saved && owed.is_some() {
        let what = if let Some(path) = record["patch"]["path"].as_str()
            && record["patch"]["applied"] == false
        {
            format!("; the patch is kept as {path}")
        } else if let Some(d) = record["patch_detail"].as_str()
            && record["patch_reason"] == "pc_patch_kept_on_pc"
        {
            format!("; the tree is kept on the PC as {d}")
        } else if let Some(d) = record["patch_detail"].as_str()
            && !record["patch"].is_null()
        {
            format!(" ({d})")
        } else {
            String::new()
        };
        eprintln!(
            "ap run: {}{what} (the record could not be written)",
            record_path(&q.out)
        );
    }
    if may_settle
        && disp.drop_pc
        && let (Some(p), Some(made)) = (pc, &staged)
    {
        pc::drop_patch(s, &p.stages, &p.key, &made.nonce);
    }
    if may_settle && let Some(owed) = owed.filter(|_| disp.settle) {
        owed.settle();
    }
    (record, seen.worked, saved && kept && !write_failed)
}
/// Repositories whose author runs open a `run` object and carry branch lineage even without an
/// `intent` (`specs/ap/run-object.md` R1, R7).
const LINEAGE_REPOS: [&str; 2] = [
    "park-kyungchan/lifecycle-platform",
    "park-kyungchan/academy-platform",
];
static LINEAGE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Clone, Debug)]
struct Lineage {
    repository: String,
    branch: Option<String>,
    branch_end: Option<String>,
    base: Option<String>,
    tree: Option<String>,
    policy_installed: Option<String>,
    why: Option<&'static str>,
    trace_id: Option<String>,
}
impl Lineage {
    fn member(&self) -> Value {
        json!({
            "repository": self.repository,
            "branch": self.branch,
            "branch_end": self.branch_end,
            "base": self.base,
            "tree": self.tree,
            "policy_installed": self.policy_installed,
            "why": self.why,
        })
    }
}
/// Whether a branch name satisfies Git's ref-format rules in one line of printable non-space ASCII
/// (`specs/ap/run-object.md` R7).
fn valid_branch_name(branch: &str) -> bool {
    if branch.is_empty()
        || branch == "@"
        || branch == "HEAD"
        || branch.starts_with(['/', '-'])
        || branch.ends_with('/')
    {
        return false;
    }
    if !branch.bytes().all(|b| (b'!'..=b'~').contains(&b)) {
        return false;
    }
    if branch.contains("..") || branch.contains("@{") || branch.contains("//") {
        return false;
    }
    if branch
        .bytes()
        .any(|b| matches!(b, b'~' | b'^' | b':' | b'?' | b'*' | b'[' | b'\\'))
    {
        return false;
    }
    branch
        .split('/')
        .all(|c| !c.is_empty() && !c.starts_with('.') && !c.ends_with('.') && !c.ends_with(".lock"))
}
/// Reads branch lineage before the first launch for `implementer` and `fixer` runs in one of the
/// two platform repositories (`specs/ap/run-object.md` R1, R7).
fn lineage_start(s: &mut impl System, q: &Request) -> Option<Lineage> {
    if !pc::author(&q.role) {
        return None;
    }
    let clean = base_env(s, &[]);
    let inside = git_lineage(
        s,
        &clean,
        &q.cwd,
        &["rev-parse", "--is-inside-work-tree"],
        true,
    )
    .ok()?;
    if !inside.success || std::str::from_utf8(&inside.stdout).ok()?.trim() != "true" {
        return None;
    }
    let remote = git_lineage(s, &clean, &q.cwd, &["remote", "get-url", "origin"], true).ok()?;
    if !remote.success {
        return None;
    }
    let url = String::from_utf8(remote.stdout).ok()?;
    let url = url.strip_suffix('\n').unwrap_or(&url);
    let repository = crate::check::github(url)?;
    if !LINEAGE_REPOS.contains(&repository.as_str()) {
        return None;
    }
    let base = git_lineage(
        s,
        &clean,
        &q.cwd,
        &["rev-parse", "-q", "--verify", "HEAD^{commit}"],
        true,
    )
    .ok()
    .filter(|r| r.success)
    .and_then(|r| String::from_utf8(r.stdout).ok())
    .map(|o| o.strip_suffix('\n').unwrap_or(&o).to_owned())
    .filter(|o| {
        matches!(o.len(), 40 | 64)
            && o.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    });
    let sym = git_lineage(
        s,
        &clean,
        &q.cwd,
        &["symbolic-ref", "--quiet", "HEAD"],
        true,
    );
    let (branch, why, trace_id) = match sym {
        Ok(r) if r.success => match String::from_utf8(r.stdout) {
            Ok(raw) => {
                let raw = raw.strip_suffix('\n').unwrap_or(&raw);
                match raw.strip_prefix("refs/heads/") {
                    Some(b) => {
                        let branch = Some(b.to_owned());
                        if !valid_branch_name(b) {
                            (branch, Some("name_form"), None)
                        } else {
                            let candidate = format!("branch:{repository}#{b}");
                            if candidate.len() > 128 {
                                (branch, Some("too_long"), None)
                            } else {
                                (branch, None, Some(candidate))
                            }
                        }
                    }
                    None => (None, Some("name_form"), None),
                }
            }
            Err(_) => (None, Some("name_form"), None),
        },
        Ok(r) if r.exit == Some(1) => (None, Some("detached"), None),
        Ok(_) => (None, Some("unread"), None),
        Err(_) => (None, Some("unread"), None),
    };
    let policy_installed = s
        .read(POLICY_DEFAULT)
        .ok()
        .filter(|b| b.len() as u64 <= LIMIT)
        .map(|b| digest(&b));
    Some(Lineage {
        repository,
        branch,
        branch_end: None,
        base,
        tree: None,
        policy_installed,
        why,
        trace_id,
    })
}
/// Resolves an author lineage run's intent from `cwd` using the same rule as `ap measure sessions`
/// (`specs/ap/measure.md` R5), bounded to 5 s total; returns `None` on any failure and never
/// refuses the run.
fn resolve_lineage_intent(s: &mut impl System, store: Option<&str>, cwd: &str) -> Option<String> {
    let deadline = std::time::Instant::now() + Duration::from_millis(LINEAGE_INTENT_MS);
    let mut q = json!({
        "object_type": "intent",
        "select": ["directory"],
        "limit": store::BULK_PAGE,
    });
    let mut found = vec![];
    loop {
        let remaining = deadline
            .checked_duration_since(std::time::Instant::now())
            .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
            .unwrap_or(0);
        if remaining == 0 {
            return None;
        }
        let v = store::call_in(s, store, &["search"], &q, (0, remaining)).ok()?;
        let r = &v["result"];
        for o in r["objects"].as_array()? {
            let key = o["id"]["native_key"].as_str()?;
            let fields = o["head"]["fields"].as_object()?;
            found.push((key.to_owned(), store::values(fields)));
        }
        match &r["continuation"] {
            Value::Null => return crate::measure::intent_of(&found, cwd, ""),
            c if c == &q["continuation"] => return None,
            c => q["continuation"] = c.clone(),
        }
    }
}
/// Reads the branch at the end of the run and returns it only when it differs from the start
/// branch (`specs/ap/run-object.md` R8).
fn lineage_branch_end(
    s: &mut impl System,
    cwd: &str,
    start_branch: Option<&str>,
) -> Option<String> {
    let clean = base_env(s, &[]);
    let sym = git_lineage(s, &clean, cwd, &["symbolic-ref", "--quiet", "HEAD"], true).ok()?;
    let end_branch = if sym.success {
        let raw = String::from_utf8(sym.stdout).ok()?;
        let raw = raw.strip_suffix('\n').unwrap_or(&raw);
        raw.strip_prefix("refs/heads/").map(str::to_owned)
    } else if sym.exit == Some(1) {
        None
    } else {
        return None;
    };
    if end_branch.as_deref() == start_branch {
        None
    } else {
        end_branch
    }
}
struct LineageTempDir(PathBuf);
impl Drop for LineageTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
/// Computes the tree of the worktree after the run via a temporary `GIT_INDEX_FILE` and a
/// temporary `GIT_OBJECT_DIRECTORY` with the real object store (and any alternate from
/// `limits.over`) as alternates; never touches the repository's real index or object store
/// (`specs/ap/run-object.md` R7, R8, `specs/ap/run.md` R25).
fn lineage_tree(
    s: &mut impl System,
    cwd: &str,
    base_known: bool,
    over: &[(String, String)],
) -> Option<String> {
    let clean = base_env(s, &[]);
    let top_reply = git_lineage(s, &clean, cwd, &["rev-parse", "--show-toplevel"], true).ok()?;
    if !top_reply.success {
        return None;
    }
    let top = String::from_utf8(top_reply.stdout)
        .ok()
        .map(|t| t.strip_suffix('\n').unwrap_or(&t).to_owned())
        .filter(|t| !t.is_empty())?;
    let obj_reply = git_lineage(
        s,
        &clean,
        &top,
        &["rev-parse", "--git-path", "objects"],
        true,
    )
    .ok()?;
    if !obj_reply.success {
        return None;
    }
    let real_obj_path = objects_dir_from_reply(&top, &obj_reply)?;
    let real_objects = real_obj_path.to_str()?;
    let over_objects = if over.is_empty() {
        None
    } else {
        match_over_objects(over, &real_obj_path)
    };
    let dir = {
        use std::os::unix::fs::DirBuilderExt;
        let nanos = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let p = std::env::temp_dir().join(format!(
            "ap-run-lineage-{}-{nanos}-{}",
            std::process::id(),
            LINEAGE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&p).ok()?;
        let guard = LineageTempDir(p);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(guard.0.join("objects"))
            .ok()?;
        guard
    };
    let idx = dir.0.join("index");
    let idx_str = idx.to_str()?;
    let tmp_objects = dir.0.join("objects");
    let tmp_objects_str = tmp_objects.to_str()?;
    let alt = match over_objects.as_deref() {
        Some(u) if u != real_objects => format!("{u}:{real_objects}"),
        _ => real_objects.to_owned(),
    };
    let mut idx_env = with_alternate_objects(&clean, Some(&alt));
    idx_env.push((
        "GIT_OBJECT_DIRECTORY".to_owned(),
        tmp_objects_str.to_owned(),
    ));
    idx_env.push(("GIT_INDEX_FILE".to_owned(), idx_str.to_owned()));
    let head = git_lineage(
        s,
        &idx_env,
        &top,
        &["rev-parse", "-q", "--verify", "HEAD^{commit}"],
        true,
    )
    .ok()?;
    let read_args = if head.success {
        &["read-tree", "HEAD"][..]
    } else if !base_known && head.exit == Some(1) {
        &["read-tree", "--empty"][..]
    } else {
        return None;
    };
    if !git_lineage(s, &idx_env, &top, read_args, false)
        .ok()?
        .success
    {
        return None;
    }
    if !git_lineage(s, &idx_env, &top, &["add", "-A"], false)
        .ok()?
        .success
    {
        return None;
    }
    let written = git_lineage(s, &idx_env, &top, &["write-tree"], false).ok()?;
    if !written.success {
        return None;
    }
    let oid = String::from_utf8(written.stdout).ok()?;
    let oid = oid.strip_suffix('\n').unwrap_or(&oid);
    (matches!(oid.len(), 40 | 64)
        && oid
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then(|| oid.to_owned())
}
/// The `run` object of a stage that names an `intent`, or of an author stage on one of the two
/// platform repositories (`specs/ap/run-object.md`).
#[derive(Default)]
struct Object {
    intent: Option<String>,
    lineage: Option<Lineage>,
    key: Option<String>,
    start: Option<String>,
    close: Option<String>,
    /// The id and the parameters of the first `start_run`, kept for its repeat.
    request: String,
    parameters: Value,
    /// The start gave no answer, so it may have been applied.
    unanswered: bool,
    /// The session known before the first launch.
    session: Option<String>,
}
impl Object {
    fn active(&self) -> bool {
        self.intent.is_some() || self.lineage.is_some()
    }
    fn member(&self) -> Value {
        if !self.active() {
            Value::Null
        } else {
            json!({"key": self.key, "start": self.start, "close": self.close})
        }
    }
    fn lineage_member(&self) -> Value {
        self.lineage.as_ref().map_or(Value::Null, Lineage::member)
    }
    fn reference(&self) -> Value {
        match self.intent.as_deref() {
            Some(key) => json!({"intent": crate::host::id("intent", key)}),
            None => json!({}),
        }
    }
    /// The start: after admission and the claim, before the first launch. `account` is the first
    /// launch's; the paths and the session are as the stage will hold them.
    fn begin(&mut self, s: &mut impl System, q: &Request, account: &str, host: &str) {
        self.session = match (&q.resume, q.runtime) {
            (Some((session, _, _)), _) => Some(session.clone()),
            (None, Runtime::Claude) => new_session_id(s).ok(),
            (None, Runtime::Agy | Runtime::Codex) => None,
        };
        let fits = |p: String| {
            (p.len() <= 400 && p.bytes().all(|c| (b'!'..=b'~').contains(&c))).then_some(p)
        };
        let component = Path::new(account).file_name().and_then(|n| n.to_str());
        let mut p = self.reference();
        p["role"] = json!(q.role);
        p["runtime"] = json!(q.runtime.word());
        p["model"] = json!(q.model);
        p["effort"] = json!(q.effort);
        p["account"] = json!(component.filter(|n| n.len() <= 200));
        p["host"] = crate::host::id("host", host);
        p["uses"] = component
            .filter(|n| n.len() <= 200)
            .map_or(Value::Null, |n| crate::host::id("account", n));
        p["session"] = json!(self.session);
        p["record"] = json!(fits(record_path(&q.out)));
        p["stream"] = json!(fits(format!("{}.stream.jsonl", q.out)));
        if let Some(tid) = self.lineage.as_ref().and_then(|l| l.trace_id.as_deref()) {
            p["trace_id"] = json!(tid);
        }
        p.as_object_mut()
            .into_iter()
            .for_each(|o| o.retain(|_, v| !v.is_null()));
        self.request = format!("run-{}", &digest(q.out.as_bytes())[..32]);
        self.parameters = p;
        self.apply(s, q, true);
    }
    /// One `start_run` with the kept id and parameters (the first call, or its repeat after the end).
    fn apply(&mut self, s: &mut impl System, q: &Request, first: bool) {
        let call = (format!("{}-start", self.request), &self.parameters);
        let done = store::start_run(s, q.store.as_deref(), (&call.0, &q.role, call.1));
        match done {
            Ok(a) => {
                self.key = a
                    .made("run")
                    .and_then(|i| i["native_key"].as_str())
                    .map(str::to_owned);
                let late = !first && a.outcome == "applied";
                self.start = Some(match (self.key.is_some(), late) {
                    (false, _) => "store_answer_unreadable".to_owned(),
                    (true, true) => "applied_late".to_owned(),
                    (true, false) => a.outcome,
                });
            }
            Err(f) if first => {
                self.unanswered = f.code != store::REFUSED;
                self.start = Some(store::code_of(&f));
            }
            Err(_) => (),
        }
    }
    /// After the stage ended: the repeat of a start that gave no answer, then the close.
    fn finish(&mut self, s: &mut impl System, q: &Request, last: &Value) {
        if !self.active() {
            return;
        }
        if self.unanswered {
            self.apply(s, q, false);
        }
        let Some(key) = &self.key else {
            return;
        };
        let text =
            |k: &str, max: usize| last[k].as_str().filter(|v| !v.is_empty() && v.len() <= max);
        let mut p = json!({"run": crate::host::id("run", key), "state": last["state"],
            "session": text("session", 200), "served_by": text("served_by", 80),
            "limit": limit_text_of(&last["limit"]),
            "duration_seconds": duration_seconds(last, None)});
        for (to, from) in [
            ("input_tokens", "input"),
            ("cache_read_tokens", "cache_read"),
            ("cache_write_tokens", "cache_creation"),
            ("output_tokens", "output"),
        ] {
            p[to] = last["tokens"][from].clone();
        }
        p.as_object_mut()
            .into_iter()
            .for_each(|o| o.retain(|_, v| !v.is_null()));
        let id = format!("{}-close", self.request);
        let done = store::close_run(s, q.store.as_deref(), (&id, &q.role, &p));
        self.close = Some(done.map_or_else(|f| store::code_of(&f), |a| a.outcome));
    }
}
/// The record's limit reading as the `limit` of `close_run`: compact JSON of at most 300 bytes, else
/// its window of the highest utilization, else nothing.
fn limit_text_of(limit: &Value) -> Option<String> {
    let fits = |t: String| (t.len() <= 300).then_some(t);
    let whole = serde_json::to_string(limit)
        .ok()
        .filter(|_| limit.is_object());
    whole.clone().and_then(fits).or_else(|| {
        let windows = limit["windows"].as_object()?;
        let (name, w) = windows
            .iter()
            .filter_map(|(n, w)| Some((n, w, w["utilization"].as_f64()?)))
            .max_by(|a, b| a.2.total_cmp(&b.2))
            .map(|(n, w, _)| (n, w))?;
        let one = json!({"window": name, "utilization": w["utilization"], "status": w["status"],
            "resets_at": w["resets_at"]});
        fits(one.to_string())
    })
}
/// Adds an earlier launch's `turns` and `tokens` into `record` (a member null in both stays null,
/// else a null counts 0) (`specs/ap/run.md` R28, R71).
fn add_usage(record: &mut Value, earlier: &Value) {
    let add = |a: &Value, b: &Value| match (a.as_u64(), b.as_u64()) {
        (None, None) => Value::Null,
        (a, b) => json!(a.unwrap_or(0) + b.unwrap_or(0)),
    };
    record["turns"] = add(&record["turns"], &earlier["turns"]);
    for k in TOKENS {
        record["tokens"][k] = add(&record["tokens"][k], &earlier["tokens"][k]);
    }
}
/// The record after an ask (R28): `turns` and `tokens` are the sums of the asked launch and its ask
/// (a member null in both stays null, else a null counts 0), and an ask that wrote no answer keeps
/// the asked launch's `answer`, which is what `out` still holds.
fn asked_after(record: &mut Value, asked: &Value) {
    add_usage(record, asked);
    if record["answer"].is_null() {
        record["answer"] = asked["answer"].clone();
    }
}
/// The variables that name the stage's proxy (the first four) and those it holds none of
/// (`specs/ap/run-limits.md` R17).
const PROXY_VARIABLES: [&str; 8] = [
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "NO_PROXY",
    "no_proxy",
    "ALL_PROXY",
    "all_proxy",
];
/// The port's launch, from the stage's network namespace when the call has one
/// (`specs/ap/run-limits.md` R17): the calling thread enters it, launches, and returns to the
/// namespace it was in before its next step. A thread that cannot return ends `ap run` at once, so
/// no later step of it runs in the stage's namespace.
fn launch_in(
    s: &mut impl System,
    namespace: Option<std::os::fd::BorrowedFd<'_>>,
    argv: &[String],
    env: &[(String, String)],
    cwd: &str,
    files: [File; 3],
) -> std::io::Result<Child> {
    use rustix::thread::{LinkNameSpaceType, move_into_link_name_space};
    use std::os::fd::AsFd;
    let Some(namespace) = namespace else {
        return s.launch(argv, env, cwd, files);
    };
    let own = File::open("/proc/thread-self/ns/net")?;
    move_into_link_name_space(namespace, Some(LinkNameSpaceType::Network))?;
    let child = s.launch(argv, env, cwd, files);
    if move_into_link_name_space(own.as_fd(), Some(LinkNameSpaceType::Network)).is_err() {
        std::process::abort();
    }
    child
}
/// What the door of a stage knows of it (`specs/ap/door.md`): the role and agent the engine gets
/// from the stage's environment, its record, its `cwd` and its `store`.
fn door_stage(q: &Request) -> crate::door::Stage {
    let of = |name: &str| {
        let found = q.base_env.iter().rev().find(|(k, _)| k == name);
        found.map(|(_, v)| v.clone()).unwrap_or_default()
    };
    crate::door::Stage {
        role: q.role.clone(),
        agent: of("ONT_AGENT"),
        run: record_path(&q.out),
        cwd: q.cwd.clone(),
        store: q.store.clone(),
        objects: unit_objects(&q.limits),
    }
}
/// The unit's objects directory of an author's `limits` (`specs/ap/door.md` R4, R9): the source of
/// the `over` pair whose target is the source of a `read_only` pair, the path its `info/alternates`
/// names (that pair's target), `<G>` (the parent directory of the `over` pair's target
/// `<G>/objects`) and the request's `over` pairs as given.
fn unit_objects(l: &Limits) -> Option<crate::door::Objects> {
    (l.read_only.iter())
        .filter(|(source, target)| source != target)
        .find_map(|(source, target)| {
            let over = l.over.iter().find(|(_, t)| t == source)?;
            let common = Path::new(&over.1)
                .parent()
                .map(|p| p.to_string_lossy().into_owned());
            Some(crate::door::Objects {
                dir: over.0.clone(),
                alternate: target.clone(),
                common: common.unwrap_or_default(),
                over: l.over.clone(),
            })
        })
}
/// What the launches of a call here need (`specs/ap/run-limits.md` R4, R13, R17): the scratch
/// directory (removed by the call whose `mkdir` made it, after its last launch, R8), the door and the
/// stage's network with its proxy; `ready` is false when one could not be made.
struct Here<'a> {
    ready: Option<NotLaunched>,
    proxy: Option<egress::Proxy>,
    door: Option<crate::door::Door>,
    removal: Option<Removal<'a>>,
}
/// The guard that removes the scratch directory this call made (R8).
type Removal<'a> = std::mem::DropGuard<&'a str, fn(&str)>;
/// The scratch directory, after the claim and before the first launch here; the door; then the
/// stage's network and its proxy (a failure of any is a call that launches nothing).
fn make_here<'a>(s: &mut impl System, q: &'a Request, hooks: Option<&Path>) -> Here<'a> {
    let scratch = q.limits.scratch.as_str();
    let (made, ok) = make_scratch(scratch, hooks.is_some());
    // Only the call whose `mkdir` made it removes it, after its last launch (R8): the guard is
    // dropped where the removal runs, and on a panic that unwinds out of the call.
    let removal = made.then(|| std::mem::DropGuard::new(scratch, remove_scratch as fn(&str)));
    // The door: opened after the scratch directory and before the first launch; one that cannot be
    // opened is a scratch directory that cannot be made (R13, `specs/ap/door.md` R1).
    let mut door = None;
    let mut ready = (!ok).then_some(NotLaunched::Scratch);
    if ready.is_none() {
        door = crate::door::open(s, door_stage(q), &crate::door::path_of(scratch)).ok();
        if door.is_none() {
            ready = Some(NotLaunched::Door);
        }
    }
    // The stage's network and its proxy: after the door and before the first launch; one that
    // cannot be made is a scratch directory that cannot be made (`specs/ap/run-limits.md` R17).
    let mut proxy = None;
    if ready.is_none() {
        proxy = egress::open(s, record_path(&q.out), q.runtime, &q.role).ok();
        if proxy.is_none() {
            ready = Some(NotLaunched::Egress);
        }
    }
    Here {
        ready,
        proxy,
        door,
        removal,
    }
}
/// The ask of R20: its sentence when the answer of `last` (the launch just ended) missed its first
/// line; no sentence for any other end.
fn asked(q: &Request, last: &Value) -> Option<&'static str> {
    let lead = (last["unmet"] == "first_line").then_some(ASK);
    lead.filter(|_| q.runtime == Runtime::Claude && last["state"] == "no_result")
}
/// The deadline of a call (R20, R62): its first launch's instant plus `timeout_seconds`.
/// What remains of it bounds every later launch, and none is made when less than the floor
/// remains: `max(300 s, a tenth of timeout_seconds)`.
struct Deadline {
    at: Option<Instant>,
    timeout: Duration,
    floor: Duration,
}
impl Deadline {
    fn new(q: &Request) -> Self {
        Deadline {
            at: None,
            timeout: Duration::from_secs(q.timeout),
            floor: Duration::from_secs((q.timeout / 10).max(300)),
        }
    }
    /// The bound of the call's first launch, the whole `timeout_seconds`, which sets the deadline.
    fn start(&mut self, s: &impl System) -> Duration {
        self.at = Some(s.now() + self.timeout);
        self.timeout
    }
    /// What remains of the deadline, in whole seconds.
    fn remaining(&self, s: &impl System) -> Duration {
        let left = self
            .at
            .map_or(self.timeout, |at| at.saturating_duration_since(s.now()));
        Duration::from_secs(left.as_secs())
    }
    /// The bound of a launch after the first: what remains, `None` when less than the floor does.
    fn launch(&self, s: &impl System) -> Option<Duration> {
        Some(self.remaining(s)).filter(|left| *left >= self.floor)
    }
}
/// The call ends out of its deadline: `timeout` with `unmet` `deadline`; its attempts stay.
fn out_of_deadline(out: &str, last: &mut Value) -> bool {
    last["state"] = json!("timeout");
    last["unmet"] = json!("deadline");
    last["expect_met"] = json!(false);
    last["cause"] = CauseCode::Deadline.to_value();
    persist(out, last)
}
/// The fixed prompt passed to an `agy` automatic resume (`specs/ap/run.md` R70, R73).
fn agy_not_found_prompt(original_prompt_path: &str) -> String {
    format!("{AGY_NOT_FOUND_PROMPT}\nOriginal prompt: {original_prompt_path}")
}
/// The automatic-resume reason read from the last `AGY_ERROR` JSON line in `text` (standard error
/// of an `agy` launch) (`specs/ap/run.md` R70, R73): `"NOT_FOUND/404"` when `status == "NOT_FOUND"`
/// and `error_code == 404`, `"token_expired"` when `short_error` is a string containing
/// `"oauth2: token expired"`, else `None`.
fn agy_resume_reason_text(text: &str) -> Option<&'static str> {
    let mut last: Option<Value> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(after) = trimmed.strip_prefix("AGY_ERROR") else {
            continue;
        };
        let payload = if let Some(rest) = after.strip_prefix(':') {
            rest.trim()
        } else if after.starts_with(char::is_whitespace) {
            after.trim()
        } else {
            continue;
        };
        if let Ok(v) = serde_json::from_str::<Value>(payload) {
            last = Some(v);
        }
    }
    let v = last?;
    if v["status"] == "NOT_FOUND" && v["error_code"].as_u64() == Some(404) {
        Some("NOT_FOUND/404")
    } else if v["short_error"]
        .as_str()
        .is_some_and(|s| s.contains("oauth2: token expired"))
    {
        Some("token_expired")
    } else {
        None
    }
}
/// Reads newly appended bytes of `errs` (without moving the file offset) looking for
/// `stage: pc: locked <nonce>` (R58). Caps incomplete line buffering so a noisy stderr cannot grow.
fn saw_pc_locked(
    errs: &File,
    offset: &mut u64,
    partial: &mut Vec<u8>,
    skip: &mut bool,
    nonce: &str,
) -> bool {
    const MAX_LINE: usize = 4096;
    let marker = format!("stage: pc: locked {nonce}");
    let mut buf = [0u8; 4096];
    loop {
        let Ok(n) = errs.read_at(&mut buf, *offset) else {
            return false;
        };
        if n == 0 {
            return false;
        }
        *offset += n as u64;
        for &b in &buf[..n] {
            if b == b'\n' {
                if !*skip {
                    let line = partial.strip_suffix(b"\r").unwrap_or(partial);
                    if line == marker.as_bytes() {
                        partial.clear();
                        return true;
                    }
                }
                partial.clear();
                *skip = false;
            } else if !*skip {
                if partial.len() < MAX_LINE {
                    partial.push(b);
                } else {
                    partial.clear();
                    *skip = true;
                }
            }
        }
    }
}
/// Releases a PC placement's local hold when an attempt exits (or fails before launching).
struct ReleasePlace<'a>(Option<&'a pc::Placed>);
impl Drop for ReleasePlace<'_> {
    fn drop(&mut self) {
        if let Some(p) = self.0 {
            p.release_hold();
        }
    }
}
/// Reads up to 4 MiB of the tail of `errs` (leaving the handle's offset unchanged) and reports
/// the automatic-resume reason from its last `AGY_ERROR` JSON line (`specs/ap/run.md` R70, R73).
fn agy_resume_reason_err(errs: &File) -> Option<&'static str> {
    const MAX_ERR_SCAN: usize = 4 * 1024 * 1024;
    let len = errs.metadata().map_or(0, |m| m.len());
    let mut offset = len.saturating_sub(MAX_ERR_SCAN as u64);
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    while buf.len() < MAX_ERR_SCAN {
        let want = chunk.len().min(MAX_ERR_SCAN - buf.len());
        let Ok(n) = errs.read_at(&mut chunk[..want], offset) else {
            break;
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        offset += n as u64;
    }
    agy_resume_reason_text(&String::from_utf8_lossy(&buf))
}
/// The target of an `agy` automatic single resume (`specs/ap/run.md` R70, R72, R73).
struct AgyAutoResume {
    session: String,
    account: String,
    home: String,
    prompt: String,
    left: Duration,
    reason: &'static str,
}
/// Computes the target of an `agy` automatic single resume after a mid-turn `NOT_FOUND` (404) or
/// expired oauth2 token (`specs/ap/run.md` R70, R72, R73) when all R70/R73, R10 and R50 checks
/// hold, else `None`.
fn agy_auto_resume(
    s: &mut impl System,
    q: &Request,
    last: &Value,
    errs: &File,
    left: Duration,
) -> Option<AgyAutoResume> {
    if q.runtime != Runtime::Agy || last["state"] != "failed" {
        return None;
    }
    if matches!(
        last["unmet"].as_str(),
        Some("stop" | "launch" | "write" | "token_ceiling")
    ) {
        return None;
    }
    let reason = agy_resume_reason_err(errs)?;
    if Runtime::of(last.get("runtime")) != Some(Runtime::Agy) {
        return None;
    }
    let session = last["session"]
        .as_str()
        .filter(|id| !id.is_empty() && !id.starts_with('-'))?;
    let account = last["account"]
        .as_str()
        .filter(|a| q.accounts.iter().any(|allowed| allowed == a))?;
    if last["cwd"] != q.cwd || last["role"] != q.role {
        return None;
    }
    let unit = last["unit"].as_str().filter(|u| !u.is_empty())?;
    if !ended(s, unit) {
        return None;
    }
    let home = resumed_home(last, account)?;
    Some(AgyAutoResume {
        session: session.to_owned(),
        account: account.to_owned(),
        home,
        prompt: agy_not_found_prompt(&q.prompt),
        left,
        reason,
    })
}
/// One `ap run` request. A refusal (exit 2) comes before any effect and writes no file.
pub fn execute(s: &mut impl System, r: &Value) -> Result<(Value, u8), Failure> {
    let q = request(s, r)?;
    // An intent the store does not have refuses the call, before any effect.
    if let Some(key) = &q.intent
        && store::absent(s, q.store.as_deref(), "intent", key)
    {
        return Err(error("unknown_intent", "intent"));
    }
    // The claim: the record is created exclusively, so of two requests on one `out` started at
    // the same instant only one passes. Every effect comes after it.
    let create = |p: &str| {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .read(true)
            .create_new(true)
            .mode(OWNER_ONLY)
            .open(p)
    };
    create(&record_path(&q.out)).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => error("out_exists", "out"),
        _ => error("out_unwritable", "out"),
    })?;
    let errors = format!("{}.err", q.out);
    let files = (create(&format!("{}.stream.jsonl", q.out)), create(&errors));
    // A resumed call tries its record's account first, then the request's, each once.
    let accounts = match &q.resume {
        Some((_, account, _)) => {
            let mut all = vec![account.clone()];
            for a in &q.accounts {
                if !all.contains(a) {
                    all.push(a.clone());
                }
            }
            all
        }
        None => q.accounts.clone(),
    };
    let (mut last, mut clean, mut worked_before) = (Value::Null, true, false);
    let mut object = Object {
        intent: q.intent.clone(),
        ..Object::default()
    };
    if let (Ok(output), Ok(errs)) = files {
        let files = (output, errs);
        // The placement of a look (R58): once per call, after the claim of `out` and before the
        // start of the run object and the first launch. Authors refused `pc_busy` or `pc_memory_low`
        // wait in FIFO order up to `place_wait_seconds`.
        let before_fe_snaps: Vec<TreeSnap> = if !q.host && !q.front_end_trees.is_empty() {
            let clean_env = base_env(s, &[]);
            let mut snaps = Vec::with_capacity(q.front_end_trees.len());
            for (top, list) in &q.front_end_trees {
                match front_end_objects_source(s, &clean_env, top, &q.limits.over).and_then(
                    |over_objects| {
                        let tree_env = with_alternate_objects(&clean_env, over_objects.as_deref());
                        let mut snap = snapshot_tree(s, &tree_env, top, list)?;
                        snap.over_objects = over_objects;
                        Ok(snap)
                    },
                ) {
                    Ok(snap) => snaps.push(snap),
                    Err(f) => {
                        let _ = std::fs::remove_file(record_path(&q.out));
                        let _ = std::fs::remove_file(format!("{}.stream.jsonl", q.out));
                        let _ = std::fs::remove_file(&errors);
                        return Err(f);
                    }
                }
            }
            snaps
        } else {
            Vec::new()
        };
        let author_pc_only = q.host && pc::author(&q.role);
        let (
            mut placed,
            mut reason,
            host_reading,
            host_bound,
            pc_windows_available_mb,
            pc_windows_unknown,
            host_wait_seconds,
            waited,
        ) = match q.host {
            false => (None, None, None, None, None, None, 0, false),
            true => {
                let out = pc::place_or_wait(s, &q);
                if author_pc_only && let Some(why) = out.windows_unknown {
                    eprintln!("{}", crate::check::windows_unknown_line(why));
                }
                match out.place {
                    pc::Place::Pc(placed) => (
                        Some(placed),
                        None,
                        out.reading,
                        out.counted,
                        out.windows_mb,
                        out.windows_unknown,
                        out.waited_seconds,
                        out.waited,
                    ),
                    pc::Place::Here(reason) => (
                        None,
                        Some(reason),
                        out.reading,
                        out.counted,
                        out.windows_mb,
                        out.windows_unknown,
                        out.waited_seconds,
                        out.waited,
                    ),
                }
            }
        };
        if author_pc_only
            && placed.is_some()
            && waited
            && let Err(failure) = check_pc_author_worktree(s, &q.cwd, q.initial_head.as_deref())
        {
            let _ = std::fs::remove_file(record_path(&q.out));
            let _ = std::fs::remove_file(format!("{}.stream.jsonl", q.out));
            let _ = std::fs::remove_file(&errors);
            return Err(failure);
        }
        // The probe was answered: what earlier launches there still owe is fetched first (R88).
        // While a patch remains owed for this key, no launch starts on the PC for it.
        let mut owed_detail = None;
        if host_bound.is_some() {
            let collected = pc::collect(s, &q);
            if collected.owed && placed.is_some() {
                placed = None;
                reason = Some("pc_patch_owed");
                owed_detail = collected.detail;
            }
        }
        object.lineage = lineage_start(s, &q);
        if object.active() && !(author_pc_only && placed.is_none()) {
            if object.intent.is_none() && object.lineage.is_some() {
                object.intent = resolve_lineage_intent(s, q.store.as_deref(), &q.cwd);
            }
            let first = placed.as_ref().map_or(&accounts[0], |p| &p.account);
            let host = if placed.is_some() { "pc" } else { "local" };
            object.begin(s, &q, first, host);
        }
        // What a launch here needs (R4, R13, R17): made once, after the claim and before the first
        // launch here, which for a request placed on the PC is the way back's (R62).
        let hooks = host_hooks(s, &q);
        let mut here =
            (!author_pc_only && placed.is_none()).then(|| make_here(s, &q, hooks.as_deref()));
        // The deadline of the call: its first launch plus `timeout_seconds`; every later launch
        // gets what remains of it, and none is made under the floor (R20, R62).
        let mut deadline = Deadline::new(&q);
        let mut out_of_time = false;
        // The calls of `claude auth status` of this call, by account (`specs/ap/run-limits.md` R15).
        let mut renewed = Renewed::default();
        // The tokens of the call, which the records it resumes already hold (R86).
        let tally = Tally::default();
        tally.call.set(q.token_before);
        // An ask spent on the PC is not given again (R62).
        let (mut ask_spent, mut lost) = (false, false);
        if let Some(p) = placed.as_deref() {
            // The launch on the PC, and its ask (R59, R62); it is no move to a next account.
            let launch = Launch {
                earlier: &[],
                lead: None,
                resume: None,
                ask: false,
                ready: None,
                proxy: None,
                hooks: None,
                tally: &tally,
                bound: deadline.start(s),
                pc: Some(p),
                reason: None,
                agy_resume: None,
                reading: host_reading,
                host_bound,
                host_wait_seconds,
                pc_windows_available_mb,
                pc_windows_unknown,
            };
            let (record, _, saved) =
                attempt(s, &q, &p.account, &files, &launch, &object, &mut renewed);
            clean &= saved;
            last = record;
            let lead = asked(&q, &last);
            let left = deadline.launch(s);
            // An author's tree on the PC is placed anew by each launch, so it is never asked
            // there: its launch either gives its patch or is followed by the way back (R84).
            let author = pc::author(&q.role);
            if lead.is_some() && saved && !author && left.is_none() {
                out_of_time = true;
            }
            if let (true, Some(lead), Some(session), Some(left)) =
                (saved && !author, lead, last["session"].as_str(), left)
            {
                let earlier = last["attempts"].as_array().cloned().unwrap_or_default();
                let launch = Launch {
                    earlier: &earlier,
                    lead: Some(lead),
                    resume: Some(session),
                    ask: true,
                    ready: None,
                    proxy: None,
                    hooks: None,
                    tally: &tally,
                    bound: left,
                    pc: Some(p),
                    reason: None,
                    agy_resume: None,
                    reading: host_reading,
                    host_bound,
                    host_wait_seconds,
                    pc_windows_available_mb,
                    pc_windows_unknown,
                };
                let (mut record, _, saved) =
                    attempt(s, &q, &p.account, &files, &launch, &object, &mut renewed);
                asked_after(&mut record, &last);
                clean &= saved && persist(&q.out, &record);
                last = record;
                ask_spent = true;
            }
            // A launch refused because its debt file could not be written stays `pc_patch_owed`.
            let owed_refused = author && last["unmet"] == "pc_patch_owed";
            // A launch ended at its token ceiling is not made again here (R86).
            let at_ceiling = last["unmet"] == "token_ceiling" || !last["token_ceiling"].is_null();
            let front_end_refused = author && last["patch_reason"] == "front_end_not_yours";
            lost = clean
                && !at_ceiling
                && !owed_refused
                && !front_end_refused
                && (last["state"] != "ok" || !last["patch_reason"].is_null());
            // An author's launch that never started on the PC has no patch (R84).
            if lost && author && last["patch_reason"].is_null() {
                last["patch_reason"] = json!("launch");
                last["patch_detail"] = Value::Null;
                if let Some(entry) = last["attempts"].as_array_mut().and_then(|a| a.last_mut()) {
                    entry["patch_reason"] = json!("launch");
                    entry["patch_detail"] = Value::Null;
                }
                clean &= persist(&q.out, &last);
            }
            // Authors on the PC never fall back to this host (R84); other roles keep evidence
            // before the local launch overwrites the stream and error file (R83).
            if lost && author_pc_only {
                last["host_reason"] = json!("pc_lost");
                if last["state"] == "ok" {
                    last["state"] = json!("failed");
                    last["unmet"] = last["patch_reason"].clone();
                }
                clean &= persist(&q.out, &last);
            } else if lost {
                keep_pc_evidence(&q.out, &files, &mut last);
            }
        }
        if author_pc_only && placed.is_none() {
            let now = stamp(SystemTime::now());
            last = json!({
                "role": q.role, "runtime": q.runtime.word(), "model": q.model, "effort": q.effort,
                "account": accounts[0], "session": null, "cwd": q.cwd, "unit": null,
                "prompt": {"path": q.prompt, "sha256": q.prompt_sha256}, "answer": null,
                "start": now, "end": now, "state": "failed", "turns": null,
                "tokens": {"input": null, "output": null, "cache_read": null, "cache_creation": null},
                "permission_denials": [], "results": 0, "expect_met": null,
                "unmet": reason, "resumes": null, "limit": null,
                "cause": place_cause(reason.unwrap_or("pc_lost")).to_value(),
                "policy": policy_member(&q), "run_object": object.member(),
                "lineage": object.lineage_member(),
                "driver": current_driver(s),
                "host": "pc", "host_reason": reason,
                "host_wait_seconds": host_wait_seconds,
                "host_reading": match host_reading {
                    None => Value::Null, Some(true) => json!("recorded"), Some(false) => json!("not_recorded"),
                },
                "host_bound": host_bound.map_or(Value::Null, |(st, b)| json!({"stages": st, "bound": b})),
                "pc_windows_available_mb": pc_windows_available_mb,
                "pc_windows_unknown": pc_windows_unknown,
                "patch": null, "patch_reason": null, "patch_detail": owed_detail,
                "instruction_files": pc::instruction_files_member(&q.instruction_files),
                "limits": pc::limits_member(&q),
                "attempts": [], "cpu_seconds": null,
            });
            clean &= persist(&q.out, &last);
        } else if placed.is_none() || (lost && !author_pc_only) {
            // A launch here: the first of the call, or the one launch that follows a launch on
            // the PC that did not end `ok` (R62), with a new session and the request's prompt.
            let here = here.get_or_insert_with(|| make_here(s, &q, hooks.as_deref()));
            let reason = if lost { Some("pc_lost") } else { reason };
            let ready = here.ready;
            for (i, account) in accounts.iter().enumerate() {
                // The first launch of the call has the whole bound; each later one what remains of
                // the deadline, and none is made under the floor.
                let bound = if deadline.at.is_none() {
                    deadline.start(s)
                } else if let Some(left) = deadline.launch(s) {
                    left
                } else {
                    out_of_time = true;
                    break;
                };
                // Once a launch of an implementer or a fixer has worked, every later one gets the
                // text; a launch of a resumed call after the first is a move and gets its own.
                let lead = match &q.moved {
                    Some(text) if i > 0 => Some(text.as_str()),
                    _ if q.resume.is_none() && worked_before && !first_result(&q.role) => {
                        Some(CONTINUATION)
                    }
                    _ => None,
                };
                let earlier = last["attempts"].as_array().cloned().unwrap_or_default();
                // Only the first launch of a resumed call resumes the record's session.
                let resume = q.resume.as_ref().filter(|_| i == 0);
                let launch = Launch {
                    earlier: &earlier,
                    lead,
                    resume: resume.map(|(session, _, _)| session.as_str()),
                    ask: false,
                    ready,
                    proxy: here.proxy.as_ref(),
                    hooks: hooks.as_deref(),
                    tally: &tally,
                    bound,
                    pc: None,
                    reason,
                    agy_resume: None,
                    reading: host_reading,
                    host_bound,
                    host_wait_seconds,
                    pc_windows_available_mb,
                    pc_windows_unknown,
                };
                let (record, worked, saved) =
                    attempt(s, &q, account, &files, &launch, &object, &mut renewed);
                clean &= saved;
                worked_before |= worked;
                // A run cut at any point goes on at the next account: before any tool ran, and
                // after (a reviewer changes no file; an implementer or a fixer is told to read the
                // state its predecessor left). A resumed call goes on only when it can tell the
                // new session which prompt and answer the cut one had.
                let movable = q.resume.is_none() || q.moved.is_some();
                let next = record["state"] == "cut" && movable && i + 1 < accounts.len();
                last = record;
                if !next || !saved {
                    break;
                }
            }
            // An `agy` launch that failed mid-turn with `AGY_ERROR` NOT_FOUND (404) or an expired
            // oauth2 token is resumed once in its own session and home within what remains of
            // `timeout_seconds` (`specs/ap/run.md` R70, R71, R72, R73).
            let remaining = deadline.remaining(s);
            if clean
                && !out_of_time
                && let Some(target) = agy_auto_resume(s, &q, &last, &files.1, remaining)
                && (target.left >= deadline.floor || {
                    out_of_time = true;
                    false
                })
            {
                let mut earlier = last["attempts"].as_array().cloned().unwrap_or_default();
                if let Some(prev) = earlier.last_mut() {
                    prev["resumed_after"] = json!(target.reason);
                }
                let prev_tokens = TOKENS.map(|k| last["tokens"][k].as_u64().unwrap_or(0));
                let launch = Launch {
                    earlier: &earlier,
                    lead: None,
                    resume: Some(&target.session),
                    ask: false,
                    ready,
                    proxy: here.proxy.as_ref(),
                    hooks: hooks.as_deref(),
                    tally: &tally,
                    bound: target.left,
                    pc: None,
                    reason,
                    agy_resume: Some((&target.home, &target.prompt, prev_tokens)),
                    reading: host_reading,
                    host_bound,
                    host_wait_seconds,
                    pc_windows_available_mb,
                    pc_windows_unknown,
                };
                let (mut record, _, saved) = attempt(
                    s,
                    &q,
                    &target.account,
                    &files,
                    &launch,
                    &object,
                    &mut renewed,
                );
                add_usage(&mut record, &last);
                clean &= saved && persist(&q.out, &record);
                last = record;
            }
            // A Claude stage whose answer's first line missed `expect.first_line` is asked once
            // more, in its own session on its own account, within what is left of the bound of the
            // launch that answered; whatever the ask ends in ends the call (R20).
            let lead = asked(&q, &last).filter(|_| clean && !ask_spent && !out_of_time);
            let left = deadline.launch(s);
            if lead.is_some() && left.is_none() {
                out_of_time = true;
            }
            if let (Some(lead), Some(session), Some(account), Some(left)) = (
                lead,
                last["session"].as_str(),
                last["account"].as_str(),
                left,
            ) {
                let earlier = last["attempts"].as_array().cloned().unwrap_or_default();
                let launch = Launch {
                    earlier: &earlier,
                    lead: Some(lead),
                    resume: Some(session),
                    ask: true,
                    ready,
                    proxy: here.proxy.as_ref(),
                    hooks: hooks.as_deref(),
                    tally: &tally,
                    bound: left,
                    pc: None,
                    reason,
                    agy_resume: None,
                    reading: host_reading,
                    host_bound,
                    host_wait_seconds,
                    pc_windows_available_mb,
                    pc_windows_unknown,
                };
                let (mut record, _, saved) =
                    attempt(s, &q, account, &files, &launch, &object, &mut renewed);
                asked_after(&mut record, &last);
                clean &= saved && persist(&q.out, &record);
                last = record;
            }
        }
        // A call that ran out of its deadline before a launch ends `timeout`, `unmet` `deadline`.
        if out_of_time && clean {
            clean &= out_of_deadline(&q.out, &mut last);
        }
        // Front-end ownership check once at the end of execute, never per attempt (R92).
        if !before_fe_snaps.is_empty() {
            let clean_env = base_env(s, &[]);
            let mut changed = std::collections::BTreeSet::new();
            let mut unread = Vec::new();
            for snap in &before_fe_snaps {
                match diff_tree_snap(s, &clean_env, snap) {
                    Ok(paths) => changed.extend(paths),
                    Err(f) => unread.push(format!(
                        "{}: {}",
                        snap.top,
                        f.detail.as_str().unwrap_or("unreadable")
                    )),
                }
            }
            let mut dirty = false;
            if !changed.is_empty() {
                let shown: Vec<String> = changed.into_iter().take(20).collect();
                let message = crate::policy::front_end_refusal_line(&q.front_end_writers);
                last["front_end_not_yours"] = json!({
                    "model": q.model,
                    "paths": shown,
                    "message": message,
                });
                if last["state"] == "ok" && last["unmet"].is_null() {
                    last["state"] = json!("failed");
                    last["unmet"] = json!("front_end_not_yours");
                    last["cause"] = CauseCode::FrontEndNotYours.to_value();
                }
                eprintln!(
                    "ap run: front_end_not_yours ({}): {} {message}",
                    q.model,
                    shown.join(", "),
                );
                dirty = true;
            }
            if !unread.is_empty() {
                let detail = unread.join("; ");
                last["front_end_unread"] = json!({
                    "model": q.model,
                    "detail": detail,
                });
                if last["state"] == "ok" && last["unmet"].is_null() {
                    last["state"] = json!("failed");
                    last["unmet"] = json!("front_end_unread");
                    last["cause"] = CauseCode::FrontEndUnread.to_value();
                }
                eprintln!("ap run: front_end_unread ({}): {detail}", q.model);
                dirty = true;
            }
            if dirty {
                clean &= persist(&q.out, &last);
            }
        }
        // The proxy is closed after the last launch, before the scratch directory goes (R20); the
        // door too (R13).
        if let Some(Here {
            proxy,
            door,
            removal,
            ..
        }) = here
        {
            if let Some(proxy) = proxy {
                proxy.close();
            }
            if let Some(door) = door {
                door.close();
            }
            drop(removal);
        }
    } else {
        last = json!({"state": "failed", "unmet": "launch", "account": accounts[0]});
        let _ = persist(&q.out, &last);
        clean = false;
    }
    let mut touched = false;
    if let Some(lin) = object.lineage.as_mut() {
        let pc_patch_applied = last["patch"].is_object() && last["patch"]["applied"] != false;
        if !q.host || pc_patch_applied {
            lin.tree = lineage_tree(s, &q.cwd, lin.base.is_some(), &q.limits.over);
            lin.branch_end = lineage_branch_end(s, &q.cwd, lin.branch.as_deref());
        }
        last["lineage"] = lin.member();
        touched = true;
    }
    if object.start.is_some() {
        // Whatever the store answers, the stage's state, exit code and answer stand: only the record's member changes.
        object.finish(s, &q, &last);
        last["run_object"] = object.member();
        touched = true;
    }
    if touched {
        let _ = persist(&q.out, &last);
    }
    if std::fs::metadata(&errors).is_ok_and(|m| m.len() == 0) {
        let _ = std::fs::remove_file(&errors);
    }
    let status = match last["state"].as_str() {
        _ if !clean => WRITE_FAILED,
        Some("ok") => 0,
        Some("cut") => 75,
        _ => 3,
    };
    Ok((last, status))
}
/// A refusal of the close form, or a failure of its store call, with its exit (2 or 3).
#[derive(Debug)]
pub struct Refused {
    pub code: String,
    pub field: String,
    pub detail: Value,
    pub status: u8,
}
impl From<Failure> for Refused {
    fn from(f: Failure) -> Self {
        Self {
            code: f.code.to_owned(),
            field: f.field,
            detail: f.detail,
            status: 2,
        }
    }
}
/// The members of the close form (`specs/ap/run-object.md` R14).
const CLOSING: [&str; 2] = ["close", "store"];
/// The youngest record of a stage that an orphan's close takes, and the pause between its two
/// readings: a stage's record is younger, or changes, while its stage lives (R14).
const SETTLED: Duration = Duration::from_secs(60);
pub(crate) const SECOND_READING: Duration = Duration::from_secs(10);
/// `ap run` with the member `close`: a `run` object left `running` by a stage whose process is gone
/// closed with its record's state (R14). A store call that fails ends the call with exit 3.
pub fn close(s: &mut impl System, r: &Value) -> Result<Value, Refused> {
    let o = r
        .as_object()
        .ok_or_else(|| error("invalid_input", "stdin"))?;
    if let Some(k) = o.keys().find(|k| !CLOSING.contains(&k.as_str())) {
        return Err(error("invalid_input", k).into());
    }
    let key = r["close"]
        .as_str()
        .filter(|k| {
            (1..=64).contains(&k.len())
                && k.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        })
        .ok_or_else(|| error("invalid_input", "close"))?;
    let store = match r.get("store") {
        Some(_) => Some(path(r, "store")?),
        None => None,
    };
    let failed = |f: Failure| Refused {
        code: store::code_of(&f),
        field: "close".into(),
        detail: f.detail,
        status: 3,
    };
    let run = store::get(s, store.as_deref(), "run", key).map_err(failed)?;
    let run = run.ok_or_else(|| error("unknown_run", "close"))?;
    if run["status"] != "running" {
        return Ok(json!({"run": key, "closed": false}));
    }
    let mismatch = |why: &str| fail("record_mismatch", "close", json!(why));
    let record = run["record"]
        .as_str()
        .ok_or_else(|| mismatch("no record"))?;
    let rec = std::fs::read(record)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .filter(Value::is_object)
        .ok_or_else(|| mismatch("the record is missing or unreadable"))?;
    if rec["run_object"]["key"] != key {
        return Err(mismatch("the record names another run object").into());
    }
    let scope = rec["unit"]
        .as_str()
        .filter(|n| scope_name(n))
        .ok_or_else(|| mismatch("the record names no scope of ap run"))?;
    let still = |why: &str| fail("run_still_active", "close", json!(why));
    // The scope reads ended, and the record is old and does not change across a second reading.
    let first = settled(s, record, scope)?;
    let age = s.wall().duration_since(first.0).unwrap_or_default();
    if age < SETTLED {
        return Err(still("the record is younger than 60 seconds").into());
    }
    s.pause(SECOND_READING);
    if settled(s, record, scope)? != first {
        return Err(still("the record changed").into());
    }
    let role = run["role"].as_str().unwrap_or_default();
    close_run_object(s, store.as_deref(), key, role, record, &rec).map_err(failed)?;
    Ok(json!({"run": key, "closed": true, "reason": "orphan"}))
}
/// Close a `run` object from its record using R14's exact request id and parameters.
pub(crate) fn close_run_object(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    role: &str,
    record: &str,
    rec: &Value,
) -> Result<store::Applied, Failure> {
    let state = match rec["state"].as_str() {
        Some("running") => "killed",
        other => other.unwrap_or("failed"),
    };
    let mut p = json!({"run": crate::host::id("run", key), "state": state});
    if let Some(t) = rec["session"]
        .as_str()
        .filter(|t| (1..=200).contains(&t.len()))
    {
        p["session"] = json!(t);
    }
    if let Some(d) = duration_seconds(rec, Some(s.wall())) {
        p["duration_seconds"] = json!(d);
    }
    let out = record.strip_suffix(".run.json").unwrap_or(record);
    // The stage's own request id: the close its `ap run` would have applied (`specs/ap/run-object.md` R14).
    let rid = format!("run-{}-close", &digest(out.as_bytes())[..32]);
    store::close_run(s, store, (&rid, role, &p))
}
/// Parse field 22 (`starttime` in clock ticks) of a Linux `/proc/<pid>/stat` line.
pub(crate) fn parse_proc_stat_start_ticks(text: &str) -> Option<u64> {
    // Field 2 is `(comm)`, which may hold spaces and parentheses; take everything after the last `)`.
    let after_comm = text.rsplit_once(')')?.1;
    // After `)`, field 3 is index 0, so field 22 is index 19.
    after_comm.split_ascii_whitespace().nth(19)?.parse().ok()
}
/// The driver identity recorded when `ap run` creates a run record (`specs/ap/run.md` R25).
pub(crate) fn current_driver(s: &impl System) -> Value {
    let pid = std::process::id();
    let start_ticks = s.proc_start_ticks(u64::from(pid)).ok().flatten();
    let boot_id = s.boot_id();
    let machine_id = s.machine_id();
    let pid_ns = s.pid_ns();
    json!({
        "pid": pid,
        "start_ticks": start_ticks,
        "boot_id": boot_id,
        "machine_id": machine_id,
        "pid_ns": pid_ns,
    })
}
/// Cause recorded when a dead `"running"` record is closed (`specs/ap/run.md` R25, R93).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeadCause {
    DriverGone,
    PcPatchWaiting,
}
impl DeadCause {
    pub(crate) fn to_value(self) -> Value {
        match self {
            Self::DriverGone => CauseCode::DriverGone.to_value(),
            Self::PcPatchWaiting => CauseCode::PcPatchWaiting.to_value(),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DriverState {
    Gone,
    Alive,
    Unknown { has_driver: bool },
}
const DEAD_OLD_AGE: Duration = Duration::from_secs(86_400);
fn driver_state(s: &impl System, rec: &Value) -> DriverState {
    let Some(driver) = rec.get("driver").filter(|v| !v.is_null()) else {
        return DriverState::Unknown { has_driver: false };
    };
    let Some(_) = driver.as_object() else {
        return DriverState::Unknown { has_driver: true };
    };
    let (Some(d_machine), Some(d_pid_ns)) = (
        driver["machine_id"].as_str().filter(|m| !m.is_empty()),
        driver["pid_ns"].as_str().filter(|p| !p.is_empty()),
    ) else {
        return DriverState::Unknown { has_driver: true };
    };
    let (Some(cur_machine), Some(cur_pid_ns)) = (s.machine_id(), s.pid_ns()) else {
        return DriverState::Unknown { has_driver: true };
    };
    if d_machine != cur_machine || d_pid_ns != cur_pid_ns {
        return DriverState::Unknown { has_driver: true };
    }
    let (Some(d_pid), Some(d_ticks), Some(d_boot)) = (
        driver["pid"].as_u64(),
        driver["start_ticks"].as_u64(),
        driver["boot_id"].as_str().filter(|b| !b.is_empty()),
    ) else {
        return DriverState::Unknown { has_driver: true };
    };
    let Some(cur_boot) = s.boot_id() else {
        return DriverState::Unknown { has_driver: true };
    };
    if d_boot != cur_boot {
        return DriverState::Gone;
    }
    match s.proc_start_ticks(d_pid) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => DriverState::Gone,
        Ok(Some(cur_ticks)) if cur_ticks != d_ticks => DriverState::Gone,
        Ok(Some(_)) => DriverState::Alive,
        Ok(None) | Err(_) => DriverState::Unknown { has_driver: true },
    }
}
fn unapplied_pc_patch(s: &impl System, record_path: &str, rec: &Value, unit: &str) -> bool {
    if rec["host"].as_str() != Some("pc") {
        return false;
    }
    let out = record_path.strip_suffix(".run.json").unwrap_or(record_path);
    let patch_path = format!("{out}.patch");
    let applied = rec["patch"].is_object() && rec["patch"]["applied"].as_bool().unwrap_or(true);
    if !applied
        && !matches!(
            std::fs::symlink_metadata(&patch_path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound
        )
    {
        return true;
    }
    pc::debt_owed_for_unit(s, unit)
}
/// Latest modification time among `<out>.run.json`, `<out>.stream.jsonl`, and `<out>.err`.
fn latest_run_mtime(record_path: &str) -> Option<SystemTime> {
    let out = record_path.strip_suffix(".run.json").unwrap_or(record_path);
    let paths = [
        record_path.to_owned(),
        format!("{out}.stream.jsonl"),
        format!("{out}.err"),
    ];
    paths
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok()?.modified().ok())
        .max()
}
/// A candidate dead `"running"` record from phase (a), waiting for the single shared pause (b).
pub(crate) struct DeadCandidate {
    pub(crate) path: String,
    pub(crate) unit: String,
    driver: Option<Value>,
    driver_state: DriverState,
    first_stamp: FileStamp,
    needs_day_for_driver: bool,
}
/// Phase (a) of the dead-record check (`specs/ap/run.md` R25): decide from the first reading
/// whether `rec` (read with `first_stamp`) is a candidate to wait through the shared 10 s pause.
/// Never signals, stops or starts anything.
pub(crate) fn dead_candidate(
    s: &mut impl System,
    record_path: &str,
    rec: &Value,
    first_stamp: FileStamp,
) -> Option<DeadCandidate> {
    if rec["state"].as_str() != Some("running") {
        return None;
    }
    let scope = rec["unit"].as_str().filter(|n| scope_name(n))?;
    let age = s
        .wall()
        .duration_since(first_stamp.mtime())
        .unwrap_or_default();
    if age < SETTLED {
        return None;
    }
    let dstate = driver_state(s, rec);
    let needs_day_for_driver = match dstate {
        DriverState::Gone => false,
        DriverState::Alive => return None,
        DriverState::Unknown { has_driver: true } => return None,
        DriverState::Unknown { has_driver: false } => true,
    };
    if needs_day_for_driver && age < DEAD_OLD_AGE {
        return None;
    }
    if unapplied_pc_patch(s, record_path, rec, scope) && age < DEAD_OLD_AGE {
        return None;
    }
    if !ended(s, scope) {
        return None;
    }
    Some(DeadCandidate {
        path: record_path.to_owned(),
        unit: scope.to_owned(),
        driver: rec.get("driver").cloned(),
        driver_state: dstate,
        first_stamp,
        needs_day_for_driver,
    })
}
/// Phases (c)–(e) of the dead-record check (`specs/ap/run.md` R25): re-read the file, verify it is
/// still the same dead `"running"` record, build the closed record from that second reading, and
/// stat the file once more (mtime in nanoseconds, size, inode) directly before the atomic rename.
pub(crate) fn close_dead_candidate(
    s: &mut impl System,
    cand: &DeadCandidate,
) -> Result<Value, CloseFileErr> {
    let meta_l = std::fs::symlink_metadata(&cand.path).map_err(|_| CloseFileErr::Skipped)?;
    if !meta_l.file_type().is_file() {
        return Err(CloseFileErr::Skipped);
    }
    let mut file = std::fs::File::open(&cand.path).map_err(|_| CloseFileErr::Skipped)?;
    let meta_c = file.metadata().map_err(|_| CloseFileErr::Skipped)?;
    if !meta_c.file_type().is_file() {
        return Err(CloseFileErr::Skipped);
    }
    let stamp_l = FileStamp::from_meta(&meta_l);
    let stamp_c = FileStamp::from_meta(&meta_c);
    if stamp_l != stamp_c || !stamp_c.same_time_and_size(cand.first_stamp) {
        return Err(CloseFileErr::Skipped);
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|_| CloseFileErr::Skipped)?;
    let rec2: Value = serde_json::from_slice(&bytes).map_err(|_| CloseFileErr::Skipped)?;
    if !rec2.is_object() {
        return Err(CloseFileErr::Skipped);
    }
    if rec2["state"].as_str() != Some("running")
        || rec2["unit"].as_str() != Some(cand.unit.as_str())
        || rec2.get("driver") != cand.driver.as_ref()
    {
        return Err(CloseFileErr::Skipped);
    }
    if driver_state(s, &rec2) != cand.driver_state || !ended(s, &cand.unit) {
        return Err(CloseFileErr::Skipped);
    }
    let age = s.wall().duration_since(stamp_c.mtime()).unwrap_or_default();
    let owed = unapplied_pc_patch(s, &cand.path, &rec2, &cand.unit);
    if age < SETTLED || ((cand.needs_day_for_driver || owed) && age < DEAD_OLD_AGE) {
        return Err(CloseFileErr::Skipped);
    }
    let cause = if owed {
        DeadCause::PcPatchWaiting
    } else {
        DeadCause::DriverGone
    };
    let end_time = latest_run_mtime(&cand.path).ok_or(CloseFileErr::Io)?;
    let end_stamp = stamp(end_time);
    let cause_val = cause.to_value();
    let mut updated = rec2;
    updated["state"] = json!("killed");
    updated["end"] = json!(end_stamp);
    updated["cause"] = cause_val.clone();
    if let Some(last_attempt) = updated["attempts"]
        .as_array_mut()
        .and_then(|a| a.last_mut())
        && last_attempt["state"].as_str() == Some("running")
    {
        last_attempt["state"] = json!("killed");
        last_attempt["end"] = json!(end_stamp);
        last_attempt["cause"] = cause_val;
    }
    let mut out_bytes = serde_json::to_vec_pretty(&updated).map_err(|_| CloseFileErr::Io)?;
    out_bytes.push(b'\n');
    write_with_checked(
        &cand.path,
        &out_bytes,
        Some(OWNER_ONLY),
        true,
        Some(stamp_c),
    )?;
    Ok(updated)
}
/// One reading of an orphan: the record's modification time and size, when the scope reads ended.
fn settled(s: &mut impl System, record: &str, scope: &str) -> Result<(SystemTime, u64), Failure> {
    let still = |why: &str| fail("run_still_active", "close", json!(why));
    let at = std::fs::metadata(record).map_err(|_| still("the record cannot be read again"))?;
    let modified = at.modified().map_err(|_| still("the record has no time"))?;
    if !ended(s, scope) {
        return Err(still(scope));
    }
    Ok((modified, at.len()))
}
/// The name of a stage's transient scope: `ap-run-<36 of 0-9a-f->.scope`.
fn scope_name(name: &str) -> bool {
    let id = name
        .strip_prefix("ap-run-")
        .and_then(|r| r.strip_suffix(".scope"));
    let digit = |c: u8| c.is_ascii_digit() || (b'a'..=b'f').contains(&c) || c == b'-';
    id.is_some_and(|id| id.len() == 36 && id.bytes().all(digit))
}
pub fn cli(argv: &[OsString]) -> ExitCode {
    // The close form has a path of its own: a failed store call exits 3 (R14).
    answered(argv, |s, r| match r.get("close") {
        Some(_) => close(s, r).map(|v| (v, 0)),
        None => execute(s, r).map_err(Refused::from),
    })
}
/// One JSON request on stdin, the answer on stdout, a refusal on stderr with its exit.
fn answered(
    argv: &[OsString],
    execute: impl FnOnce(&mut crate::host::Host, &Value) -> Result<(Value, u8), Refused>,
) -> ExitCode {
    let result = (|| {
        require!(argv.is_empty() => "usage", "args");
        let mut bytes = vec![];
        std::io::stdin()
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| fail("io_error", "stdin", Value::Null))?;
        require!(bytes.len() as u64 <= LIMIT => "input_too_large", "stdin");
        let r: Value = serde_json::from_slice(&bytes)
            .map_err(|_| fail("invalid_input", "stdin", Value::Null))?;
        Ok(execute(&mut crate::host::Host, &r))
    })()
    .map_err(Refused::from)
    .and_then(|answer| answer);
    match result {
        Ok((v, status)) => {
            if writeln!(std::io::stdout(), "{v}").is_err() {
                return ExitCode::from(4);
            }
            ExitCode::from(status)
        }
        Err(e) => {
            let v = json!({"error":{"code":e.code,"field":e.field,"detail":e.detail}});
            if crate::host::say_refusal(v).is_err() {
                return ExitCode::from(4);
            }
            ExitCode::from(e.status)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AGY_PAST_END, BWRAP, MOVED, MOVED_WORK, SIGN_IN_MAX, agy_end, agy_renewal_copy,
        agy_resume_reason_text, agy_token_end, check_view, cpu_stat, cpu_sum, derive_agy,
        duration_seconds, git_error_first_line, glob, limit_text, lossy, parse_rfc3339, stamp,
        usage_seconds, valid_branch_name,
    };
    use serde_json::{Value, json};
    use std::time::{Duration, UNIX_EPOCH};
    #[test]
    fn cpu_stat_gives_usage_usec_alone() {
        assert_eq!(
            cpu_stat("ap-run-x.scope"),
            "/sys/fs/cgroup/agents.slice/ap-run-x.scope/cpu.stat"
        );
        assert_eq!(
            usage_seconds(b"usage_usec 2500000\nuser_usec 7\n"),
            Some(2.5)
        );
        assert_eq!(usage_seconds(b"user_usec 7\nusage_usec 0\n"), Some(0.0));
        for bad in [
            &b"usage_usec x\n"[..],
            b"usage_usec 1 2\n",
            b"usage_usec\n",
            b"usage_usec -1\n",
            b"user_usec 7\n",
            b"",
            b"usage_usec 1\xff\n",
        ] {
            assert_eq!(usage_seconds(bad), None, "{bad:?}");
        }
        // The first `usage_usec` line decides.
        assert_eq!(usage_seconds(b"usage_usec x\nusage_usec 1000000\n"), None);
        assert_eq!(cpu_sum(&json!([])), Value::Null);
        assert_eq!(cpu_sum(&json!([{"cpu_seconds": null}, {}])), Value::Null);
        let sum = json!([{"cpu_seconds": null}, {"cpu_seconds": 1.25}, {"cpu_seconds": 2.5}]);
        assert_eq!(cpu_sum(&sum), json!(3.75));
    }
    #[test]
    fn stamps_are_utc_rfc3339() {
        assert_eq!(stamp(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        let t = UNIX_EPOCH + Duration::from_secs(1_794_648_600);
        assert_eq!(stamp(t), "2026-11-14T09:30:00Z");
        let leap = UNIX_EPOCH + Duration::from_secs(951_782_400);
        assert_eq!(stamp(leap), "2000-02-29T00:00:00Z");
    }
    // spec: specs/ap/run-object.md#R9
    // spec: specs/ap/run-object.md#R14
    #[test]
    fn rfc3339_parser_and_duration_seconds() {
        for secs in [0_u64, 951_782_400, 1_794_648_600, 1_796_205_600] {
            let s = stamp(UNIX_EPOCH + Duration::from_secs(secs));
            assert_eq!(parse_rfc3339(&s), Some(secs), "{s}");
        }
        assert_eq!(
            parse_rfc3339("2026-12-09T10:00:00.500Z"),
            parse_rfc3339("2026-12-09T10:00:00Z")
        );
        assert_eq!(
            parse_rfc3339("2026-12-09T19:00:00+09:00"),
            parse_rfc3339("2026-12-09T10:00:00Z")
        );
        for bad in [
            "",
            "2026-12-09T10:00:00",
            "2026-02-29T00:00:00Z",
            "2026-12-09T24:00:00Z",
            "2026-12-09T10:60:00Z",
            "1969-12-31T23:59:59Z",
            "not-a-stamp",
        ] {
            assert_eq!(parse_rfc3339(bad), None, "{bad:?}");
        }
        // Record with start and end: end - start.
        let rec = json!({"start": "2026-12-09T10:00:00Z", "end": "2026-12-09T10:02:15Z"});
        assert_eq!(duration_seconds(&rec, None), Some(135));
        // End before start clamps to 0.
        let reversed = json!({"start": "2026-12-09T10:02:15Z", "end": "2026-12-09T10:00:00Z"});
        assert_eq!(duration_seconds(&reversed, None), Some(0));
        // Orphan with null end uses close_at; without close_at returns None.
        let orphan = json!({"start": "2026-12-09T10:00:00Z", "end": null});
        let close_at =
            UNIX_EPOCH + Duration::from_secs(parse_rfc3339("2026-12-09T10:05:00Z").unwrap());
        assert_eq!(duration_seconds(&orphan, None), None);
        assert_eq!(duration_seconds(&orphan, Some(close_at)), Some(300));
        // Orphan with end already set prefers record's end over close_at.
        assert_eq!(duration_seconds(&rec, Some(close_at)), Some(135));
        // Missing or malformed start/end leaves duration_seconds absent.
        assert_eq!(
            duration_seconds(&json!({"end": "2026-12-09T10:05:00Z"}), Some(close_at)),
            None
        );
        assert_eq!(
            duration_seconds(
                &json!({"start": "bad", "end": "2026-12-09T10:05:00Z"}),
                Some(close_at)
            ),
            None
        );
        assert_eq!(
            duration_seconds(
                &json!({"start": "2026-12-09T10:00:00Z", "end": "bad"}),
                Some(close_at)
            ),
            None
        );
    }
    #[test]
    fn first_line_patterns() {
        assert!(glob("Verdict: *", "Verdict: accept"));
        assert!(glob("Verdict: accept", "Verdict: accept"));
        assert!(!glob("Verdict: accept", "Verdict: accepted"));
        assert!(glob("*done", "all done"));
        assert!(glob("a*b*c", "aXbYc"));
        assert!(!glob("a*b*c", "aXbY"));
        assert!(!glob("Verdict: *", "verdict: accept"));
        assert!(glob("*", ""));
    }
    #[test]
    fn the_moved_text_holds_each_placeholder_once_and_in_order() {
        // `split_once` on the constant turns a move off silently when a placeholder is lost.
        assert_eq!(
            (MOVED.matches("{P}").count(), MOVED.matches("{A}").count()),
            (1, 1)
        );
        assert!(MOVED.find("{P}") < MOVED.find("{A}"));
        assert!(!MOVED_WORK.contains('{'));
    }
    #[test]
    fn usage_limit_texts() {
        assert!(limit_text(
            "You have hit your 5-hour limit · resets 6:30pm (UTC)"
        ));
        assert!(!limit_text("API Error: 500 internal"));
    }
    // spec: specs/ap/run-limits.md#R21
    #[test]
    fn agy_renewal_end_reads_one_instant_from_each_form() {
        let want = Some(1_796_205_600);
        for t in [
            "2026-12-02T10:00:00Z",
            "2026-12-02T10:00:00.123456789Z",
            "2026-12-02T19:00:00+09:00",
            "2026-12-02T09:30:00.5-00:30",
        ] {
            assert_eq!(agy_end(&json!(t)), want, "{t}");
        }
        assert_eq!(agy_end(&json!(AGY_PAST_END)), Some(946_684_800));
    }
    // spec: specs/ap/run-limits.md#R21
    #[test]
    fn agy_renewal_end_refuses_every_other_form() {
        for t in [
            "",
            "2026-12-02T10:00:00",
            "2026-12-02T10:00:00.1234567890Z",
            "2026-12-02T10:00:00.Z",
            "2026-12-02 10:00:00Z",
            "2026-12-02T10:00:00+0900",
            "2026-12-02T10:00:00+24:00",
            "2026-02-30T10:00:00Z",
            "2026-12-02T10:00:00Zx",
            "2026-12-02T10:00:00\u{e9}",
        ] {
            assert_eq!(agy_end(&json!(t)), None, "{t}");
        }
        assert_eq!(agy_end(&json!(1_796_205_600)), None);
        assert_eq!(agy_end(&Value::Null), None);
    }
    // spec: specs/ap/run-limits.md#R21
    #[test]
    fn agy_renewal_copy_replaces_only_the_end() {
        let inner = json!({
            "auth_method": "oauth",
            "expiry": "2030-01-01T00:00:00Z",
            "token": {
                "access_token": "synthetic-access",
                "refresh_token": "synthetic-refresh",
                "token_type": "Bearer",
                "expiry": "2026-12-02T10:00:00Z"
            }
        });
        let top = json!({
            "access_token": "synthetic-access",
            "refresh_token": "synthetic-refresh",
            "expiry": "2026-12-02T19:00:00+09:00"
        });
        for (raw, at) in [(inner, "/token/expiry"), (top, "/expiry")] {
            let bytes = serde_json::to_vec(&raw).unwrap();
            let (v, found, end) = agy_token_end(&bytes).expect("an end");
            assert_eq!((found, end), (at, 1_796_205_600));
            let copy = agy_renewal_copy(v, found).expect("a copy");
            let mut read: Value = serde_json::from_slice(&copy).unwrap();
            assert_eq!(read.pointer(at), Some(&json!(AGY_PAST_END)));
            let mut want = raw.clone();
            *want.pointer_mut(at).unwrap() = Value::Null;
            *read.pointer_mut(at).unwrap() = Value::Null;
            assert_eq!(read, want);
        }
        // No end, or no object: no copy is made.
        assert!(agy_token_end(br#"{"token":{"access_token":"x"}}"#).is_none());
        assert!(agy_token_end(b"not-a-token").is_none());
        assert!(
            agy_token_end(br#"{"token":{"expiry":7},"expiry":"2026-12-02T10:00:00Z"}"#).is_none()
        );
    }
    // spec: specs/ap/run-limits.md#R5
    #[test]
    fn derive_agy_strips_refresh_token_and_preserves_access_token() {
        let raw = json!({
            "auth_method": "oauth",
            "id_token_email": "u@example.invalid",
            "refresh_token": "top-rt-secret",
            "token": {
                "access_token": "at-keep-me",
                "refresh_token": "inner-rt-secret",
                "token_type": "Bearer",
                "expiry": "2026-12-01T15:00:00Z"
            }
        })
        .to_string();
        let derived = derive_agy(raw.as_bytes()).expect("derived bytes");
        let text = String::from_utf8(derived).unwrap();
        assert!(!text.contains("refresh_token"), "{text}");
        assert!(!text.contains("top-rt-secret"), "{text}");
        assert!(!text.contains("inner-rt-secret"), "{text}");
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["token"]["access_token"], "at-keep-me");
        assert_eq!(v["auth_method"], "oauth");
        assert!(derive_agy(&vec![b'x'; SIGN_IN_MAX + 1]).is_none());
    }
    // spec: specs/ap/run-limits.md#R12
    #[test]
    fn check_view_real_bwrap_isolates_secrets_and_network() {
        let probe = std::process::Command::new(BWRAP)
            .args([
                "--unshare-user",
                "--disable-userns",
                "--unshare-pid",
                "--unshare-net",
                "--ro-bind",
                "/usr",
                "/usr",
                "--symlink",
                "usr/bin",
                "/bin",
                "--symlink",
                "usr/lib",
                "/lib",
                "--symlink",
                "usr/lib64",
                "/lib64",
                "--symlink",
                "usr/sbin",
                "/sbin",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--",
                "/bin/true",
            ])
            .status();
        if !probe.is_ok_and(|s| s.success()) {
            return;
        }
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ap-check-view-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let words = check_view(&crate::host::Host, &lossy(&dir)).expect("check_view words");
        let mut live = words[1..].to_vec();
        let script = concat!(
            "for p in /root/.ssh /root/.claude /root/.gemini /root/.gnupg ",
            "/root/.google_authenticator /etc/agent-platform/credentials ",
            "/home/palantirkc/private /root/workspace/private; do ",
            "if [ -e \"$p\" ]; then echo \"LEAK:$p\"; exit 1; fi; done; ",
            "if touch /etc/ap-probe-ro 2>/dev/null; then echo 'ETC_RW'; exit 2; fi; ",
            "touch ./probe-ok && rm ./probe-ok || { echo 'DIR_RO'; exit 3; }; ",
            "echo 'CHECK_VIEW_ISOLATION_OK'"
        );
        live.extend(["/bin/sh", "-c", script].map(str::to_owned));
        let out = std::process::Command::new(BWRAP)
            .args(&live)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains("CHECK_VIEW_ISOLATION_OK"),
            "check_view bwrap probe failed: status={:?} stdout={stdout} stderr={stderr}",
            out.status
        );
    }

    // spec: specs/ap/run.md#R65
    #[test]
    fn codex_caps_effort_at_high() {
        use super::Runtime;
        assert!(Runtime::Codex.effort_ok("gpt-6.2-sol", "low"));
        assert!(Runtime::Codex.effort_ok("gpt-6.2-sol", "medium"));
        assert!(Runtime::Codex.effort_ok("gpt-6.2-sol", "high"));
        assert!(!Runtime::Codex.effort_ok("gpt-6.2-sol", "xhigh"));
    }

    // spec: specs/ap/run.md#R70
    // spec: specs/ap/run.md#R72
    // spec: specs/ap/run.md#R73
    #[test]
    fn agy_resume_reason_text_matches_not_found_404_and_token_expired_only() {
        let observed = concat!(
            "error: NOT_FOUND (code 404): Requested entity was not found.\n",
            "AGY_ERROR: {\"short_error\":\"NOT_FOUND (code 404): Requested entity was not found.\",",
            "\"status\":\"NOT_FOUND\",\"error_code\":404,\"code_kind\":\"http\",",
            "\"retryable\":false,\"error_id\":\"788a17fa-0d9f-4f83-9370-940a2382e6cb-90\"}\n",
        );
        assert_eq!(agy_resume_reason_text(observed), Some("NOT_FOUND/404"));
        assert_eq!(
            agy_resume_reason_text(
                "AGY_ERROR {\"status\":\"NOT_FOUND\",\"error_code\":404,\"retryable\":false}\n"
            ),
            Some("NOT_FOUND/404")
        );
        assert_eq!(
            agy_resume_reason_text(
                "AGY_ERROR: {\"status\":\"INTERNAL\",\"error_code\":500}\nAGY_ERROR: {\"status\":\"NOT_FOUND\",\"error_code\":404}\n"
            ),
            Some("NOT_FOUND/404")
        );
        let expired = concat!(
            "error: oauth2: token expired and refresh token is not set\n",
            "AGY_ERROR: {\"short_error\":\"oauth2: token expired and refresh token is not set\",",
            "\"status\":\"UNAUTHENTICATED\",\"error_code\":401,\"code_kind\":\"http\",",
            "\"retryable\":false}\n",
        );
        assert_eq!(agy_resume_reason_text(expired), Some("token_expired"));
        assert_eq!(
            agy_resume_reason_text(
                "AGY_ERROR {\"short_error\":\"rpc failed: oauth2: token expired\"}\n"
            ),
            Some("token_expired")
        );
        assert_eq!(
            agy_resume_reason_text(
                "AGY_ERROR: {\"status\":\"NOT_FOUND\",\"error_code\":404}\nAGY_ERROR: {\"short_error\":\"oauth2: token expired and refresh token is not set\"}\n"
            ),
            Some("token_expired")
        );
        assert_eq!(
            agy_resume_reason_text(
                "AGY_ERROR: {\"short_error\":\"oauth2: token expired\"}\nAGY_ERROR: {\"status\":\"NOT_FOUND\",\"error_code\":404}\n"
            ),
            Some("NOT_FOUND/404")
        );
        // Other statuses, other codes, a different final AGY_ERROR, missing prefix, or non-string short_error must not match.
        for bad in [
            "",
            "error: NOT_FOUND (code 404): Requested entity was not found.\n",
            "error: oauth2: token expired and refresh token is not set\n",
            "AGY_ERROR: {\"status\":\"INTERNAL\",\"error_code\":500,\"retryable\":true}\n",
            "AGY_ERROR: {\"status\":\"NOT_FOUND\",\"error_code\":500}\n",
            "AGY_ERROR: {\"status\":\"INVALID_ARGUMENT\",\"error_code\":404}\n",
            "AGY_ERROR: {\"status\":\"NOT_FOUND\",\"error_code\":\"404\"}\n",
            "AGY_ERROR: {\"status\":\"NOT_FOUND\",\"error_code\":404}\nAGY_ERROR: {\"status\":\"INTERNAL\",\"error_code\":500}\n",
            "AGY_ERROR: {\"short_error\":\"oauth2: token expired and refresh token is not set\"}\nAGY_ERROR: {\"status\":\"INTERNAL\",\"error_code\":500}\n",
            "AGY_ERROR: {\"short_error\":\"oauth2: invalid_grant\"}\n",
            "AGY_ERROR: {\"short_error\":123}\n",
            "AGY_ERROR_EXTRA: {\"status\":\"NOT_FOUND\",\"error_code\":404}\n",
            "AGY_ERROR_EXTRA: {\"short_error\":\"oauth2: token expired\"}\n",
            "AGY_ERROR: not-json\n",
        ] {
            assert_eq!(agy_resume_reason_text(bad), None, "{bad:?}");
        }
    }

    // spec: specs/ap/run.md#R88
    // Fails on the code before: `hold_patch` neither synced equal existing files nor synced the
    // parent directory, so `PATCH_DROP` could run before durability and a sync failure on an equal
    // file was still accepted as held (settling the debt).
    #[test]
    fn pc_r88_hold_patch_syncs_file_and_dir_before_drop_and_keeps_debt_on_sync_failure() {
        use super::{HOLD_SYNC_HOOK, pc};
        use crate::check::Stages;
        use crate::host::{Answer, Reply, System};
        use std::cell::RefCell;
        use std::path::{Path, PathBuf};
        use std::rc::Rc;

        struct HookGuard;
        impl Drop for HookGuard {
            fn drop(&mut self) {
                HOLD_SYNC_HOOK.with(|h| {
                    *h.borrow_mut() = None;
                });
            }
        }
        struct FakeSys {
            egress_log: PathBuf,
            patch: Vec<u8>,
            events: Rc<RefCell<Vec<String>>>,
        }
        impl System for FakeSys {
            fn call(&mut self, program: &str, args: &[String], _input: &Value, _ms: u64) -> Answer {
                if program == "systemctl" {
                    return Ok(Reply {
                        success: false,
                        exit: Some(3),
                        bytes: vec![],
                        stdout: b"inactive\n".to_vec(),
                    });
                }
                if args.iter().any(|a| a.contains("ap-stage-drop")) {
                    self.events.borrow_mut().push("drop".to_owned());
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        bytes: vec![],
                        stdout: vec![],
                    });
                }
                Ok(Reply {
                    success: false,
                    exit: Some(1),
                    bytes: vec![],
                    stdout: vec![],
                })
            }
            fn call_limit(
                &mut self,
                _program: &str,
                args: &[String],
                _input: &Value,
                _ms: u64,
                _limit: u64,
            ) -> Answer {
                if args.iter().any(|a| a.contains("ap-stage-patch")) {
                    self.events.borrow_mut().push("fetch".to_owned());
                    let mut out = format!("patch {}\n", self.patch.len()).into_bytes();
                    out.extend_from_slice(&self.patch);
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        bytes: vec![],
                        stdout: out,
                    });
                }
                Ok(Reply {
                    success: false,
                    exit: Some(1),
                    bytes: vec![],
                    stdout: vec![],
                })
            }
            fn environment(&self) -> Vec<(String, String)> {
                vec![(
                    "AP_EGRESS_LOG".to_owned(),
                    self.egress_log.to_string_lossy().into_owned(),
                )]
            }
        }

        let base = std::env::temp_dir().join(format!(
            "ap-hold-sync-{}",
            super::new_session_id(&crate::host::Host).unwrap()
        ));
        let owed_dir = base.join("pc-patches");
        std::fs::create_dir_all(&owed_dir).unwrap();
        let out = base.join("x.md");
        let other_rec = base.join("x.md.run.json");
        std::fs::write(&other_rec, r#"{"unit":"other.scope","patch":null}"#).unwrap();
        let stages = Stages {
            ssh: "u@pc".to_owned(),
            work: "/pc/work".to_owned(),
        };
        let key = "0123456789abcdef";
        let patch = b"diff --git a/a.txt b/a.txt\n".to_vec();
        let write_owed = |nonce: &str| {
            let p = owed_dir.join(format!("{nonce}.json"));
            let body = json!({
                "out": out.to_string_lossy(),
                "unit": "mine.scope",
                "nonce": nonce,
                "key": key,
                "ssh": stages.ssh,
                "work": stages.work,
            });
            std::fs::write(&p, body.to_string()).unwrap();
            p
        };
        let set_hook = |events: Rc<RefCell<Vec<String>>>, fail_on: Option<&'static str>| {
            HOLD_SYNC_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |kind: &str, _p: &Path| {
                    events.borrow_mut().push(kind.to_owned());
                    if fail_on == Some(kind) {
                        Err(std::io::Error::other(format!("injected {kind} failure")))
                    } else {
                        Ok(())
                    }
                }));
            });
            HookGuard
        };

        // (a) New file: fetch -> sync_file -> sync_dir -> drop, debt settled.
        let debt_new = write_owed("nonce-a");
        let events = Rc::new(RefCell::new(Vec::new()));
        let _g = set_hook(Rc::clone(&events), None);
        let mut sys = FakeSys {
            egress_log: base.join("egress.log"),
            patch: patch.clone(),
            events: Rc::clone(&events),
        };
        let c = pc::collect_for(&mut sys, &stages, key);
        assert!(!c.owed);
        assert!(!debt_new.exists());
        assert_eq!(
            *events.borrow(),
            vec!["fetch", "sync_file", "sync_dir", "drop"]
        );
        drop(_g);

        // (b) Existing file with equal bytes: still sync_file -> sync_dir -> drop, debt settled.
        let debt_eq = write_owed("nonce-b");
        let eq_path = base.join("x.md.nonce-b.patch");
        std::fs::write(&eq_path, &patch).unwrap();
        let events = Rc::new(RefCell::new(Vec::new()));
        let _g = set_hook(Rc::clone(&events), None);
        let mut sys = FakeSys {
            egress_log: base.join("egress.log"),
            patch: patch.clone(),
            events: Rc::clone(&events),
        };
        let c = pc::collect_for(&mut sys, &stages, key);
        assert!(!c.owed);
        assert!(!debt_eq.exists());
        assert_eq!(
            *events.borrow(),
            vec!["fetch", "sync_file", "sync_dir", "drop"]
        );
        drop(_g);

        // (c) Failing file sync on equal existing files: no drop, debt stays, files preserved.
        let debt_fail_file = write_owed("nonce-c");
        let primary_c = base.join("x.md.nonce-c.patch");
        let aside_c = owed_dir.join("nonce-c.patch");
        std::fs::write(&primary_c, &patch).unwrap();
        std::fs::write(&aside_c, &patch).unwrap();
        let events = Rc::new(RefCell::new(Vec::new()));
        let _g = set_hook(Rc::clone(&events), Some("sync_file"));
        let mut sys = FakeSys {
            egress_log: base.join("egress.log"),
            patch: patch.clone(),
            events: Rc::clone(&events),
        };
        let c = pc::collect_for(&mut sys, &stages, key);
        assert!(c.owed);
        assert!(debt_fail_file.exists());
        assert!(!events.borrow().iter().any(|e| e == "drop"));
        assert_eq!(std::fs::read(&primary_c).unwrap(), patch);
        assert_eq!(std::fs::read(&aside_c).unwrap(), patch);
        drop(_g);
        let _ = std::fs::remove_file(&debt_fail_file);

        // (d) Failing dir sync on new files: no drop, debt stays, new files removed.
        let debt_fail_dir = write_owed("nonce-d");
        let primary_d = base.join("x.md.nonce-d.patch");
        let aside_d = owed_dir.join("nonce-d.patch");
        let events = Rc::new(RefCell::new(Vec::new()));
        let _g = set_hook(Rc::clone(&events), Some("sync_dir"));
        let mut sys = FakeSys {
            egress_log: base.join("egress.log"),
            patch,
            events: Rc::clone(&events),
        };
        let c = pc::collect_for(&mut sys, &stages, key);
        assert!(c.owed);
        assert!(debt_fail_dir.exists());
        assert!(!events.borrow().iter().any(|e| e == "drop"));
        assert!(!primary_d.exists());
        assert!(!aside_d.exists());
        drop(_g);

        let _ = std::fs::remove_dir_all(&base);
    }

    // spec: specs/ap/run.md#R88
    // Fails on the code before: `late_patch` only appended held local paths to the unmatched-record
    // stderr line, silently dropping the PC kept path for `Fetched::Kept`.
    #[test]
    fn pc_r88_late_kept_without_record_names_pc_path_in_stderr_line() {
        use super::{late_patch, late_unmatched_line, pc};
        let kept_path = "/pc/work/kept/0123456789abcdef.nonce1";
        let fetched = pc::Fetched::Kept(kept_path.to_owned());
        let line = late_unmatched_line("/tmp/x.md", "ap-run-u.scope", &fetched, None);
        assert_eq!(
            line,
            format!(
                "ap run: /tmp/x.md.run.json: not the record of ap-run-u.scope, or it has a patch; it is left; the tree is kept on the PC as {kept_path}"
            )
        );
        let held_line = late_unmatched_line(
            "/tmp/x.md",
            "ap-run-u.scope",
            &pc::Fetched::Gone,
            Some("/tmp/x.md.n1.patch"),
        );
        assert_eq!(
            held_line,
            "ap run: /tmp/x.md.run.json: not the record of ap-run-u.scope, or it has a patch; it is left; the patch is kept as /tmp/x.md.n1.patch, not screened"
        );
        // Unreadable and other-launch records are left untouched and `late_patch` returns true.
        let base = std::env::temp_dir().join(format!(
            "ap-late-kept-{}",
            super::new_session_id(&crate::host::Host).unwrap()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let out = base.join("x.md");
        let rec = base.join("x.md.run.json");
        std::fs::write(&rec, "{corrupt").unwrap();
        let d1 = late_patch(
            &mut crate::host::Host,
            out.to_str().unwrap(),
            "mine.scope",
            "nonce1",
            pc::Fetched::Kept(kept_path.to_owned()),
        );
        assert!(d1.settle && !d1.drop_pc);
        assert_eq!(std::fs::read_to_string(&rec).unwrap(), "{corrupt");
        let other = r#"{"unit":"other.scope","patch":null}"#;
        std::fs::write(&rec, other).unwrap();
        let d2 = late_patch(
            &mut crate::host::Host,
            out.to_str().unwrap(),
            "mine.scope",
            "nonce1",
            pc::Fetched::Kept(kept_path.to_owned()),
        );
        assert!(d2.settle && !d2.drop_pc);
        assert_eq!(std::fs::read_to_string(&rec).unwrap(), other);
        let _ = std::fs::remove_dir_all(&base);
    }

    // spec: specs/ap/run.md#R88
    #[test]
    fn pc_r88_patch_disposition_table() {
        use super::{PatchDisposition, PatchOutcome, patch_disposition};
        // (empty, applied, applied_synced, held_synced, expected)
        const CASES: [(bool, bool, bool, bool, bool); 16] = [
            (false, false, false, false, false),
            (false, false, false, true, true),
            (false, false, true, false, false),
            (false, false, true, true, true),
            (false, true, false, false, false),
            (false, true, false, true, true),
            (false, true, true, false, true),
            (false, true, true, true, true),
            (true, false, false, false, true),
            (true, false, false, true, true),
            (true, false, true, false, true),
            (true, false, true, true, true),
            (true, true, false, false, true),
            (true, true, false, true, true),
            (true, true, true, false, true),
            (true, true, true, true, true),
        ];
        for (empty, applied, applied_synced, held_synced, expected) in CASES {
            assert_eq!(
                patch_disposition(PatchOutcome {
                    empty,
                    applied,
                    applied_synced,
                    held_synced,
                }),
                PatchDisposition {
                    drop_pc: expected,
                    settle: expected,
                },
                "empty={empty} applied={applied} applied_synced={applied_synced} held_synced={held_synced}"
            );
        }
    }

    // spec: specs/ap/run.md#R88
    // Fails on the code before: `attempt` had a later `else if is_patch { should_drop = true; }`
    // that turned back the double-failure decision (no drop, debt stays), `sync_applied` skipped
    // modified files' directories, and a held copy of an applied patch left `patch_detail` null.
    #[test]
    fn pc_r88_applied_patch_syncs_before_drop_and_falls_back_to_hold() {
        use super::{
            APPLY_SYNC_HOOK, HOLD_SYNC_HOOK, Launch, Limits, Object, Renewed, Request, Runtime,
            Tally, attempt, pc,
        };
        use crate::check::Stages;
        use crate::host::{Answer, Host, Reply, System};
        use std::cell::RefCell;
        use std::path::{Path, PathBuf};
        use std::rc::Rc;
        use std::time::Duration;

        struct HookGuard;
        impl Drop for HookGuard {
            fn drop(&mut self) {
                APPLY_SYNC_HOOK.with(|h| {
                    *h.borrow_mut() = None;
                });
                HOLD_SYNC_HOOK.with(|h| {
                    *h.borrow_mut() = None;
                });
            }
        }
        struct FakeSys {
            egress_log: PathBuf,
            owed_dir: PathBuf,
            home: PathBuf,
            patch: Vec<u8>,
            events: Rc<RefCell<Vec<String>>>,
            nonce: Rc<RefCell<Option<String>>>,
        }
        impl System for FakeSys {
            fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
                if program == "systemctl" {
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        bytes: vec![],
                        stdout: b"inactive\n".to_vec(),
                    });
                }
                if program == "/usr/bin/env" {
                    if args.iter().any(|a| a.contains("ap-stage-drop")) {
                        self.events.borrow_mut().push("drop".to_owned());
                        return Ok(Reply {
                            success: true,
                            exit: Some(0),
                            bytes: vec![],
                            stdout: vec![],
                        });
                    }
                    if args.iter().any(|a| a.contains("ap-stage-fetch")) {
                        return Ok(Reply {
                            success: false,
                            exit: Some(1),
                            bytes: vec![],
                            stdout: vec![],
                        });
                    }
                }
                Host.call(program, args, input, ms)
            }
            fn call_limit(
                &mut self,
                program: &str,
                args: &[String],
                input: &Value,
                ms: u64,
                limit: u64,
            ) -> Answer {
                if program == "/usr/bin/env" && args.iter().any(|a| a.contains("ap-stage-patch")) {
                    if let Ok(entries) = std::fs::read_dir(&self.owed_dir) {
                        let found = entries
                            .flatten()
                            .map(|e| e.path())
                            .find(|p| p.extension().is_some_and(|x| x == "json"))
                            .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()));
                        *self.nonce.borrow_mut() = found;
                    }
                    self.events.borrow_mut().push("fetch".to_owned());
                    let mut out = format!("patch {}\n", self.patch.len()).into_bytes();
                    out.extend_from_slice(&self.patch);
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        bytes: vec![],
                        stdout: out,
                    });
                }
                Host.call_limit(program, args, input, ms, limit)
            }
            fn launch(
                &mut self,
                _argv: &[String],
                _env: &[(String, String)],
                cwd: &str,
                files: [std::fs::File; 3],
            ) -> std::io::Result<std::process::Child> {
                let [stdin, stdout, stderr] = files;
                let line = r#"{"type":"result","subtype":"success","is_error":false,"result":"done","num_turns":1,"usage":{"input_tokens":1,"output_tokens":1}}"#;
                std::process::Command::new("sh")
                    .args(["-c", &format!("printf '%s\\n' '{line}'")])
                    .current_dir(cwd)
                    .stdin(stdin)
                    .stdout(stdout)
                    .stderr(stderr)
                    .spawn()
            }
            fn environment(&self) -> Vec<(String, String)> {
                let mut env = vec![(
                    "AP_EGRESS_LOG".to_owned(),
                    self.egress_log.to_string_lossy().into_owned(),
                )];
                if let Ok(path) = std::env::var("PATH") {
                    env.push(("PATH".to_owned(), path));
                }
                env.push(("HOME".to_owned(), self.home.to_string_lossy().into_owned()));
                env.push(("USER".to_owned(), "u".to_owned()));
                env.push(("LOGNAME".to_owned(), "u".to_owned()));
                env
            }
            fn home(&self) -> Option<PathBuf> {
                Some(self.home.clone())
            }
        }

        let git_in = |cwd: &Path, args: &[&str]| -> Vec<u8> {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            out.stdout
        };
        let make_repo = |dir: &Path| {
            let top = dir.join("cwd");
            std::fs::create_dir_all(top.join("moddir")).unwrap();
            std::fs::create_dir_all(top.join("gone")).unwrap();
            std::fs::write(top.join("moddir/m.txt"), b"old\n").unwrap();
            std::fs::write(top.join("gone/old.txt"), b"bye\n").unwrap();
            git_in(&top, &["init", "-q"]);
            git_in(
                &top,
                &[
                    "remote",
                    "add",
                    "origin",
                    "https://github.com/example/repo.git",
                ],
            );
            git_in(&top, &["config", "user.email", "t@example.invalid"]);
            git_in(&top, &["config", "user.name", "Test"]);
            git_in(&top, &["add", "."]);
            git_in(&top, &["commit", "-q", "-m", "init"]);
            let head = String::from_utf8(git_in(&top, &["rev-parse", "HEAD"]))
                .unwrap()
                .trim()
                .to_owned();
            (top, head)
        };
        let base = std::env::temp_dir().join(format!(
            "ap-apply-sync-{}",
            super::new_session_id(&Host).unwrap()
        ));
        // Build a valid binary git patch once from a clean repo.
        let patch_src = base.join("patch-src");
        let (patch_top, _) = make_repo(&patch_src);
        std::fs::write(patch_top.join("moddir/m.txt"), b"changed\n").unwrap();
        std::fs::create_dir_all(patch_top.join("sub/nested")).unwrap();
        std::fs::write(patch_top.join("sub/nested/new.txt"), b"created\n").unwrap();
        std::fs::remove_file(patch_top.join("gone/old.txt")).unwrap();
        git_in(&patch_top, &["add", "-A"]);
        let patch = git_in(
            &patch_top,
            &[
                "diff",
                "--cached",
                "--binary",
                "--full-index",
                "--no-renames",
            ],
        );
        assert_eq!(
            pc::patch_kinds(&patch),
            vec![
                pc::PatchKind::Deleted,
                pc::PatchKind::Modified,
                pc::PatchKind::Created,
            ]
        );
        assert_eq!(
            pc::patch_kinds(b"diff --git a/x b/y\nrename from x\nrename to y\n"),
            vec![pc::PatchKind::Renamed]
        );

        let set_hooks = |events: Rc<RefCell<Vec<String>>>,
                         fail_apply: Option<&'static str>,
                         fail_hold: Option<&'static str>| {
            let e1 = Rc::clone(&events);
            APPLY_SYNC_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |kind: &str, p: &Path| {
                    e1.borrow_mut().push(format!("{kind}:{}", p.display()));
                    if fail_apply == Some(kind) {
                        Err(std::io::Error::other(format!("injected {kind} failure")))
                    } else {
                        Ok(())
                    }
                }));
            });
            let e2 = Rc::clone(&events);
            HOLD_SYNC_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |kind: &str, _p: &Path| {
                    e2.borrow_mut().push(format!("hold_{kind}"));
                    if fail_hold == Some(kind) {
                        Err(std::io::Error::other(format!(
                            "injected hold_{kind} failure"
                        )))
                    } else {
                        Ok(())
                    }
                }));
            });
            HookGuard
        };
        let run_case =
            |name: &str, fail_apply: Option<&'static str>, fail_hold: Option<&'static str>| {
                let dir = base.join(name);
                let (top, head) = make_repo(&dir);
                let scratch = dir.join("scratch");
                std::fs::create_dir_all(&scratch).unwrap();
                let prompt = dir.join("prompt.md");
                std::fs::write(&prompt, b"do it\n").unwrap();
                let out = dir.join("x.md");
                let out_str = out.to_string_lossy().into_owned();
                let owed_dir = dir.join("pc-patches");
                let stages = Stages {
                    ssh: "u@pc".to_owned(),
                    work: "/pc/work".to_owned(),
                };
                let key = "0123456789abcdef";
                let placed = pc::Placed::test_placed(stages, key.to_owned(), Some(head));
                let q = Request {
                    role: "implementer".to_owned(),
                    accounts: vec![],
                    model: "sonnet".to_owned(),
                    effort: "low".to_owned(),
                    cwd: top.to_string_lossy().into_owned(),
                    prompt: prompt.to_string_lossy().into_owned(),
                    prompt_sha256: "0".repeat(64),
                    out: out_str.clone(),
                    timeout: 30,
                    expect_line: None,
                    must_read: false,
                    resume: None,
                    moved: None,
                    base_env: vec![],
                    runtime: Runtime::Claude,
                    spent: None,
                    token_ceiling: None,
                    token_before: 0,
                    argument: String::new(),
                    home: None,
                    policy: None,
                    key_accounts: vec![],
                    batch_key_file: None,
                    intent: None,
                    store: None,
                    limits: Limits {
                        scratch: scratch.to_string_lossy().into_owned(),
                        home: dir.to_string_lossy().into_owned(),
                        write: vec![],
                        over: vec![],
                        read_only: vec![],
                        show: false,
                        given: serde_json::Map::new(),
                    },
                    host: true,
                    instruction_files: vec![],
                    pc: None,
                    pc_env: vec![],
                    place_wait_seconds: 0,
                    initial_head: None,
                    front_end_note: None,
                    front_end_writers: Vec::new(),
                    front_end_list: None,
                    front_end_trees: Vec::new(),
                };
                let tally = Tally::default();
                let launch = Launch {
                    earlier: &[],
                    lead: None,
                    resume: None,
                    ask: false,
                    ready: None,
                    proxy: None,
                    hooks: None,
                    tally: &tally,
                    bound: Duration::from_secs(30),
                    pc: Some(&placed),
                    reason: None,
                    agy_resume: None,
                    reading: None,
                    host_bound: None,
                    host_wait_seconds: 0,
                    pc_windows_available_mb: None,
                    pc_windows_unknown: None,
                };
                let open_rw = |p: &Path| {
                    std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .open(p)
                        .unwrap()
                };
                let files = (
                    open_rw(&dir.join("x.md.stream.jsonl")),
                    open_rw(&dir.join("x.md.err")),
                );
                let events = Rc::new(RefCell::new(Vec::new()));
                let nonce = Rc::new(RefCell::new(None));
                let _g = set_hooks(Rc::clone(&events), fail_apply, fail_hold);
                let mut sys = FakeSys {
                    egress_log: dir.join("egress.log"),
                    owed_dir: owed_dir.clone(),
                    home: dir.clone(),
                    patch: patch.clone(),
                    events: Rc::clone(&events),
                    nonce: Rc::clone(&nonce),
                };
                let mut renewed = Renewed::default();
                let (record, _, _) = attempt(
                    &mut sys,
                    &q,
                    "pc-u",
                    &files,
                    &launch,
                    &Object::default(),
                    &mut renewed,
                );
                let nonce = nonce.borrow().clone().expect("debt nonce captured");
                let debt = owed_dir.join(format!("{nonce}.json"));
                let ev = events.borrow().clone();
                drop(_g);
                (record, top, out_str, owed_dir, nonce, debt, ev)
            };

        // (a) `ok` author: sync files and dirs (including modified dir and parents of created
        // nested dirs, skipping pruned `gone/`), drop, settle.
        let (rec_a, top_a, _, _, _, debt_a, ev_a) = run_case("a", None, None);
        assert_eq!(rec_a["state"], "ok");
        assert!(rec_a["patch_detail"].is_null());
        assert!(!debt_a.exists());
        let drop_pos = ev_a.iter().position(|e| e == "drop").unwrap();
        let file_m = format!("apply_sync_file:{}", top_a.join("moddir/m.txt").display());
        let file_new = format!(
            "apply_sync_file:{}",
            top_a.join("sub/nested/new.txt").display()
        );
        let dir_mod = format!("apply_sync_dir:{}", top_a.join("moddir").display());
        let dir_nested = format!("apply_sync_dir:{}", top_a.join("sub/nested").display());
        let dir_sub = format!("apply_sync_dir:{}", top_a.join("sub").display());
        let dir_top = format!("apply_sync_dir:{}", top_a.display());
        assert!(!ev_a.iter().any(|e| e.contains("gone/old.txt")));
        for want in [
            &file_m,
            &file_new,
            &dir_mod,
            &dir_nested,
            &dir_sub,
            &dir_top,
        ] {
            let pos = ev_a
                .iter()
                .position(|e| e == want)
                .unwrap_or_else(|| panic!("missing {want} in {ev_a:?}"));
            assert!(pos < drop_pos, "{want} must precede drop in {ev_a:?}");
        }
        assert!(
            ev_a.iter().position(|e| e == &file_new).unwrap()
                < ev_a.iter().position(|e| e == &dir_nested).unwrap()
        );

        // (b) Applied file sync fails -> falls back to `hold_patch` at `<out>.<nonce>.patch`
        // (never `<out>.patch`), records it in `patch_detail`, then drops and settles.
        let (rec_b, _, out_b, _, nonce_b, debt_b, ev_b) =
            run_case("b", Some("apply_sync_file"), None);
        assert_eq!(rec_b["state"], "ok");
        assert!(!debt_b.exists());
        let held_b = format!("{out_b}.{nonce_b}.patch");
        assert_eq!(std::fs::read(&held_b).unwrap(), patch);
        assert!(!PathBuf::from(format!("{out_b}.patch")).exists());
        let detail_b = rec_b["patch_detail"].as_str().expect("patch_detail set");
        assert!(
            detail_b.contains(&held_b),
            "patch_detail {detail_b:?} must name {held_b}"
        );
        assert_eq!(rec_b["attempts"][0]["patch_detail"], rec_b["patch_detail"]);
        let hold_f = ev_b.iter().position(|e| e == "hold_sync_file").unwrap();
        let hold_d = ev_b.iter().position(|e| e == "hold_sync_dir").unwrap();
        let drop_pos = ev_b.iter().position(|e| e == "drop").unwrap();
        assert!(hold_f < hold_d && hold_d < drop_pos);

        // (c) Both applied dir sync and `hold_patch` fail -> no drop, debt stays.
        let (rec_c, _, out_c, owed_c, nonce_c, debt_c, ev_c) =
            run_case("c", Some("apply_sync_dir"), Some("sync_dir"));
        assert_eq!(rec_c["state"], "ok");
        assert!(debt_c.exists(), "debt must stay on double failure");
        assert!(!PathBuf::from(format!("{out_c}.{nonce_c}.patch")).exists());
        assert!(!PathBuf::from(format!("{out_c}.patch")).exists());
        assert!(!owed_c.join(format!("{nonce_c}.patch")).exists());
        assert!(
            !ev_c.iter().any(|e| e == "drop"),
            "no PATCH_DROP may be sent on double failure: {ev_c:?}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn git_error_first_line_prefers_fatal_or_error() {
        let reply = |bytes: &[u8]| crate::host::Reply {
            success: false,
            exit: Some(128),
            bytes: bytes.to_vec(),
            stdout: Vec::new(),
        };
        assert_eq!(
            git_error_first_line(&reply(
                b"warning: unable to access '/root/.config/git/attributes': Permission denied\n\
                  fatal: bad object HEAD\n"
            )),
            Some("fatal: bad object HEAD".to_owned())
        );
        assert_eq!(
            git_error_first_line(&reply(b"warning: something\nerror: bad ref\n")),
            Some("error: bad ref".to_owned())
        );
        assert_eq!(
            git_error_first_line(&reply(b"warning: only a warning\n")),
            Some("warning: only a warning".to_owned())
        );
        assert_eq!(git_error_first_line(&reply(b"")), None);
        assert_eq!(git_error_first_line(&reply(b"   \n\n")), None);
    }

    // spec: specs/ap/run.md#R63
    // spec: specs/ap/run.md#R88
    #[test]
    fn pc_r88_held_patch_detail_keeps_filename_whole() {
        use super::{APPLY_SYNC_HOOK, pc, settle_applied_patch};
        use std::path::Path;

        struct HookGuard;
        impl Drop for HookGuard {
            fn drop(&mut self) {
                APPLY_SYNC_HOOK.with(|h| {
                    *h.borrow_mut() = None;
                });
            }
        }
        let base = std::env::temp_dir().join(format!(
            "ap-held-detail-{}",
            super::new_session_id(&crate::host::Host).unwrap()
        ));
        let long_dir = base
            .join("a".repeat(120))
            .join("b".repeat(120))
            .join("c".repeat(120));
        std::fs::create_dir_all(&long_dir).unwrap();
        let top = base.join("cwd");
        std::fs::create_dir_all(&top).unwrap();
        std::fs::write(top.join("f.txt"), b"hi\n").unwrap();
        let out = long_dir.join("out\tfile.md");
        let out_str = out.to_string_lossy().into_owned();
        let nonce = "12345678-1234-1234-1234-123456789abc";
        let masked_filename = format!("out?file.md.{nonce}.patch");
        let aside = base.join("pc-patches").join(format!("{nonce}.patch"));
        let entries = [pc::PatchPath {
            path: "f.txt".to_owned(),
            kind: pc::PatchKind::Modified,
        }];
        APPLY_SYNC_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(|kind: &str, _p: &Path| {
                if kind == "apply_sync_dir" {
                    Err(std::io::Error::other("injected dir sync failure"))
                } else {
                    Ok(())
                }
            }));
        });
        let _g = HookGuard;
        let (disp, detail) = settle_applied_patch(
            &out_str,
            nonce,
            &aside,
            b"diff --git a/f.txt b/f.txt\n",
            (&top, &entries),
        );
        let _ = std::fs::remove_dir_all(&base);

        assert!(disp.drop_pc && disp.settle);
        let detail = detail.expect("patch_detail must be set when held");
        assert!(
            detail.len() <= 300,
            "detail too long ({}): {detail:?}",
            detail.len()
        );
        assert!(
            !detail.chars().any(char::is_control),
            "control chars must be masked: {detail:?}"
        );
        assert!(
            detail.ends_with(&masked_filename),
            "held file name {masked_filename:?} must be whole at end of {detail:?}"
        );
        assert!(
            detail.contains('?'),
            "tab in path must be masked as '?': {detail:?}"
        );
    }

    // spec: specs/ap/run.md#R88
    #[test]
    fn pc_r88_record_saved_before_drop_and_no_drop_when_unsavable() {
        use super::{
            Launch, Limits, Object, Renewed, Request, Runtime, Tally, attempt, pc, record_path,
        };
        use crate::check::Stages;
        use crate::host::{Answer, Host, Reply, System};
        use std::cell::RefCell;
        use std::path::{Path, PathBuf};
        use std::rc::Rc;
        use std::time::Duration;

        struct FakeSys {
            egress_log: PathBuf,
            owed_dir: PathBuf,
            home: PathBuf,
            record_file: PathBuf,
            block_record_at_fetch: bool,
            patch: Vec<u8>,
            events: Rc<RefCell<Vec<String>>>,
            nonce: Rc<RefCell<Option<String>>>,
            record_at_drop: Rc<RefCell<Option<String>>>,
        }
        impl System for FakeSys {
            fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
                if program == "systemctl" {
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        bytes: vec![],
                        stdout: b"inactive\n".to_vec(),
                    });
                }
                if program == "/usr/bin/env" {
                    if args.iter().any(|a| a.contains("ap-stage-drop")) {
                        let rec = std::fs::read_to_string(&self.record_file).ok();
                        *self.record_at_drop.borrow_mut() = rec;
                        self.events.borrow_mut().push("drop".to_owned());
                        return Ok(Reply {
                            success: true,
                            exit: Some(0),
                            bytes: vec![],
                            stdout: vec![],
                        });
                    }
                    if args.iter().any(|a| a.contains("ap-stage-fetch")) {
                        return Ok(Reply {
                            success: false,
                            exit: Some(1),
                            bytes: vec![],
                            stdout: vec![],
                        });
                    }
                }
                Host.call(program, args, input, ms)
            }
            fn call_limit(
                &mut self,
                program: &str,
                args: &[String],
                input: &Value,
                ms: u64,
                limit: u64,
            ) -> Answer {
                if program == "/usr/bin/env" && args.iter().any(|a| a.contains("ap-stage-patch")) {
                    if let Ok(entries) = std::fs::read_dir(&self.owed_dir) {
                        let found = entries
                            .flatten()
                            .map(|e| e.path())
                            .find(|p| p.extension().is_some_and(|x| x == "json"))
                            .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()));
                        *self.nonce.borrow_mut() = found;
                    }
                    self.events.borrow_mut().push("fetch".to_owned());
                    if self.block_record_at_fetch {
                        let _ = std::fs::remove_file(&self.record_file);
                        let _ = std::fs::create_dir_all(&self.record_file);
                    }
                    let mut out = format!("patch {}\n", self.patch.len()).into_bytes();
                    out.extend_from_slice(&self.patch);
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        bytes: vec![],
                        stdout: out,
                    });
                }
                Host.call_limit(program, args, input, ms, limit)
            }
            fn launch(
                &mut self,
                _argv: &[String],
                _env: &[(String, String)],
                cwd: &str,
                files: [std::fs::File; 3],
            ) -> std::io::Result<std::process::Child> {
                let [stdin, stdout, stderr] = files;
                let line = r#"{"type":"result","subtype":"success","is_error":false,"result":"done","num_turns":1,"usage":{"input_tokens":1,"output_tokens":1}}"#;
                std::process::Command::new("sh")
                    .args(["-c", &format!("printf '%s\\n' '{line}'")])
                    .current_dir(cwd)
                    .stdin(stdin)
                    .stdout(stdout)
                    .stderr(stderr)
                    .spawn()
            }
            fn environment(&self) -> Vec<(String, String)> {
                let mut env = vec![(
                    "AP_EGRESS_LOG".to_owned(),
                    self.egress_log.to_string_lossy().into_owned(),
                )];
                if let Ok(path) = std::env::var("PATH") {
                    env.push(("PATH".to_owned(), path));
                }
                env.push(("HOME".to_owned(), self.home.to_string_lossy().into_owned()));
                env.push(("USER".to_owned(), "u".to_owned()));
                env.push(("LOGNAME".to_owned(), "u".to_owned()));
                env
            }
            fn home(&self) -> Option<PathBuf> {
                Some(self.home.clone())
            }
        }

        let git_in = |cwd: &Path, args: &[&str]| -> Vec<u8> {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {:?} failed", args);
            out.stdout
        };
        let make_repo = |dir: &Path| {
            let top = dir.join("cwd");
            std::fs::create_dir_all(&top).unwrap();
            std::fs::write(top.join("m.txt"), b"old\n").unwrap();
            git_in(&top, &["init", "-q"]);
            git_in(
                &top,
                &[
                    "remote",
                    "add",
                    "origin",
                    "https://github.com/example/repo.git",
                ],
            );
            git_in(&top, &["config", "user.email", "t@example.invalid"]);
            git_in(&top, &["config", "user.name", "Test"]);
            git_in(&top, &["add", "."]);
            git_in(&top, &["commit", "-q", "-m", "init"]);
            let head = String::from_utf8(git_in(&top, &["rev-parse", "HEAD"]))
                .unwrap()
                .trim()
                .to_owned();
            (top, head)
        };
        let base = std::env::temp_dir().join(format!(
            "ap-save-before-drop-{}",
            super::new_session_id(&crate::host::Host).unwrap()
        ));
        let (patch_top, _) = make_repo(&base.join("patch-src"));
        std::fs::write(patch_top.join("m.txt"), b"changed\n").unwrap();
        git_in(&patch_top, &["add", "-A"]);
        let patch = git_in(
            &patch_top,
            &[
                "diff",
                "--cached",
                "--binary",
                "--full-index",
                "--no-renames",
            ],
        );

        let run_case = |name: &str, block_record: bool| {
            let dir = base.join(name);
            let (top, head) = make_repo(&dir);
            let scratch = dir.join("scratch");
            std::fs::create_dir_all(&scratch).unwrap();
            let prompt = dir.join("prompt.md");
            std::fs::write(&prompt, b"do it\n").unwrap();
            let out = dir.join("x.md");
            let out_str = out.to_string_lossy().into_owned();
            let rec_file = PathBuf::from(record_path(&out_str));
            let owed_dir = dir.join("pc-patches");
            let stages = Stages {
                ssh: "u@pc".to_owned(),
                work: "/pc/work".to_owned(),
            };
            let placed = pc::Placed::test_placed(stages, "0123456789abcdef".to_owned(), Some(head));
            let q = Request {
                role: "implementer".to_owned(),
                accounts: vec![],
                model: "sonnet".to_owned(),
                effort: "low".to_owned(),
                cwd: top.to_string_lossy().into_owned(),
                prompt: prompt.to_string_lossy().into_owned(),
                prompt_sha256: "0".repeat(64),
                out: out_str.clone(),
                timeout: 30,
                expect_line: None,
                must_read: false,
                resume: None,
                moved: None,
                base_env: vec![],
                runtime: Runtime::Claude,
                spent: None,
                token_ceiling: None,
                token_before: 0,
                argument: String::new(),
                home: None,
                policy: None,
                key_accounts: vec![],
                batch_key_file: None,
                intent: None,
                store: None,
                limits: Limits {
                    scratch: scratch.to_string_lossy().into_owned(),
                    home: dir.to_string_lossy().into_owned(),
                    write: vec![],
                    over: vec![],
                    read_only: vec![],
                    show: false,
                    given: serde_json::Map::new(),
                },
                host: true,
                instruction_files: vec![],
                pc: None,
                pc_env: vec![],
                place_wait_seconds: 0,
                initial_head: None,
                front_end_note: None,
                front_end_writers: Vec::new(),
                front_end_list: None,
                front_end_trees: Vec::new(),
            };
            let tally = Tally::default();
            let launch = Launch {
                earlier: &[],
                lead: None,
                resume: None,
                ask: false,
                ready: None,
                proxy: None,
                hooks: None,
                tally: &tally,
                bound: Duration::from_secs(30),
                pc: Some(&placed),
                reason: None,
                agy_resume: None,
                reading: None,
                host_bound: None,
                host_wait_seconds: 0,
                pc_windows_available_mb: None,
                pc_windows_unknown: None,
            };
            let open_rw = |p: &Path| {
                std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(p)
                    .unwrap()
            };
            let files = (
                open_rw(&dir.join("x.md.stream.jsonl")),
                open_rw(&dir.join("x.md.err")),
            );
            let events = Rc::new(RefCell::new(Vec::new()));
            let nonce = Rc::new(RefCell::new(None));
            let record_at_drop = Rc::new(RefCell::new(None));
            let mut sys = FakeSys {
                egress_log: dir.join("egress.log"),
                owed_dir: owed_dir.clone(),
                home: dir.clone(),
                record_file: rec_file,
                block_record_at_fetch: block_record,
                patch: patch.clone(),
                events: Rc::clone(&events),
                nonce: Rc::clone(&nonce),
                record_at_drop: Rc::clone(&record_at_drop),
            };
            let mut renewed = Renewed::default();
            let (_, _, ok) = attempt(
                &mut sys,
                &q,
                "pc-u",
                &files,
                &launch,
                &Object::default(),
                &mut renewed,
            );
            let nonce = nonce.borrow().clone().expect("debt nonce captured");
            let debt = owed_dir.join(format!("{nonce}.json"));
            (
                ok,
                debt,
                events.borrow().clone(),
                record_at_drop.borrow().clone(),
            )
        };

        // (a) When the record can be saved, it already holds `patch` on disk before `PATCH_DROP`.
        let (ok_a, debt_a, ev_a, rec_at_drop_a) = run_case("a", false);
        assert!(ok_a);
        assert!(!debt_a.exists());
        assert!(
            ev_a.iter().any(|e| e == "drop"),
            "expected drop in {ev_a:?}"
        );
        let raw_a = rec_at_drop_a.expect("record must already be saved when PATCH_DROP runs");
        let v_a: Value = serde_json::from_str(&raw_a).expect("record JSON");
        assert!(
            !v_a["patch"].is_null(),
            "saved record must contain patch: {v_a}"
        );

        // (b) When the record cannot be saved, no `PATCH_DROP` is sent and the debt stays.
        let (ok_b, debt_b, ev_b, _) = run_case("b", true);
        assert!(!ok_b);
        assert!(
            debt_b.exists(),
            "debt must stay when record cannot be saved"
        );
        assert!(
            !ev_b.iter().any(|e| e == "drop"),
            "no PATCH_DROP may be sent when record cannot be saved: {ev_b:?}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    // spec: specs/ap/run.md#R88
    #[test]
    fn pc_r88_late_patch_unwritable_readable_record_settles_each_answer() {
        use super::{HOLD_SYNC_HOOK, PatchDisposition, RECORD_HOOK, late_patch, pc, record_path};
        use crate::check::Stages;
        use crate::host::{Answer, Host, Reply, System};
        use std::cell::RefCell;
        use std::path::{Path, PathBuf};
        use std::rc::Rc;

        struct HookGuard;
        impl Drop for HookGuard {
            fn drop(&mut self) {
                RECORD_HOOK.with(|h| {
                    *h.borrow_mut() = None;
                });
                HOLD_SYNC_HOOK.with(|h| {
                    *h.borrow_mut() = None;
                });
            }
        }
        struct FakeSys {
            egress_log: PathBuf,
            home: PathBuf,
            answer_bytes: Rc<RefCell<Vec<u8>>>,
            drops: Rc<RefCell<usize>>,
            fetches: Rc<RefCell<usize>>,
        }
        impl System for FakeSys {
            fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
                if program == "systemctl" {
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        bytes: vec![],
                        stdout: b"inactive\n".to_vec(),
                    });
                }
                if program == "/usr/bin/env" && args.iter().any(|a| a.contains("ap-stage-drop")) {
                    *self.drops.borrow_mut() += 1;
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        bytes: vec![],
                        stdout: vec![],
                    });
                }
                Host.call(program, args, input, ms)
            }
            fn call_limit(
                &mut self,
                program: &str,
                args: &[String],
                input: &Value,
                ms: u64,
                limit: u64,
            ) -> Answer {
                if program == "/usr/bin/env" && args.iter().any(|a| a.contains("ap-stage-patch")) {
                    *self.fetches.borrow_mut() += 1;
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        bytes: vec![],
                        stdout: self.answer_bytes.borrow().clone(),
                    });
                }
                Host.call_limit(program, args, input, ms, limit)
            }
            fn environment(&self) -> Vec<(String, String)> {
                let mut env = vec![(
                    "AP_EGRESS_LOG".to_owned(),
                    self.egress_log.to_string_lossy().into_owned(),
                )];
                if let Ok(path) = std::env::var("PATH") {
                    env.push(("PATH".to_owned(), path));
                }
                env.push(("HOME".to_owned(), self.home.to_string_lossy().into_owned()));
                env
            }
            fn home(&self) -> Option<PathBuf> {
                Some(self.home.clone())
            }
        }

        let base = std::env::temp_dir().join(format!(
            "ap-late-unwritable-{}",
            super::new_session_id(&Host).unwrap()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let _g = HookGuard;
        RECORD_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(|kind: &str, p: &Path| {
                if (kind == "sync_file" || kind == "open_fallback")
                    && p.to_string_lossy().contains(".run.json")
                {
                    Err(std::io::Error::other("injected record unwritable"))
                } else {
                    Ok(())
                }
            }));
        });

        let patch_bytes = b"diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n".to_vec();
        let make_record = |name: &str| {
            let dir = base.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let out = dir.join("x.md");
            let out_str = out.to_string_lossy().into_owned();
            let rec = record_path(&out_str);
            let body = serde_json::json!({
                "unit": "mine.scope",
                "patch": null,
                "state": "failed",
                "cwd": dir.to_string_lossy(),
                "instruction_files": [],
                "attempts": [{}]
            })
            .to_string();
            std::fs::write(&rec, &body).unwrap();
            let sys = FakeSys {
                egress_log: dir.join("egress.log"),
                home: dir.clone(),
                answer_bytes: Rc::new(RefCell::new(Vec::new())),
                drops: Rc::new(RefCell::new(0)),
                fetches: Rc::new(RefCell::new(0)),
            };
            (dir, out_str, rec, body, sys)
        };

        let cases: Vec<(&str, pc::Fetched, PatchDisposition, bool)> = vec![
            (
                "patch_held",
                pc::Fetched::Patch {
                    bytes: patch_bytes.clone(),
                    after_restart: false,
                },
                PatchDisposition {
                    drop_pc: true,
                    settle: true,
                },
                false,
            ),
            (
                "patch_unheld",
                pc::Fetched::Patch {
                    bytes: patch_bytes.clone(),
                    after_restart: false,
                },
                PatchDisposition {
                    drop_pc: false,
                    settle: false,
                },
                true,
            ),
            (
                "patch_empty",
                pc::Fetched::Patch {
                    bytes: vec![],
                    after_restart: false,
                },
                PatchDisposition {
                    drop_pc: true,
                    settle: true,
                },
                false,
            ),
            (
                "gone_no_stream",
                pc::Fetched::Gone,
                PatchDisposition {
                    drop_pc: false,
                    settle: true,
                },
                false,
            ),
            (
                "kept",
                pc::Fetched::Kept("/pc/work/kept/0123456789abcdef.n1".to_owned()),
                PatchDisposition {
                    drop_pc: false,
                    settle: true,
                },
                false,
            ),
            (
                "bad_refused",
                pc::Fetched::Bad("pc_patch_refused"),
                PatchDisposition {
                    drop_pc: false,
                    settle: true,
                },
                false,
            ),
            (
                "bad_too_large",
                pc::Fetched::Bad("pc_patch_too_large"),
                PatchDisposition {
                    drop_pc: false,
                    settle: true,
                },
                false,
            ),
        ];

        for (name, fetched, want, fail_hold) in cases {
            let (_dir, out_str, rec, body, mut sys) = make_record(name);
            HOLD_SYNC_HOOK.with(|h| {
                *h.borrow_mut() = fail_hold.then(|| {
                    Box::new(|kind: &str, _p: &Path| {
                        if kind == "sync_dir" {
                            Err(std::io::Error::other("injected hold sync failure"))
                        } else {
                            Ok(())
                        }
                    }) as Box<dyn FnMut(&str, &Path) -> std::io::Result<()>>
                });
            });
            let got = late_patch(&mut sys, &out_str, "mine.scope", "n1", fetched);
            assert_eq!(got, want, "case {name}");
            assert_eq!(
                std::fs::read_to_string(&rec).unwrap(),
                body,
                "record must remain readable and unchanged in case {name}"
            );
        }
        HOLD_SYNC_HOOK.with(|h| {
            *h.borrow_mut() = None;
        });

        // Two contacts one after the other via `collect_for`:
        // Contact 1 delivers a patch (held & synced) while the record is readable and unwritable ->
        // drops on PC and settles debt on Contact 1.
        let (dir1, out1, rec1, body1, mut sys1) = make_record("two_contacts_held");
        let owed_dir1 = dir1.join("pc-patches");
        std::fs::create_dir_all(&owed_dir1).unwrap();
        let stages = Stages {
            ssh: "u@pc".to_owned(),
            work: "/pc/work".to_owned(),
        };
        let key = "0123456789abcdef";
        let debt1 = owed_dir1.join("n1.json");
        std::fs::write(
            &debt1,
            serde_json::json!({
                "out": out1,
                "unit": "mine.scope",
                "nonce": "n1",
                "key": key,
                "ssh": stages.ssh,
                "work": stages.work
            })
            .to_string(),
        )
        .unwrap();
        {
            let mut reply = format!("patch {}\n", patch_bytes.len()).into_bytes();
            reply.extend_from_slice(&patch_bytes);
            *sys1.answer_bytes.borrow_mut() = reply;
        }
        let c1 = pc::collect_for(&mut sys1, &stages, key);
        assert!(!c1.owed, "held patch must settle debt on first contact");
        assert!(
            !debt1.exists(),
            "debt file must be removed on first contact"
        );
        assert_eq!(*sys1.drops.borrow(), 1, "PC copy must be dropped");
        assert_eq!(std::fs::read_to_string(&rec1).unwrap(), body1);
        assert!(Path::new(&format!("{out1}.patch")).exists());

        // Contact 1 unheld (hold sync fails) -> debt stays; Contact 2 answers Gone (after PC
        // sweep) while the record is still readable and unwritable -> debt ends on Contact 2.
        let (dir2, out2, rec2, body2, mut sys2) = make_record("two_contacts_unheld_then_gone");
        let owed_dir2 = dir2.join("pc-patches");
        std::fs::create_dir_all(&owed_dir2).unwrap();
        let debt2 = owed_dir2.join("n2.json");
        std::fs::write(
            &debt2,
            serde_json::json!({
                "out": out2,
                "unit": "mine.scope",
                "nonce": "n2",
                "key": key,
                "ssh": stages.ssh,
                "work": stages.work
            })
            .to_string(),
        )
        .unwrap();
        HOLD_SYNC_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(|kind: &str, _p: &Path| {
                if kind == "sync_dir" {
                    Err(std::io::Error::other("injected hold sync failure"))
                } else {
                    Ok(())
                }
            }));
        });
        {
            let mut reply = format!("patch {}\n", patch_bytes.len()).into_bytes();
            reply.extend_from_slice(&patch_bytes);
            *sys2.answer_bytes.borrow_mut() = reply;
        }
        let c2a = pc::collect_for(&mut sys2, &stages, key);
        assert!(c2a.owed, "unheld patch must keep debt");
        assert!(debt2.exists(), "debt file must stay when nothing held");
        assert_eq!(*sys2.drops.borrow(), 0, "no drop when nothing held");
        HOLD_SYNC_HOOK.with(|h| {
            *h.borrow_mut() = None;
        });
        *sys2.answer_bytes.borrow_mut() = b"none\n".to_vec();
        let c2b = pc::collect_for(&mut sys2, &stages, key);
        assert!(
            !c2b.owed,
            "Gone on second contact must end debt (detail={:?}, debt_exists={}, drops={}, fetches={}, rec_exists={}, answer={:?})",
            c2b.detail,
            debt2.exists(),
            *sys2.drops.borrow(),
            *sys2.fetches.borrow(),
            Path::new(&rec2).exists(),
            String::from_utf8_lossy(&sys2.answer_bytes.borrow())
        );
        assert!(!debt2.exists(), "debt file must be removed on Gone");
        assert_eq!(std::fs::read_to_string(&rec2).unwrap(), body2);

        // stderr wording for held patch and PC kept path when the record could not be written.
        assert_eq!(
            super::late_saved_line(
                "/tmp/x.md",
                "pc_patch_late",
                None,
                Some("/tmp/x.md.patch"),
                false,
            ),
            "ap run: /tmp/x.md.run.json: patch_reason pc_patch_late; the patch is kept as /tmp/x.md.patch (the record could not be written)"
        );
        assert_eq!(
            super::late_saved_line(
                "/tmp/x.md",
                "pc_patch_kept_on_pc",
                Some("/pc/work/kept/k.n1"),
                None,
                false,
            ),
            "ap run: /tmp/x.md.run.json: patch_reason pc_patch_kept_on_pc (/pc/work/kept/k.n1) (the record could not be written)"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    // spec: specs/ap/run.md#R88
    #[test]
    fn pc_r88_persist_requires_dir_sync() {
        use super::{RECORD_HOOK, persist, record_path, write_with};
        use std::cell::RefCell;
        use std::path::Path;
        use std::rc::Rc;

        struct HookGuard;
        impl Drop for HookGuard {
            fn drop(&mut self) {
                RECORD_HOOK.with(|h| {
                    *h.borrow_mut() = None;
                });
            }
        }
        let base = std::env::temp_dir().join(format!(
            "ap-record-sync-{}",
            super::new_session_id(&crate::host::Host).unwrap()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let out = base.join("x.md");
        let out_str = out.to_string_lossy().into_owned();
        let rec = record_path(&out_str);
        let dir_syncs = Rc::new(RefCell::new(0usize));
        let count = Rc::clone(&dir_syncs);
        let _g = HookGuard;

        // Directory sync failure in both write_with and persist fallback does not count as saved.
        RECORD_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |kind: &str, _p: &Path| {
                if kind == "sync_dir" {
                    *count.borrow_mut() += 1;
                    Err(std::io::Error::other("injected dir sync failure"))
                } else {
                    Ok(())
                }
            }));
        });
        assert!(write_with(&rec, b"{}\n", Some(0o600), false).is_err());
        assert!(!persist(&out_str, &serde_json::json!({"ok": true})));
        assert_eq!(*dir_syncs.borrow(), 3);

        // When sync succeeds, write_with and persist both sync the parent directory.
        let ok_count = Rc::new(RefCell::new(0usize));
        let ok_c = Rc::clone(&ok_count);
        RECORD_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |kind: &str, _p: &Path| {
                if kind == "sync_dir" {
                    *ok_c.borrow_mut() += 1;
                }
                Ok(())
            }));
        });
        assert!(persist(&out_str, &serde_json::json!({"ok": true})));
        assert_eq!(*ok_count.borrow(), 1);

        let _ = std::fs::remove_dir_all(&base);
    }

    // spec: specs/ap/run.md#R88
    #[test]
    fn pc_r88_attempt_unwritable_record_settles_when_held() {
        use super::{
            APPLY_SYNC_HOOK, Launch, Limits, Object, RECORD_HOOK, Renewed, Request, Runtime, Tally,
            attempt, pc, record_path,
        };
        use crate::check::Stages;
        use crate::host::{Answer, Host, Reply, System};
        use std::cell::RefCell;
        use std::path::{Path, PathBuf};
        use std::rc::Rc;
        use std::time::Duration;

        struct HookGuard;
        impl Drop for HookGuard {
            fn drop(&mut self) {
                APPLY_SYNC_HOOK.with(|h| {
                    *h.borrow_mut() = None;
                });
                RECORD_HOOK.with(|h| {
                    *h.borrow_mut() = None;
                });
            }
        }
        struct FakeSys {
            egress_log: PathBuf,
            owed_dir: PathBuf,
            home: PathBuf,
            patch: Vec<u8>,
            drops: Rc<RefCell<usize>>,
            nonce: Rc<RefCell<Option<String>>>,
        }
        impl System for FakeSys {
            fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
                if program == "systemctl" {
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        bytes: vec![],
                        stdout: b"inactive\n".to_vec(),
                    });
                }
                if program == "/usr/bin/env" {
                    if args.iter().any(|a| a.contains("ap-stage-drop")) {
                        *self.drops.borrow_mut() += 1;
                        return Ok(Reply {
                            success: true,
                            exit: Some(0),
                            bytes: vec![],
                            stdout: vec![],
                        });
                    }
                    if args.iter().any(|a| a.contains("ap-stage-fetch")) {
                        return Ok(Reply {
                            success: false,
                            exit: Some(1),
                            bytes: vec![],
                            stdout: vec![],
                        });
                    }
                }
                Host.call(program, args, input, ms)
            }
            fn call_limit(
                &mut self,
                program: &str,
                args: &[String],
                input: &Value,
                ms: u64,
                limit: u64,
            ) -> Answer {
                if program == "/usr/bin/env" && args.iter().any(|a| a.contains("ap-stage-patch")) {
                    if let Ok(entries) = std::fs::read_dir(&self.owed_dir) {
                        let found = entries
                            .flatten()
                            .map(|e| e.path())
                            .find(|p| p.extension().is_some_and(|x| x == "json"))
                            .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()));
                        *self.nonce.borrow_mut() = found;
                    }
                    RECORD_HOOK.with(|h| {
                        *h.borrow_mut() = Some(Box::new(|kind: &str, p: &Path| {
                            if (kind == "sync_file" || kind == "open_fallback")
                                && p.to_string_lossy().contains(".run.json")
                            {
                                Err(std::io::Error::other("injected record unwritable"))
                            } else {
                                Ok(())
                            }
                        }));
                    });
                    let mut out = format!("patch {}\n", self.patch.len()).into_bytes();
                    out.extend_from_slice(&self.patch);
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        bytes: vec![],
                        stdout: out,
                    });
                }
                Host.call_limit(program, args, input, ms, limit)
            }
            fn launch(
                &mut self,
                _argv: &[String],
                _env: &[(String, String)],
                cwd: &str,
                files: [std::fs::File; 3],
            ) -> std::io::Result<std::process::Child> {
                let [stdin, stdout, stderr] = files;
                let line = r#"{"type":"result","subtype":"success","is_error":false,"result":"done","num_turns":1,"usage":{"input_tokens":1,"output_tokens":1}}"#;
                std::process::Command::new("sh")
                    .args(["-c", &format!("printf '%s\\n' '{line}'")])
                    .current_dir(cwd)
                    .stdin(stdin)
                    .stdout(stdout)
                    .stderr(stderr)
                    .spawn()
            }
            fn environment(&self) -> Vec<(String, String)> {
                let mut env = vec![(
                    "AP_EGRESS_LOG".to_owned(),
                    self.egress_log.to_string_lossy().into_owned(),
                )];
                if let Ok(path) = std::env::var("PATH") {
                    env.push(("PATH".to_owned(), path));
                }
                env.push(("HOME".to_owned(), self.home.to_string_lossy().into_owned()));
                env.push(("USER".to_owned(), "u".to_owned()));
                env.push(("LOGNAME".to_owned(), "u".to_owned()));
                env
            }
            fn home(&self) -> Option<PathBuf> {
                Some(self.home.clone())
            }
        }
        let git_in = |cwd: &Path, args: &[&str]| -> Vec<u8> {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {:?} failed", args);
            out.stdout
        };
        let make_repo = |dir: &Path| {
            let top = dir.join("cwd");
            std::fs::create_dir_all(&top).unwrap();
            std::fs::write(top.join("m.txt"), b"old\n").unwrap();
            git_in(&top, &["init", "-q"]);
            git_in(
                &top,
                &[
                    "remote",
                    "add",
                    "origin",
                    "https://github.com/example/repo.git",
                ],
            );
            git_in(&top, &["config", "user.email", "t@example.invalid"]);
            git_in(&top, &["config", "user.name", "Test"]);
            git_in(&top, &["add", "."]);
            git_in(&top, &["commit", "-q", "-m", "init"]);
            let head = String::from_utf8(git_in(&top, &["rev-parse", "HEAD"]))
                .unwrap()
                .trim()
                .to_owned();
            (top, head)
        };
        let base = std::env::temp_dir().join(format!(
            "ap-attempt-held-{}",
            super::new_session_id(&Host).unwrap()
        ));
        let (patch_top, _) = make_repo(&base.join("patch-src"));
        std::fs::write(patch_top.join("m.txt"), b"changed\n").unwrap();
        git_in(&patch_top, &["add", "-A"]);
        let patch = git_in(
            &patch_top,
            &[
                "diff",
                "--cached",
                "--binary",
                "--full-index",
                "--no-renames",
            ],
        );
        let dir = base.join("held");
        let (top, head) = make_repo(&dir);
        let scratch = dir.join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let prompt = dir.join("prompt.md");
        std::fs::write(&prompt, b"do it\n").unwrap();
        let out = dir.join("x.md");
        let out_str = out.to_string_lossy().into_owned();
        let rec_file = record_path(&out_str);
        std::fs::write(&rec_file, b"{}\n").unwrap();
        let owed_dir = dir.join("pc-patches");
        let placed = pc::Placed::test_placed(
            Stages {
                ssh: "u@pc".to_owned(),
                work: "/pc/work".to_owned(),
            },
            "0123456789abcdef".to_owned(),
            Some(head),
        );
        let q = Request {
            role: "implementer".to_owned(),
            accounts: vec![],
            model: "sonnet".to_owned(),
            effort: "low".to_owned(),
            cwd: top.to_string_lossy().into_owned(),
            prompt: prompt.to_string_lossy().into_owned(),
            prompt_sha256: "0".repeat(64),
            out: out_str.clone(),
            timeout: 30,
            expect_line: None,
            must_read: false,
            resume: None,
            moved: None,
            base_env: vec![],
            runtime: Runtime::Claude,
            spent: None,
            token_ceiling: None,
            token_before: 0,
            argument: String::new(),
            home: None,
            policy: None,
            key_accounts: vec![],
            batch_key_file: None,
            intent: None,
            store: None,
            limits: Limits {
                scratch: scratch.to_string_lossy().into_owned(),
                home: dir.to_string_lossy().into_owned(),
                write: vec![],
                over: vec![],
                read_only: vec![],
                show: false,
                given: serde_json::Map::new(),
            },
            host: true,
            instruction_files: vec![],
            pc: None,
            pc_env: vec![],
            place_wait_seconds: 0,
            initial_head: None,
            front_end_note: None,
            front_end_writers: Vec::new(),
            front_end_list: None,
            front_end_trees: Vec::new(),
        };
        let tally = Tally::default();
        let launch = Launch {
            earlier: &[],
            lead: None,
            resume: None,
            ask: false,
            ready: None,
            proxy: None,
            hooks: None,
            tally: &tally,
            bound: Duration::from_secs(30),
            pc: Some(&placed),
            reason: None,
            agy_resume: None,
            reading: None,
            host_bound: None,
            host_wait_seconds: 0,
            pc_windows_available_mb: None,
            pc_windows_unknown: None,
        };
        let open_rw = |p: &Path| {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(p)
                .unwrap()
        };
        let files = (
            open_rw(&dir.join("x.md.stream.jsonl")),
            open_rw(&dir.join("x.md.err")),
        );
        let drops = Rc::new(RefCell::new(0usize));
        let nonce = Rc::new(RefCell::new(None));
        let mut sys = FakeSys {
            egress_log: dir.join("egress.log"),
            owed_dir: owed_dir.clone(),
            home: dir.clone(),
            patch,
            drops: Rc::clone(&drops),
            nonce: Rc::clone(&nonce),
        };
        let _g = HookGuard;
        APPLY_SYNC_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(|kind: &str, _p: &Path| {
                if kind == "apply_sync_dir" {
                    Err(std::io::Error::other("injected apply sync failure"))
                } else {
                    Ok(())
                }
            }));
        });
        let mut renewed = Renewed::default();
        let (rec_out, _, ok) = attempt(
            &mut sys,
            &q,
            "pc-u",
            &files,
            &launch,
            &Object::default(),
            &mut renewed,
        );
        let nonce = nonce.borrow().clone().expect("debt nonce captured");
        let debt = owed_dir.join(format!("{nonce}.json"));
        let held = dir.join(format!("x.md.{nonce}.patch"));
        assert!(!ok, "unsaved record must still report !ok");
        assert!(
            held.exists(),
            "held patch file must exist and be synced (held={held:?}, state={}, patch={}, patch_reason={}, patch_detail={})",
            rec_out["state"],
            rec_out["patch"],
            rec_out["patch_reason"],
            rec_out["patch_detail"]
        );
        assert_eq!(rec_out["state"], "ok");
        assert_eq!(rec_out["patch"]["files"], 1);
        assert!(rec_out["patch"]["applied"].is_null());
        assert!(rec_out["patch_reason"].is_null());
        assert!(
            rec_out["patch_detail"]
                .as_str()
                .is_some_and(|d| d.contains("patch held at")),
            "patch_detail must name held file: {}",
            rec_out["patch_detail"]
        );
        assert!(
            !debt.exists(),
            "debt must settle once bytes are held and synced"
        );
        assert_eq!(
            *drops.borrow(),
            1,
            "PATCH_DROP must run once bytes are held and synced"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    // spec: specs/ap/run.md#R93
    #[test]
    fn r93_every_not_launched_path_has_a_unique_cause_code() {
        use super::{NotLaunched, pc};
        let mut all = vec![
            NotLaunched::SessionId,
            NotLaunched::PromptIo,
            NotLaunched::StreamFile,
            NotLaunched::ErrFile,
            NotLaunched::RecordWrite,
            NotLaunched::AgyHomeCreate,
            NotLaunched::Scratch,
            NotLaunched::Door,
            NotLaunched::Egress,
            NotLaunched::ApiKeyRefused,
            NotLaunched::ClaudeHome,
            NotLaunched::ClaudeHomeUnsafe,
            NotLaunched::ClaudeSignInUnfit,
            NotLaunched::ClaudeSignInWrite,
            NotLaunched::AgyHomePrepare,
            NotLaunched::AgyTokenUnreadable,
            NotLaunched::AgyTokenInvalid,
            NotLaunched::AgyTokenWrite,
            NotLaunched::CodexHome,
            NotLaunched::CodexAuthMount,
            NotLaunched::CodexConfigRead,
            NotLaunched::CodexConfigWrite,
            NotLaunched::CodexAuthUnreadable,
            NotLaunched::CodexAuthInvalid,
            NotLaunched::CodexAuthWrite,
            NotLaunched::ClaudeHomeMissing,
            NotLaunched::Spawn,
        ];
        for err in pc::StageErr::ALL {
            all.push(NotLaunched::Stage(*err));
        }
        // Exhaustive match so adding a variant to NotLaunched or StageErr forces updating this test.
        for which in &all {
            match which {
                NotLaunched::SessionId
                | NotLaunched::PromptIo
                | NotLaunched::StreamFile
                | NotLaunched::ErrFile
                | NotLaunched::RecordWrite
                | NotLaunched::AgyHomeCreate
                | NotLaunched::Scratch
                | NotLaunched::Door
                | NotLaunched::Egress
                | NotLaunched::ApiKeyRefused
                | NotLaunched::ClaudeHome
                | NotLaunched::ClaudeHomeUnsafe
                | NotLaunched::ClaudeSignInUnfit
                | NotLaunched::ClaudeSignInWrite
                | NotLaunched::AgyHomePrepare
                | NotLaunched::AgyTokenUnreadable
                | NotLaunched::AgyTokenInvalid
                | NotLaunched::AgyTokenWrite
                | NotLaunched::CodexHome
                | NotLaunched::CodexAuthMount
                | NotLaunched::CodexConfigRead
                | NotLaunched::CodexConfigWrite
                | NotLaunched::CodexAuthUnreadable
                | NotLaunched::CodexAuthInvalid
                | NotLaunched::CodexAuthWrite
                | NotLaunched::ClaudeHomeMissing
                | NotLaunched::Spawn => {}
                NotLaunched::Stage(err) => match err {
                    pc::StageErr::Nonce
                    | pc::StageErr::Dir
                    | pc::StageErr::OriginNotGithub
                    | pc::StageErr::NotAWorktree
                    | pc::StageErr::Worktree
                    | pc::StageErr::PayloadStage
                    | pc::StageErr::PayloadBundle
                    | pc::StageErr::PayloadGit
                    | pc::StageErr::PayloadTar
                    | pc::StageErr::Payload
                    | pc::StageErr::ExtraDir
                    | pc::StageErr::ReadOnlyCopy
                    | pc::StageErr::ExtraTar
                    | pc::StageErr::Frame
                    | pc::StageErr::Prompt
                    | pc::StageErr::InputClone => {}
                },
            }
        }
        let mut seen = std::collections::HashSet::new();
        for which in all {
            let code = which.cause();
            let word = code.word();
            let at = code.level().word();
            assert!(
                !word.is_empty()
                    && word
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
                "bad cause word: {word}"
            );
            assert!(
                matches!(
                    at,
                    "admission" | "place" | "stage" | "launch" | "model" | "patch"
                ),
                "bad level: {at}"
            );
            assert!(
                seen.insert(code),
                "duplicate CauseCode {word} for {which:?}"
            );
        }
        assert_eq!(seen.len(), 27 + pc::StageErr::ALL.len());
    }

    #[test]
    fn lineage_branch_name_rules() {
        for ok in [
            "main",
            "lifecycle/run-lineage",
            "a/b-c_d.1",
            "release/v2.0",
            "x",
        ] {
            assert!(valid_branch_name(ok), "expected valid: {ok:?}");
        }
        for bad in [
            "",
            "@",
            "HEAD",
            "-foo",
            "/a",
            "a/",
            "a//b",
            "a..b",
            "a@{b}",
            "a b",
            "a\nb",
            "a\rb",
            "a\tb",
            "a~b",
            "a^b",
            "a:b",
            "a?b",
            "a*b",
            "a[b",
            "a\\b",
            ".hidden",
            "a/.b",
            "end.",
            "a.lock",
            "a/b.lock/c",
            "café",
            "a\x7fb",
        ] {
            assert!(!valid_branch_name(bad), "expected invalid: {bad:?}");
        }
    }
    #[test]
    fn parse_proc_stat_handles_comm_with_spaces_and_parens() {
        let mut fields = vec!["0"; 25];
        fields[0] = "S"; // field 3
        fields[19] = "987654"; // field 22
        let line = format!("1234 (ap run (test) 1) {}\n", fields.join(" "));
        assert_eq!(super::parse_proc_stat_start_ticks(&line), Some(987_654));
        assert_eq!(super::parse_proc_stat_start_ticks("1234 (no close"), None);
        assert_eq!(super::parse_proc_stat_start_ticks("1234 (x) S 1 2"), None);
        assert_eq!(
            super::parse_proc_stat_start_ticks(&format!(
                "1234 (x) {}",
                (0..20)
                    .map(|i| if i == 19 { "notnum" } else { "0" })
                    .collect::<Vec<_>>()
                    .join(" ")
            )),
            None
        );
    }
    #[test]
    fn write_with_checked_skips_when_file_changes_before_rename() {
        use super::{CloseFileErr, FileStamp, RECORD_HOOK, write_with_checked};
        let dir = std::env::temp_dir().join(format!(
            "ap-dead-stat-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("rec.run.json");
        let original = b"{\"state\":\"running\"}\n";
        std::fs::write(&target, original).unwrap();
        let expected = FileStamp::from_meta(&std::fs::symlink_metadata(&target).unwrap());
        let target_s = target.to_str().unwrap().to_owned();
        let target_hook = target.clone();
        RECORD_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |kind, _| {
                if kind == "sync_file" {
                    // Replace inode and content right before rename.
                    let alt = target_hook.with_file_name("alt");
                    std::fs::write(&alt, b"{\"state\":\"ok\"}\n").unwrap();
                    std::fs::rename(&alt, &target_hook).unwrap();
                }
                Ok(())
            }));
        });
        let res = write_with_checked(
            &target_s,
            b"{\"state\":\"killed\"}\n",
            Some(0o600),
            true,
            Some(expected),
        );
        RECORD_HOOK.with(|h| {
            *h.borrow_mut() = None;
        });
        assert_eq!(res, Err(CloseFileErr::Skipped));
        assert_eq!(std::fs::read(&target).unwrap(), b"{\"state\":\"ok\"}\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
