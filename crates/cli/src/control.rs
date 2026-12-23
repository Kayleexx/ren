//! Following up on work: attach, stop, inspect, answer questions and change permissions.

use crate::{
    client::{ClientError, expect_reply},
    commands::{Context, follow, usage},
    output,
};
use protocol::{
    AgentName, ApprovalKind, ApprovalView, Decision, Holding, OperationId, Permission, Request,
    RunId, RunReport, state::RunState,
};

pub(crate) fn run_id(text: &str) -> Result<RunId, ClientError> {
    text.parse()
        .map_err(|_| usage(format!("`{text}` is not a task id; see `ren work`")))
}

async fn report(context: &Context, run: RunId) -> Result<RunReport, ClientError> {
    let report = context.client.call(Request::Inspect { run }).await;
    Ok(*expect_reply!(report, Report)?)
}

/// Attaches to existing work. Nothing is submitted or repeated.
pub(crate) async fn resume(context: &Context, run: Option<String>) -> Result<u8, ClientError> {
    let run = match run {
        Some(text) => run_id(&text)?,
        None => {
            let workspace = context.workspace().await?;
            let request = Request::ListRuns {
                workspace: workspace.id,
                limit: 100,
            };
            let runs = expect_reply!(context.client.call(request).await, Runs)?;
            runs.into_iter()
                .find(|run| {
                    run.parent.is_none()
                        && matches!(
                            run.status,
                            RunState::Queued | RunState::Running | RunState::Waiting
                        )
                })
                .map(|run| run.id)
                .ok_or_else(|| usage("nothing is unfinished; see `ren work`"))?
        }
    };
    follow(context, run).await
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
        "{} model call(s), {} tokens in all; {} call(s), {} tokens did not end up in the result",
        report.spent.model_calls,
        report.spent.tokens,
        report.spent.wasted_calls,
        report.spent.wasted_tokens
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
    for approval in &report.approvals {
        println!("{}", question(approval));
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
pub(crate) fn question(approval: &ApprovalView) -> String {
    let id = approval.operation;
    let what = format!(
        "@{} {} {}",
        approval.agent,
        output::line(&approval.tool, 40),
        output::line(&approval.arguments, 400)
    );
    match approval.kind {
        ApprovalKind::Permission => format!(
            "asks permission: {what}\n  ren approve {id}   (add --always to stop asking)\n  \
             ren deny {id}"
        ),
        ApprovalKind::Outcome => format!(
            "may already have happened: {what}\n  ren resolve {id} happened | did-not-happen"
        ),
    }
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
        println!("answered; follow with `ren resume {run}`");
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
    let request = Request::Permissions { workspace, agent };
    let permissions = expect_reply!(context.client.call(request).await, Permissions)?;
    if context.cli.json {
        output::json("permissions", &permissions);
        return Ok(());
    }
    for entry in permissions {
        println!("{:<14} {}", entry.tool, entry.permission.as_str());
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

pub(crate) async fn check(context: &Context, run: Option<String>) -> Result<u8, ClientError> {
    let run = run.as_deref().map(run_id).transpose()?;
    let workspace = context.workspace().await?.id;
    let request = Request::Check { workspace, run };
    let checked = expect_reply!(context.client.call(request).await, Kept)?;
    if context.cli.json {
        output::json("kept", &checked);
    } else if checked.is_empty() {
        println!("nothing is kept; `ren keep <task>` keeps a finished result");
    } else {
        for line in checked.iter().flat_map(output::kept_lines) {
            println!("{line}");
        }
    }
    let broke = checked.iter().any(|view| view.holding == Holding::Broken);
    Ok(if broke { 3 } else { 0 })
}
