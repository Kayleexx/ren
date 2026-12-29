use super::{
    StorageError, Tx,
    delegate::park,
    execution::{Execution, accept_response, append, run_status},
    finish::unblock,
};
use crate::model::{Message, ModelResponse, Role};
use protocol::{
    Decision, ErrorKind, InvocationId, OperationId, RunId, SessionId,
    state::{RunState, WaitReason},
};
use rusqlite::{OptionalExtension, params};

pub(super) const NOT_RUN: &str = "error: not run: ";
pub(super) const ASKED: &str = "not run: Ren has asked the user whether this command may \
    download packages. Do the work that does not need it, then make exactly the same call again.";
pub(super) const REFUSED: &str = "not run: the user refused this package download";

const ALLOWED: &str = "[From Ren: the user allowed the package download. Make that call again \
    if the work still needs it.]";
const DENIED: &str = "[From Ren: the user refused the package download. Finish without it.]";

pub(super) enum Download {
    Refused,
    Park,
    Proceed,
}

pub(super) fn claim(
    tx: &Tx<'_>,
    run: RunId,
    operation: OperationId,
) -> Result<Download, StorageError> {
    let own: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM approvals WHERE operation_id = ?1)",
        [operation.to_string()],
        |row| row.get(0),
    )?;
    if own {
        return Ok(Download::Proceed);
    }
    let earlier: Option<(String, String)> = tx
        .query_row(
            "SELECT a.operation_id, a.status FROM approvals a
             JOIN tool_operations o ON o.id = a.operation_id
             JOIN tool_operations n ON n.id = ?2
             WHERE a.run_id = ?1 AND a.kind = 'permission' AND a.status != 'cancelled'
                 AND o.superseded = 0 AND o.arguments_json = n.arguments_json
                 AND o.tool = n.tool AND instr(o.outcome_json, ?3) = 2
             ORDER BY o.rowid DESC LIMIT 1",
            params![run.to_string(), operation.to_string(), NOT_RUN],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((parked, status)) = earlier {
        if status == "denied" {
            return Ok(Download::Refused);
        }
        tx.execute(
            "UPDATE approvals SET operation_id = ?2,
                 status = iif(status = 'pending', 'pending', 'allowed')
             WHERE operation_id = ?1",
            params![parked, operation.to_string()],
        )?;
        return Ok(Download::Proceed);
    }
    let open: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM approvals WHERE run_id = ?1 AND status = 'pending')",
        [run.to_string()],
        |row| row.get(0),
    )?;
    Ok(if open {
        Download::Proceed
    } else {
        Download::Park
    })
}

fn finished_speaking(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    Ok(tx
        .query_row(
            "SELECT role = 'assistant' AND tool_calls_json IS NULL FROM session_messages
             WHERE run_id = ?1 AND superseded = 0 ORDER BY seq DESC LIMIT 1",
            [run.to_string()],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

pub(super) fn asked(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    let (blocking, open, held): (bool, bool, bool) = tx.query_row(
        "SELECT
             EXISTS (SELECT 1 FROM approvals a JOIN tool_operations o ON o.id = a.operation_id
                 WHERE a.run_id = ?1 AND a.status = 'pending'
                     AND o.status IN ('intent', 'needs_resolution')),
             EXISTS (SELECT 1 FROM approvals WHERE run_id = ?1 AND status = 'pending'),
             EXISTS (SELECT 1 FROM tasks WHERE run_id = ?1 AND wait_reason = ?2)",
        params![run.to_string(), WaitReason::Permission.as_str()],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    Ok(blocking || open && held && finished_speaking(tx, run)?)
}

pub(super) fn at_the_end(
    tx: &Tx<'_>,
    execution: &Execution,
    invocation: InvocationId,
    response: &ModelResponse,
) -> Result<Option<bool>, StorageError> {
    let (open, allowed): (bool, bool) = tx.query_row(
        "SELECT
             EXISTS (SELECT 1 FROM approvals WHERE run_id = ?1 AND status = 'pending'),
             EXISTS (SELECT 1 FROM approvals a JOIN tool_operations o ON o.id = a.operation_id
                 WHERE a.run_id = ?1 AND a.status = 'allowed' AND instr(o.outcome_json, ?2) = 2)",
        params![execution.run.to_string(), NOT_RUN],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if !open && !allowed {
        return Ok(None);
    }
    accept_response(tx, execution, invocation, response)?;
    if open {
        park(tx, execution, WaitReason::Permission)?;
        return Ok(Some(true));
    }
    told(tx, execution.session, execution.run, ALLOWED)?;
    Ok(Some(false))
}

fn told(tx: &Tx<'_>, session: SessionId, run: RunId, note: &str) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE approvals SET status = 'resolved'
         WHERE run_id = ?1 AND kind = 'permission' AND status = 'allowed' AND operation_id IN
             (SELECT id FROM tool_operations WHERE instr(outcome_json, ?2) = 2)",
        params![run.to_string(), NOT_RUN],
    )?;
    append(tx, session, run, &Message::new(Role::User, note), None)
}

pub(super) fn answer(
    tx: &Tx<'_>,
    operation: OperationId,
    session: SessionId,
    run: RunId,
    decision: Decision,
) -> Result<(), StorageError> {
    let status = match decision {
        Decision::AllowOnce | Decision::AllowTask => "allowed",
        Decision::Deny => "denied",
        _ => {
            return Err(StorageError::rejected(
                ErrorKind::InvalidInput,
                "that answer does not fit this question",
            ));
        }
    };
    tx.execute(
        "UPDATE approvals SET status = ?2 WHERE operation_id = ?1",
        params![operation.to_string(), status],
    )?;
    if run_status(tx, run)? == RunState::Waiting && finished_speaking(tx, run)? && !asked(tx, run)?
    {
        let note = if status == "allowed" { ALLOWED } else { DENIED };
        told(tx, session, run, note)?;
        unblock(tx, run)?;
    }
    Ok(())
}
