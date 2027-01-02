use crate::{
    AgentId, AgentName, EventCursor, ModelSettings, OperationId, RunId, Timestamp, WorkspaceId,
    state::{AgentState, RunState},
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub daemon_version: String,
    #[serde(default)]
    pub revision: String,
    #[serde(default)]
    pub revision_time: u64,
    #[serde(default)]
    pub unfinished: u32,
    pub pid: u32,
    pub schema_version: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceView {
    pub id: WorkspaceId,
    pub root: PathBuf,
    pub model: ModelSettings,
    pub is_default: bool,
    #[serde(default)]
    pub price: crate::Price,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
}

pub fn named_test(line: &str) -> Option<(&str, &str)> {
    let (name, rest) = line.split_once(':')?;
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_');
    let fits = !name.is_empty() && name.len() <= 30 && name.chars().all(plain);
    (fits && (rest.is_empty() || rest.starts_with(' '))).then(|| (name, rest.trim()))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentView {
    pub id: AgentId,
    pub name: AgentName,
    pub purpose: String,
    pub status: AgentState,
    pub avatar: Avatar,
    #[serde(default)]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<OwnModel>,
    pub edits: Permission,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bypassed: bool,
    #[serde(default)]
    pub price: crate::Price,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnModel {
    pub settings: crate::ModelSettings,
    pub takes_outside_work: bool,
}

/// How an agent is drawn. Cosmetic only: it never reaches a prompt or a permission.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Avatar {
    pub creature: u8,
    pub colour: u8,
    pub face: u8,
}

impl Avatar {
    pub const CREATURES: u8 = 17;
    pub const COLOURS: u8 = 6;
    pub const FACES: u8 = 3;
    /// The colour only `main` wears: it looks like Ren, the lime cat.
    pub const REN: u8 = u8::MAX;
    pub const MAIN: Self = Self {
        creature: 0,
        colour: Self::REN,
        face: 0,
    };

    pub fn pick(random: u64) -> Self {
        let [a, b, c, ..] = random.to_le_bytes();
        Self {
            creature: a % Self::CREATURES,
            colour: b % Self::COLOURS,
            face: c % Self::FACES,
        }
    }

    pub const fn valid(self) -> bool {
        self.creature < Self::CREATURES && self.colour < Self::COLOURS && self.face < Self::FACES
    }

    // Parts are stored as chosen, so adding creatures changes nobody.
    pub fn bits(self) -> u32 {
        u32::from_le_bytes([self.creature, self.colour, self.face, 0])
    }

    pub fn from_bits(bits: u32) -> Self {
        let [creature, colour, face, _] = bits.to_le_bytes();
        Self {
            creature,
            colour,
            face,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunView {
    pub id: RunId,
    pub agent: AgentName,
    /// Truncated in lists.
    pub input: String,
    pub status: RunState,
    /// Present only once accepted; omitted in lists.
    pub result: Option<String>,
    pub error: Option<String>,
    pub created_at: Timestamp,
    /// The run that delegated this one.
    pub parent: Option<RunId>,
    /// Why an unfinished run is not progressing.
    pub waiting: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub repaired: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outdated: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unmet: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unshown: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<Box<CheckView>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<crate::Holding>,
    #[serde(default)]
    pub changed: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(default)]
    pub undone: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ran: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub web: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<DraftState>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftState {
    Open,
    Applied,
    Undone,
    Discarded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChange {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftFile {
    pub path: String,
    pub change: FileChange,
    pub added: u32,
    pub removed: u32,
    pub diff: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub merged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftView {
    pub state: DraftState,
    pub task: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub continued: bool,
    pub files: Vec<DraftFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<Box<CheckView>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default)]
    pub receipt: Box<crate::Receipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ending: Option<Ending>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckResult {
    Passed,
    Failing,
    NotChecked,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckView {
    pub command: String,
    pub result: CheckResult,
    pub said: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tests_changed: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub untested: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cases: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub old_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ending {
    Passed,
    Done,
    NotWorking,
    NotChecked,
    Stuck,
    NothingChanged,
}

impl Ending {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Passed => "tests pass",
            Self::Done => "done",
            Self::NotWorking => "didn't work",
            Self::NotChecked => "not checked",
            Self::Stuck => "not finished",
            Self::NothingChanged => "no files changed",
        }
    }
}

impl RunView {
    pub fn continuable(&self) -> bool {
        match self.status {
            RunState::Failed | RunState::Cancelled => true,
            RunState::Completed => !self.missing.is_empty(),
            RunState::Queued | RunState::Running | RunState::Waiting => false,
        }
    }

    pub fn ran_line(&self) -> String {
        let mut line = match self.ran.as_slice() {
            [] => "Ran nothing".to_owned(),
            ran => {
                let named = if ran.len() > 4 { 3 } else { ran.len() };
                let shown: Vec<_> = ran
                    .iter()
                    .take(named)
                    .map(|command| brief(command))
                    .collect();
                let mut said = format!("Ran: {}", shown.join(", "));
                let more = &ran[named..];
                if !more.is_empty() {
                    said.push_str(&format!(" and {} more", more.len()));
                    let dropped = " (not all files kept)";
                    if more.iter().any(|command| command.ends_with(dropped)) {
                        said.push_str(dropped);
                    }
                }
                said
            }
        };
        for sent in &self.web {
            line.push_str(" · ");
            line.push_str(sent);
        }
        line
    }

    pub fn verdict(&self) -> Option<String> {
        let said = self.check.as_ref().map(|check| check.said.as_str());
        Some(match self.ending()? {
            Ending::Passed => match self.check.as_deref().map(|check| &check.untested) {
                Some(untested) if !untested.is_empty() => format!(
                    "Tests pass, {} {} not tested: {}",
                    untested.len(),
                    if untested.len() == 1 { "part" } else { "parts" },
                    untested.join("; ")
                ),
                _ => format!("Tests pass: {}", said.unwrap_or_default()),
            },
            Ending::Done => format!("Done: {}", said.unwrap_or_default()),
            Ending::NotWorking => format!("Didn't work: {}", said.unwrap_or_default()),
            Ending::NotChecked if self.unshown => {
                "Not checked: not all of what you asked was shown done".to_owned()
            }
            Ending::NotChecked => {
                format!("Not checked: {}", said.unwrap_or("no test was run on it"))
            }
            Ending::Stuck => format!("Not finished: {}", self.lacking()),
            Ending::NothingChanged => return None,
        })
    }

    fn lacking(&self) -> String {
        if !self.missing.is_empty() {
            format!("missing {}", self.missing.join("; "))
        } else if self.cut {
            "the answer was cut short".to_owned()
        } else if self.unmet {
            "some parts are not done".to_owned()
        } else {
            self.error
                .clone()
                .unwrap_or_else(|| "it stopped before it was done".to_owned())
        }
    }

    pub const fn ending(&self) -> Option<Ending> {
        let (checked, old_only) = match &self.check {
            Some(check) => (Some(check.result), check.old_only),
            None => (None, false),
        };
        Some(match (self.status, checked) {
            (RunState::Failed, _) => Ending::Stuck,
            (RunState::Completed, Some(CheckResult::Failing)) if !old_only => Ending::NotWorking,
            (RunState::Completed, _) if self.unmet || self.cut => Ending::Stuck,
            (RunState::Completed, _) if self.unshown => Ending::NotChecked,
            (RunState::Completed, Some(CheckResult::Failing)) => Ending::Done,
            (RunState::Completed, Some(CheckResult::Passed)) => Ending::Passed,
            (RunState::Completed, Some(CheckResult::NotChecked)) => Ending::NotChecked,
            (RunState::Completed, None) if self.changed > 0 => Ending::NotChecked,
            (RunState::Completed, None) => Ending::NothingChanged,
            (RunState::Queued | RunState::Running | RunState::Waiting | RunState::Cancelled, _) => {
                return None;
            }
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

impl Role {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::System, Self::User, Self::Assistant, Self::Tool]
            .into_iter()
            .find(|role| role.as_str() == text)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageView {
    pub run: RunId,
    pub run_status: RunState,
    pub role: Role,
    pub content: String,
    /// Names and arguments of tools this assistant turn requested.
    pub tools: Vec<String>,
    /// Which of `tools` were refused or failed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<FailedCall>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unfinished: Vec<usize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
    pub report: Option<ReportView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedCall {
    pub at: usize,
    pub why: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportView {
    pub helper: AgentName,
    pub run: RunId,
    pub outdated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Started,
    Succeeded,
    Failed,
}

/// Live progress of a run. Draft text is provisional until `Finished`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Update {
    Draft {
        text: String,
    },
    /// Why the run has not started, or `None` once it has.
    Waiting {
        reason: Option<String>,
    },
    DraftDiscarded {
        reason: String,
    },
    Tool {
        call: String,
        status: ToolStatus,
    },
    /// The run cannot continue until the user answers.
    Blocked {
        reason: String,
    },
    Finished {
        run: Box<RunView>,
    },
}

macro_rules! words {
    ($(#[$doc:meta])* $name:ident { $($variant:ident => $text:literal),+ }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }

            pub fn parse(text: &str) -> Option<Self> {
                [$(Self::$variant),+].into_iter().find(|v| v.as_str() == text)
            }
        }
    };
}

words!(
    /// Whether an agent may use a tool.
    Permission { Allow => "allow", Ask => "ask", Deny => "deny" }
);
words!(ApprovalKind { Permission => "permission", Outcome => "outcome" });
words!(
    /// The user's answer. `Happened` and `DidNotHappen` answer an unknown outcome.
    Decision {
        AllowOnce => "allow_once",
        AllowTask => "allow_task",
        AllowAlways => "allow_always",
        Deny => "deny",
        Happened => "happened",
        DidNotHappen => "did_not_happen"
    }
);
words!(ActivityKind {
    Completed => "completed",
    Failed => "failed",
    Recovered => "recovered",
    Repaired => "repaired",
    Waiting => "waiting"
});

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionView {
    pub tool: String,
    pub permission: Permission,
}

/// One open question, naming exactly what would happen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalView {
    pub operation: OperationId,
    pub run: RunId,
    pub agent: AgentName,
    pub tool: String,
    pub arguments: String,
    pub kind: ApprovalKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit: Option<EditView>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exposed: bool,
}

impl ApprovalView {
    pub fn once_only(&self) -> bool {
        self.exposed || matches!(self.tool.as_str(), "web_search" | "install_packages")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditView {
    pub path: String,
    pub added: u32,
    pub removed: u32,
    pub creates: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<String>,
    #[serde(default)]
    pub undone: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffView {
    pub edit: EditView,
    pub first: u32,
    pub diff: String,
}

fn brief(command: &str) -> String {
    let (said, ended) = [" (failed)", " (stopped)", " (not all files kept)"]
        .into_iter()
        .find_map(|end| command.strip_suffix(end).map(|said| (said, end)))
        .unwrap_or((command, ""));
    let first = said.lines().next().unwrap_or_default();
    let shown: String = first.chars().take(60).collect();
    let cut = if shown.len() < said.trim_end().len() {
        "\u{2026}"
    } else {
        ""
    };
    format!("{shown}{cut}{ended}")
}

pub const LOOK_AGAIN: &str = "you changed it after you looked; look again";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoView {
    pub undone: Vec<String>,
    pub left: Vec<LeftView>,
    pub mixed: Vec<MixedView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MixedView {
    pub path: String,
    pub diff: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftView {
    pub path: String,
    pub why: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoppedView {
    pub run: RunId,
    pub agent: AgentName,
    pub goal: String,
    pub stop: crate::ObjectiveStop,
    #[serde(default)]
    pub episode: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityItem {
    pub kind: ActivityKind,
    pub run: RunView,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokenView {
    pub run: RunId,
    pub agent: AgentName,
    pub input: String,
    pub broken: u32,
    pub total: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityView {
    /// Pass back to hear only what is newer.
    pub cursor: EventCursor,
    pub approvals: Vec<ApprovalView>,
    #[serde(default)]
    pub stopped: Vec<StoppedView>,
    #[serde(default)]
    pub broken: Vec<BrokenView>,
    pub items: Vec<ActivityItem>,
    #[serde(default)]
    pub proposals: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviews: Vec<RunView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interrupted: Vec<RunView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunStep {
    pub label: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockState {
    Current,
    Changed,
    Withdrawn,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockView {
    pub kind: String,
    pub text: String,
    pub why: String,
    pub tokens: u32,
    pub state: BlockState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextView {
    pub run: RunId,
    pub agent: AgentName,
    pub call: u32,
    pub calls: u32,
    pub redone: u32,
    pub budget: u64,
    pub reserved_output: u64,
    pub estimated: u64,
    pub reported_input: Option<u64>,
    pub cached_input: Option<u64>,
    pub status: RunState,
    pub reason: Option<String>,
    pub blocks: Vec<BlockView>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepAction {
    Kept,
    Redone,
    Dropped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairStep {
    pub kind: String,
    pub label: String,
    pub action: StepAction,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairView {
    pub generation: u32,
    pub reason: String,
    pub from_start: bool,
    pub changed: Vec<String>,
    pub kept_calls: u32,
    pub kept_tokens: u64,
    pub dropped_calls: u32,
    pub dropped_tokens: u64,
    pub steps: Vec<RepairStep>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spend {
    pub model_calls: u32,
    pub tokens: u64,
    pub wasted_calls: u32,
    pub wasted_tokens: u64,
    #[serde(default)]
    pub unreported_calls: u32,
}

impl Spend {
    pub fn unreported(&self) -> Option<String> {
        (self.unreported_calls > 0).then(|| {
            format!(
                "{} call(s) did not report token use, so the totals leave them out",
                self.unreported_calls
            )
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunReport {
    pub run: RunView,
    pub attempts: u32,
    pub recoveries: u32,
    pub steps: Vec<RunStep>,
    pub children: Vec<RunView>,
    pub approvals: Vec<ApprovalView>,
    pub redone: u32,
    pub reason: Option<String>,
    pub repairs: Vec<RepairView>,
    pub spent: Spend,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<String>,
    #[serde(default, rename = "goal", skip_serializing_if = "Option::is_none")]
    pub objective: Option<crate::ObjectiveView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<crate::KeptView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edits: Vec<EditView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diffs: Vec<DiffView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_output: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::brief;

    #[test]
    fn a_long_command_is_shown_by_its_start_and_keeps_how_it_ended() {
        let script = format!(
            "python3 -c \"\nimport os\n{}\" (failed)",
            "x = 1\n".repeat(9)
        );
        assert_eq!(brief(&script), "python3 -c \"… (failed)");
        assert_eq!(brief("make test"), "make test");
        let long = brief(&"é".repeat(200));
        assert_eq!(long.chars().count(), 61, "{long}");
    }
}
