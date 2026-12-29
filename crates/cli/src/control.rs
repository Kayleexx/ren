//! Following up on work: stop, inspect, answer questions and change permissions.

use crate::tui::{many, tokens};
use crate::{
    client::{ClientError, expect_reply},
    commands::{Context, usage},
    output, receipt,
};
use protocol::{
    AgentName, ApprovalKind, ApprovalView, Decision, DiffView, DraftView, Holding, KeptView,
    OperationId, Permission, Request, RunId, RunReport, state::RunState,
};
use runtime::storage::MAX_KEPT;

pub(crate) const ALONE: &str = "What was applied has not been tested without what was left out.";

pub(crate) fn run_id(text: &str) -> Result<RunId, ClientError> {
    text.parse()
        .map_err(|_| usage(format!("`{text}` is not a task id; see `ren work`")))
}

async fn reviewed(context: &Context, run: RunId) -> Result<DraftView, ClientError> {
    let reply = context.client.call(Request::Draft { run }).await;
    Ok(*expect_reply!(reply, Draft)?)
}

pub(crate) async fn exported(
    context: &Context,
    run: String,
    quotes: bool,
) -> Result<(), ClientError> {
    let view = reviewed(context, run_id(&run)?).await?;
    let mut text = receipt::text(&view, quotes, true);
    let root = context.workspace().await?.root;
    let home = std::env::var("HOME").unwrap_or_default();
    for (folder, shown) in [(root.display().to_string(), "."), (home, "~")] {
        if folder.len() > 1 {
            text = text.replace(&folder, shown);
        }
    }
    println!("{}", output::clean(text.trim_end()));
    Ok(())
}

async fn report(context: &Context, run: RunId) -> Result<RunReport, ClientError> {
    let report = context.client.call(Request::Inspect { run }).await;
    Ok(*expect_reply!(report, Report)?)
}

pub(crate) fn unfinished(state: RunState) -> bool {
    matches!(
        state,
        RunState::Queued | RunState::Running | RunState::Waiting
    )
}

pub(crate) async fn latest_unfinished(context: &Context) -> Result<Option<RunId>, ClientError> {
    let workspace = context.workspace().await?;
    let request = Request::ListRuns {
        workspace: workspace.id,
        limit: 100,
    };
    let runs = expect_reply!(context.client.call(request).await, Runs)?;
    Ok(runs
        .into_iter()
        .find(|run| run.parent.is_none() && unfinished(run.status))
        .map(|run| run.id))
}

pub(crate) async fn apply(
    context: &Context,
    run: String,
    keep_mine: bool,
    partial: bool,
) -> Result<u8, ClientError> {
    let run = run_id(&run)?;
    let request = Request::Apply {
        run,
        keep_mine,
        partial,
    };
    let view = expect_reply!(context.client.call(request).await, Undone)?;
    if context.cli.json {
        output::json("applied", &view);
    } else {
        for path in &view.undone {
            println!("applied {}", output::clean(path));
        }
        let said = if keep_mine {
            "kept yours"
        } else {
            "not applied"
        };
        for left in &view.left {
            let why = output::clean(&left.why);
            println!("{said}: {}: {why}", output::clean(&left.path));
        }
        if !view.left.is_empty() && keep_mine {
            println!("the task's changes to those files were dropped");
            if !view.undone.is_empty() {
                println!("{ALONE}");
            }
        } else if !view.left.is_empty() && view.undone.is_empty() {
            println!("nothing was written; --keep-mine writes the rest and keeps your files");
        }
    }
    Ok(u8::from(!view.left.is_empty() && !keep_mine))
}

pub(crate) async fn discard(context: &Context, run: String) -> Result<(), ClientError> {
    let run = run_id(&run)?;
    let view = expect_reply!(context.client.call(Request::Discard { run }).await, Draft)?;
    if context.cli.json {
        output::json("discarded", &view);
    } else {
        println!("discarded; your files are as they were");
    }
    Ok(())
}

