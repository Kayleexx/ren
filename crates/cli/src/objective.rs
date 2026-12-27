use crate::{
    client::{ClientError, expect_reply},
    commands::{Context, usage},
    output,
};
use protocol::{Budget, ObjectiveAction, Preset, Request};

#[derive(Debug, clap::Args)]
pub(crate) struct GoalArgs {
    #[arg(
        long,
        help = "Work on it as a goal: keep going until done, within a budget"
    )]
    goal: bool,
    #[arg(
        long,
        requires = "goal",
        value_enum,
        default_value = "standard",
        help = "Budget preset"
    )]
    budget: PresetArg,
    #[arg(
        long,
        hide = true,
        requires = "goal",
        help = "Most tokens (4 are about 3 words), instead of the preset's"
    )]
    tokens: Option<u64>,
    #[arg(
        long,
        hide = true,
        requires = "goal",
        help = "Most steps (model calls), instead of the preset's"
    )]
    calls: Option<u64>,
    #[arg(
        long,
        hide = true,
        requires = "goal",
        help = "Most minutes of working time, instead of the preset's"
    )]
    minutes: Option<u64>,
    #[arg(
        long,
        hide = true,
        requires = "goal",
        help = "Helpers working at once, instead of the preset's"
    )]
    helpers: Option<u32>,
    #[arg(
        long,
        hide = true,
        requires = "goal",
        help = "Stop after this many minutes, waiting included"
    )]
    deadline: Option<u64>,
    #[arg(
        long,
        hide = true,
        requires = "goal",
        help = "Have another agent check the result before it finishes (uses the same budget)"
    )]
    review: bool,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum PresetArg {
    Quick,
    Standard,
    Large,
}

impl GoalArgs {
    pub(crate) async fn budget(&self, context: &Context) -> Result<Option<Budget>, ClientError> {
        if !self.goal {
            return Ok(None);
        }
        let preset = match self.budget {
            PresetArg::Quick => Preset::Quick,
            PresetArg::Standard => Preset::Standard,
            PresetArg::Large => Preset::Large,
        };
        let workspace = context.workspace().await?;
        let mut budget = preset.budget(&workspace.model);
        budget.tokens = self.tokens.unwrap_or(budget.tokens);
        budget.calls = self.calls.or(budget.calls);
        budget.active_secs = self.minutes.map_or(budget.active_secs, |m| m * 60);
        budget.helpers = self.helpers.unwrap_or(budget.helpers);
        budget.review = self.review;
        budget.deadline = self.deadline.map(|minutes| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64);
            protocol::Timestamp(now + (minutes * 60_000) as i64)
        });
        budget.validate().map_err(usage)?;
        Ok(Some(budget))
    }
}

#[derive(Debug, clap::Subcommand)]
pub(crate) enum GoalCommand {
    #[command(about = "Show its goal, requirements, helpers and budget")]
    Show,
    #[command(about = "Stop at the next step; nothing is lost")]
    Pause,
    #[command(about = "Carry on after a pause or a stall")]
    Resume,
    #[command(
        about = "Give it more budget: only the limits you name, or twice of each if you name none"
    )]
    Raise {
        #[arg(long, help = "New total of tokens (4 are about 3 words)")]
        tokens: Option<u64>,
        #[arg(long, help = "New total of steps (model calls)")]
        calls: Option<u64>,
        #[arg(long, help = "New total of working minutes")]
        minutes: Option<u64>,
    },
    #[command(about = "Change what it works toward")]
    Revise {
        goal: Vec<String>,
        #[arg(
            long,
            value_delimiter = ',',
            help = "Requirements the new goal leaves unchanged"
        )]
        keep: Vec<String>,
    },
    #[command(about = "Add one requirement")]
    Add { text: Vec<String> },
    #[command(about = "Change one requirement; the others are kept")]
    Change { id: String, text: Vec<String> },
    #[command(about = "Take one requirement out; it does not count as done")]
    Remove { id: String },
    #[command(about = "Say the result is right")]
    Confirm,
}

pub(crate) async fn run(
    context: &Context,
    run: &str,
    command: GoalCommand,
) -> Result<u8, ClientError> {
    let run = crate::control::run_id(run)?;
    let report = expect_reply!(context.client.call(Request::Inspect { run }).await, Report)?;
    let completed = report.run.status == protocol::state::RunState::Completed;
    let current = report
        .objective
        .ok_or_else(|| usage("that task is not a goal"))?;
    let action = match command {
        GoalCommand::Show => None,
        GoalCommand::Pause => Some(ObjectiveAction::Pause),
        GoalCommand::Resume => Some(ObjectiveAction::Resume),
        GoalCommand::Add { text } => Some(ObjectiveAction::Add {
            text: text.join(" "),
        }),
        GoalCommand::Change { id, text } => Some(ObjectiveAction::Reword {
            id,
            text: text.join(" "),
        }),
        GoalCommand::Remove { id } => Some(ObjectiveAction::Remove { id }),
        GoalCommand::Confirm => Some(ObjectiveAction::Confirm),
        GoalCommand::Revise { goal, keep } => Some(ObjectiveAction::Revise {
            goal: goal.join(" "),
            keep,
        }),
        GoalCommand::Raise {
            tokens,
            calls,
            minutes,
        } => {
            let budget = raised(current.budget, tokens, calls, minutes).map_err(usage)?;
            Some(ObjectiveAction::Raise { budget })
        }
    };
    let view = match action {
        None => current,
        Some(action) => *expect_reply!(
            context
                .client
                .call(Request::Objective { run, action })
                .await,
            Objective
        )?,
    };
    if context.cli.json {
        output::json("goal", &view);
    } else {
        for line in output::objective_lines(&view, completed) {
            println!("{line}");
        }
    }
    Ok(0)
}

fn raised(
    mut budget: Budget,
    tokens: Option<u64>,
    calls: Option<u64>,
    minutes: Option<u64>,
) -> Result<Budget, String> {
    if (tokens, calls, minutes) == (None, None, None) {
        budget.tokens = budget.tokens.saturating_mul(2);
        budget.calls = budget.calls.map(|calls| calls.saturating_mul(2));
        budget.active_secs = budget.active_secs.saturating_mul(2);
        return Ok(budget);
    }
    let higher = |name: &str, now: u64, wanted: Option<u64>| match wanted {
        Some(wanted) if wanted <= now => Err(format!(
            "it already has {now} {name}; give a higher total to raise it"
        )),
        wanted => Ok(wanted.unwrap_or(now)),
    };
    budget.tokens = higher("tokens", budget.tokens, tokens)?;
    if let Some(now) = budget.calls {
        budget.calls = Some(higher("calls", now, calls)?);
    }
    if minutes.is_some() {
        let total = higher("minutes", budget.active_secs / 60, minutes)?;
        budget.active_secs = total.saturating_mul(60);
    }
    Ok(budget)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raising_one_limit_leaves_the_others_alone() -> Result<(), String> {
        let now = Budget {
            tokens: 1000,
            calls: Some(10),
            active_secs: 600,
            deadline: None,
            helpers: 2,
            review: false,
            grows: false,
            edits: false,
        };
        let calls = Some(15);
        assert_eq!(raised(now, None, calls, None)?, Budget { calls, ..now });
        let active_secs = 2400;
        assert_eq!(
            raised(now, None, None, Some(40))?,
            Budget { active_secs, ..now }
        );
        assert_eq!(raised(now, None, None, None)?.tokens, 2000);
        assert!(raised(now, Some(500), None, None).is_err(), "not a raise");
        Ok(())
    }
}