pub(crate) async fn stop(context: &Context, run: String) -> Result<(), ClientError> {
    let run = run_id(&run)?;
    expect_reply!(context.client.call(Request::Cancel { run }).await, Run)?;
    let report = report(context, run).await?;
    if context.cli.json {
        output::json("report", &report);
        return Ok(());
    }
    println!("task {}", report.run.status.as_str());
    for step in report
        .steps
        .iter()
        .filter(|s| s.status == "needs_resolution")
    {
        println!(
            "may already have happened: {}",
            output::line(&step.label, 100)
        );
    }
    Ok(())
}

pub(crate) async fn inspect(context: &Context, run: String) -> Result<(), ClientError> {
    let report = report(context, run_id(&run)?).await?;
    if context.cli.json {
        output::json("report", &report);
        return Ok(());
    }
    println!("{}", output::run_line(&report.run));
    println!(
        "attempts {} · recovered from {} crash(es)",
        report.attempts, report.recoveries
    );
    for step in &report.steps {
        println!("  {:<16} {}", step.status, output::line(&step.label, 100));
    }
    println!("{}", output::clean(&report.run.ran_line()));
    if report.run.ending() == Some(protocol::Ending::NotChecked) {
        let why = match &report.run.check {
            None => "no test check is set",
            Some(check) if check.result == protocol::CheckResult::Passed => "not all of it",
            Some(check) => &check.said,
        };
        println!("not checked: {}", output::line(why, 200));
    }
    let id = report.run.id;
    let view = match report.run.draft {
        Some(_) => Some(reviewed(context, id).await?),
        None => None,
    };
    if let Some(view) = &view {
        println!(
            "{}",
            output::clean(receipt::text(view, true, false).trim_end())
        );
    }
    if let Some(view) = view.filter(|_| report.run.draft == Some(protocol::DraftState::Open)) {
        for file in view.files {
            println!("changed {}:", output::visible(&file.path));
            if let Some(why) = file.conflict {
                println!("  conflict: {why}");
            }
            for line in file.diff.lines() {
                println!("  {}", output::visible(line));
            }
        }
    } else {
        for view in &report.diffs {
            println!("changed {}:", output::visible(&view.edit.path));
            for (at, mark, line) in output::diff_rows(view) {
                let at = at.map_or_else(String::new, |at| at.to_string());
                println!("{at:>6} {mark} {line}");
            }
        }
    }
    match report.run.draft {
        Some(protocol::DraftState::Open) => println!(
            "not in your files yet: `ren apply {id}` writes these changes, \
             `ren discard {id}` drops them"
        ),
        Some(protocol::DraftState::Discarded) => println!("these changes were discarded"),
        Some(protocol::DraftState::Undone) => println!("these changes were undone"),
        Some(protocol::DraftState::Applied) | None => {}
    }
    if let Some(text) = &report.test_output {
        println!("last test run:\n{}", output::clean(text));
    }
    for child in &report.children {
        println!("  delegated        {}", output::run_line(child));
    }
    for (number, repair) in report.repairs.iter().enumerate() {
        println!("repair {}:", number + 1);
        for line in output::repair_lines(repair) {
            println!("  {line}");
        }
    }
    println!(
        "{}, {} in all; {}, {} did not end up in the result",
        many(report.spent.model_calls, "step"),
        tokens(report.spent.tokens),
        many(report.spent.wasted_calls, "step"),
        tokens(report.spent.wasted_tokens)
    );
    for failure in &report.failures {
        println!("call failed      {}", output::line(failure, 300));
    }
    if let Some(note) = report.spent.unreported() {
        println!("{note}");
    }
    if let Some(error) = &report.run.error {
        println!("failed: {}", output::line(error, 300));
    }
    if let Some(text) = &report.incomplete
        && !unfinished(report.run.status)
    {
        println!("not finished; this was written before it stopped:");
        println!("{}", output::clean(text));
    }
    for approval in &report.approvals {
        println!("{}", question(context, approval).await?);
    }
    if let Some(objective) = &report.objective {
        for line in output::objective_lines(objective, report.run.status == RunState::Completed) {
            println!("{line}");
        }
    }
    Ok(())
}

pub(crate) async fn lens(
    context: &Context,
    run: String,
    call: Option<u32>,
) -> Result<(), ClientError> {
    let run = run_id(&run)?;
    let reply = context.client.call(Request::Context { run, call }).await;
    let view = expect_reply!(reply, Context)?;
    if context.cli.json {
        output::json("context", &view);
        return Ok(());
    }
    println!("{}", output::context_summary(&view));
    for block in &view.blocks {
        println!(
            "  {:<12} {:>6}  {}{}",
            block.kind,
            block.tokens,
            output::line(&block.text, 90),
            output::block_state(block.state)
        );
        println!("{:23}{}", "", block.why);
    }
    Ok(())
}

/// Exactly what is being asked, and how to answer it.
pub(crate) async fn question(
    context: &Context,
    approval: &ApprovalView,
) -> Result<String, ClientError> {
    let id = approval.operation;
    if approval.edit.is_some() && approval.kind == ApprovalKind::Permission {
        let request = Request::Diff { operation: id };
        let view = expect_reply!(context.client.call(request).await, Diff)?;
        return Ok(edit_question(approval, &view));
    }
    let what = format!(
        "@{} {} {}",
        approval.agent,
        output::line(&approval.tool, 40),
        output::line(&approval.arguments, 400)
    );
    Ok(match approval.kind {
        ApprovalKind::Permission if approval.exposed => format!(
            "asks permission: {what}\n  this chat, or a note it uses, has seen web pages or secrets, so \
             anything sent out needs your yes\n  ren approve {id}\n  ren deny {id}"
        ),
        ApprovalKind::Permission if approval.once_only() => {
            format!("asks permission: {what}\n  ren approve {id}\n  ren deny {id}")
        }
        ApprovalKind::Permission
            if approval.tool == "web_fetch"
                && let Some(address) = &approval.target =>
        {
            format!(
                "@{} wants to open an address you did not give: {}\n  ren approve {id}   \
                 (add --always for this whole site, this task)\n  ren deny {id}",
                approval.agent,
                output::line(address, 2000)
            )
        }
        ApprovalKind::Permission => format!(
            "asks permission: {what}\n  ren approve {id}   (add --always to stop asking)\n  \
             ren deny {id}"
        ),
        ApprovalKind::Outcome => format!(
            "may already have happened: {what}\n  ren resolve {id} happened | did-not-happen"
        ),
    })
}

fn edit_question(approval: &ApprovalView, view: &DiffView) -> String {
    let edit = &view.edit;
    let mut text = format!(
        "@{} wants to {} {}   +{} -{}\n",
        approval.agent,
        if edit.creates { "create" } else { "edit" },
        output::visible(&edit.path),
        edit.added,
        edit.removed
    );
    if let Some(risk) = &edit.risk {
        text.push_str(&format!("look closely: {risk}\n"));
    }
    for (at, mark, line) in output::diff_rows(view) {
        let at = at.map_or_else(String::new, |at| at.to_string());
        text.push_str(&format!("{at:>6} {mark} {line}\n"));
    }
    let id = approval.operation;
    text + &format!("  ren approve {id}   (only this change)\n  ren deny {id}")
}

/// The open questions of a run and of everything it delegated.
pub(crate) async fn questions(
    context: &Context,
    run: RunId,
) -> Result<Vec<ApprovalView>, ClientError> {
    let mut pending = vec![run];
    let mut found = Vec::new();
    while let Some(run) = pending.pop() {
        let report = report(context, run).await?;
        found.extend(report.approvals);
        pending.extend(report.children.iter().map(|child| child.id));
    }
    Ok(found)
}

pub(crate) async fn decide(
    context: &Context,
    operation: String,
    decision: Decision,
) -> Result<(), ClientError> {
    let operation: OperationId = operation
        .parse()
        .map_err(|_| usage(format!("`{operation}` is not a question id")))?;
    let request = Request::Decide {
        operation,
        decision,
    };
    let run = expect_reply!(context.client.call(request).await, Accepted)?;
    if context.cli.json {
        output::json("run", &run);
    } else {
        println!("answered; follow with `ren continue {run}`");
    }
    Ok(())
}

pub(crate) async fn permissions(
    context: &Context,
    agent: String,
    change: Option<(String, String)>,
) -> Result<(), ClientError> {
    let agent = AgentName::try_from(agent).map_err(usage)?;
    let workspace = context.workspace().await?.id;
    if let Some((tool, word)) = change {
        let permission = Permission::parse(&word).ok_or_else(|| usage("use allow, ask or deny"))?;
        let request = Request::SetPermission {
            workspace,
            agent: agent.clone(),
            tool,
            permission,
        };
        context.client.call(request).await?;
    }
    let request = Request::Permissions {
        workspace,
        agent: agent.clone(),
    };
    let permissions = expect_reply!(context.client.call(request).await, Permissions)?;
    if context.cli.json {
        output::json("permissions", &permissions);
        return Ok(());
    }
    let direct = permissions
        .iter()
        .any(|entry| entry.tool == "edit_files" && entry.permission == Permission::Allow);
    for entry in permissions {
        println!("{:<14} {}", entry.tool, entry.permission.as_str());
    }
    if direct {
        println!(
            "\n@{agent} writes its changes into this project without review; deletes and risky \
             files still wait. To review first: ren permissions {agent} edit_files ask"
        );
    }
    Ok(())
}

pub(crate) async fn keep(context: &Context, run: &str, on: bool) -> Result<(), ClientError> {
    let run = run_id(run)?;
    let view = expect_reply!(context.client.call(Request::Keep { run, on }).await, Run)?;
    if context.cli.json {
        output::json("task", &view);
    } else if on {
        println!("kept; `ren check` compares it with what it read");
    } else {
        println!("no longer checked");
    }
    Ok(())
}

pub(crate) async fn check(
    context: &Context,
    run: Option<String>,
    strict: bool,
) -> Result<u8, ClientError> {
    let run = run.as_deref().map(run_id).transpose()?;
    let workspace = context.workspace().await?.id;
    let request = Request::Check { workspace, run };
    let checked = expect_reply!(context.client.call(request).await, Kept)?;
    if let Some(run) = run.filter(|_| checked.is_empty()) {
        return Err(crate::commands::usage(format!(
            "{run} is not kept in this folder; `ren check {run} --keep` keeps a finished result"
        )));
    }
    if context.cli.json {
        output::json("kept", &checked);
    } else if checked.is_empty() {
        println!("nothing is kept; `ren check --keep <task>` keeps a finished result");
    } else {
        for line in checked.iter().flat_map(output::kept_lines) {
            println!("{line}");
        }
    }
    if !context.cli.json && checked.len() >= MAX_KEPT as usize {
        println!("{MAX_KEPT} results are kept, the most Ren checks; stop keeping one to add more");
    }
    let code = exit_code(&checked, strict);
    if !context.cli.json && code == 0 && checked.iter().any(unsure) {
        println!("this passes what Ren can't verify; `ren check --strict` fails on it");
    }
    Ok(code)
}

fn unsure(view: &KeptView) -> bool {
    matches!(view.holding, Holding::Changed | Holding::Unproven)
}

fn exit_code(checked: &[KeptView], strict: bool) -> u8 {
    let unread = |view: &KeptView| view.holding == Holding::Unproven && view.unread.is_some();
    if checked.iter().any(|view| view.holding == Holding::Broken) {
        3
    } else {
        let unsure = strict && (checked.is_empty() || checked.iter().any(unsure));
        u8::from(unsure || checked.iter().any(unread))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_that_could_not_be_read_does_not_pass() {
        let view = |holding, unread: Option<&str>| KeptView {
            run: RunId::new(uuid::Uuid::from_u128(1)),
            agent: AgentName::main(),
            input: String::new(),
            holding,
            items: Vec::new(),
            checked_at: protocol::Timestamp(0),
            unwatched: false,
            auto: false,
            blocked: None,
            unread: unread.map(str::to_owned),
        };
        let closed = view(Holding::Unproven, Some("/notes"));
        let offline = view(Holding::Holds, Some("https://example.org"));
        let changed = view(Holding::Changed, None);
        assert_eq!(exit_code(&[offline, changed.clone()], false), 0);
        assert_eq!(exit_code(&[changed], true), 1);
        assert_eq!(exit_code(&[], true), 1);
        assert_eq!(exit_code(std::slice::from_ref(&closed), false), 1);
        assert_eq!(exit_code(&[closed, view(Holding::Broken, None)], true), 3);
    }
}
