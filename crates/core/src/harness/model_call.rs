use super::*;
use crate::model;
use protocol::ModelSettings;
use std::sync::{Mutex, PoisonError};

const MAX_RETRIES: u32 = 3;
const BUSY_RETRIES: u32 = 5;
const MAX_TIGHTENING: u32 = 2;
const MAX_CUTS: u32 = 2;
const NO_REPLY: &str = "no reply yet";
const PATIENCE: Duration = Duration::from_secs(2 * 60);
const PATIENCE_IN_OBJECTIVE: Duration = Duration::from_secs(6 * 60 * 60);

pub(super) enum Generated {
    Response(InvocationId, ModelResponse),
    Repaired,
    Ended,
    Unavailable(String),
}

impl Harness<'_> {
    async fn enter(
        &self,
        execution: &Execution,
        patient: bool,
        since: &mut Option<Instant>,
    ) -> Result<Result<Option<Pass<'_>>, String>, RunError> {
        if let Some(pass) = self.gate.try_pass() {
            return Ok(Ok(Some(pass)));
        }
        self.read(execution, |db, e| db.wait_begins(e)).await?;
        self.admission.release();
        let entered = tokio::select! {
            entered = self.wait_for_place(execution, patient, since) => entered.map(Some),
            wanted = self.user_waits(execution), if patient => wanted.map(|()| Ok(None))?,
        };
        self.read(execution, |db, e| db.wait_ends(e)).await?;
        if matches!(entered, Ok(Some(_))) {
            self.admission.regain().await;
        }
        Ok(entered)
    }

    async fn user_waits(&self, execution: &Execution) -> Result<(), RunError> {
        while !self
            .read(execution, |db, e| db.holds_up_the_user(e))
            .await?
        {
            self.woken.notified().await;
        }
        Ok(())
    }

    async fn wait_for_place(
        &self,
        execution: &Execution,
        patient: bool,
        since: &mut Option<Instant>,
    ) -> Result<Pass<'_>, String> {
        let patience = if patient {
            PATIENCE_IN_OBJECTIVE
        } else {
            PATIENCE
        };
        loop {
            let text = match self.gate.refusal() {
                Some(reason) => format!("{reason}; trying again shortly"),
                None => "waiting for the model to be free".to_owned(),
            };
            self.waiting(execution.run, Some(&text));
            let turn = self.gate.ready(patience, since).await?;
            if let Some(pass) = self.gate.pass(turn, patient).await? {
                return Ok(pass);
            }
        }
    }

    async fn unless_silent<T>(
        &self,
        execution: &Execution,
        heard: &Mutex<Instant>,
        generating: impl Future<Output = T>,
    ) -> Result<T, String> {
        let model = &execution.config.model;
        let limit = match model {
            ModelSettings::OpenaiCompatible {
                streaming: false, ..
            } => self.silence * 5 / 2,
            _ => self.silence,
        };
        let note = self.silence / 12;
        let mut noted = false;
        tokio::pin!(generating);
        loop {
            tokio::select! {
                answered = &mut generating => return Ok(answered),
                () = tokio::time::sleep(note) => {}
            }
            let quiet = heard
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .elapsed();
            if quiet >= limit
                && (quiet >= self.silence * 5
                    || !self.local_model
                    || model::check(model).await.is_err())
            {
                let server = match model {
                    ModelSettings::OpenaiCompatible { endpoint, .. } => endpoint.url().as_str(),
                    ModelSettings::Mock { .. } => "the script",
                };
                return Err(format!(
                    "no reply from the model server at {server} for {} seconds; check that it is \
                     running, or pick another model with /model",
                    quiet.as_secs()
                ));
            }
            if (quiet >= note) != noted {
                noted = !noted;
                self.waiting(execution.run, noted.then_some(NO_REPLY));
            }
        }
    }

    pub(super) async fn aside(
        &self,
        execution: &Execution,
        request: ModelRequest,
        record: String,
        blocks: Vec<crate::storage::Block>,
    ) -> Result<Option<(InvocationId, ModelResponse)>, RunError> {
        self.attach(execution).await?;
        let mut since = None;
        let Ok(Some(_pass)) = self.enter(execution, false, &mut since).await? else {
            self.admission.regain().await;
            return Ok(None);
        };
        let begun = self
            .read(execution, move |db, e| db.begin_aside(e, &record, &blocks))
            .await?;
        let Some(invocation) = begun else {
            return Ok(None);
        };
        let _tight = match self.local_model {
            true => self.governor.local_inference().await,
            false => None,
        };
        self.waiting(execution.run, Some("noting what was chosen"));
        let heard = Mutex::new(Instant::now());
        let draft = |_: &str| {
            *heard.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
            self.gate.open();
        };
        if !self.local_model {
            self.admission.release();
        }
        let generating = self.provider.generate(&request, &draft);
        let answered = self.unless_silent(execution, &heard, generating).await;
        self.admission.regain().await;
        self.waiting(execution.run, None);
        let (reason, uncertain) = match answered {
            Ok(Ok(response)) => return Ok(Some((invocation, response))),
            Ok(Err(error)) => (
                error.to_string(),
                matches!(error, ModelError::Interrupted(_)),
            ),
            Err(reason) => (reason, true),
        };
        let reason = self.clean(&reason);
        self.read(execution, move |db, e| {
            db.fail_invocation(e, invocation, None, uncertain, &reason)
        })
        .await?;
        Ok(None)
    }

    /// Calls the model, retrying transient failures a bounded number of times.
    pub(super) async fn generate(
        &self,
        execution: &Execution,
        tools: Vec<ToolSpec>,
    ) -> Result<Generated, RunError> {
        self.attach(execution).await?;
        let patient = self.read(execution, |db, e| db.in_objective(e)).await?;
        let mut retries = 0;
        let mut silent = false;
        let mut broken = 0;
        let mut directly = false;
        let mut cuts = 0;
        let mut refused_since = self.gate.taken_up(execution.run);
        let mut tight = u32::from(self.local_model && self.governor.pressure() > Pressure::Normal);
        loop {
            let tools = tools.clone();
            let invocation;
            let result = {
                let _pass = match self.enter(execution, patient, &mut refused_since).await? {
                    Ok(Some(pass)) => pass,
                    Ok(None) => {
                        if self.read(execution, |db, e| db.step_aside(e)).await? {
                            self.gate.set_aside(execution.run, refused_since);
                            return Ok(Generated::Ended);
                        }
                        self.admission.regain().await;
                        continue;
                    }
                    Err(reason) if patient => return Ok(Generated::Unavailable(reason)),
                    Err(reason) => return failed(reason),
                };
                let _tight = match self.local_model {
                    true => self.governor.local_inference().await,
                    false => None,
                };
                self.waiting(execution.run, None);
                let shape = Shape {
                    tight,
                    appends: self.provider.appends(),
                };
                let limit = context::history_bytes(&execution.config);
                let begun = self
                    .read(execution, move |db, e| {
                        db.begin_invocation(e, limit, |snapshot| {
                            let (request, record, blocks, folds) =
                                context::build(&e.config, e.run, snapshot, tools, shape)?;
                            let record = serde_json::to_string(&record)
                                .map_err(|error| error.to_string())?;
                            Ok((request, record, blocks, folds))
                        })
                    })
                    .await?;
                let (begun, mut request) = match begun {
                    Begin::Ready(begun, request) => (begun, request),
                    Begin::Repaired => return Ok(Generated::Repaired),
                    Begin::Ended => return Ok(Generated::Ended),
                    Begin::Stopped(reason) => return failed(reason.to_owned()),
                };
                invocation = begun;
                self.hub.begin_reply(execution.run, invocation);
                request.answer_directly = directly;
                if cuts > 0 {
                    ask_for_less(&mut request, self.provider.appends());
                }
                let heard = Mutex::new(Instant::now());
                let draft = |text: &str| {
                    *heard.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
                    if !text.is_empty() {
                        self.gate.open();
                        let text = text.to_owned();
                        self.hub.publish(execution.run, Update::Draft { text });
                    }
                };
                if !self.local_model {
                    self.admission.release();
                }
                let generating = self.provider.generate(&request, &draft);
                let answered = self.unless_silent(execution, &heard, generating).await;
                let answered = answered.unwrap_or_else(|reason| {
                    silent = true;
                    Err(ModelError::Interrupted(reason))
                });
                match answered {
                    Ok(mut response) => {
                        self.gate.open();
                        response.tool_calls.truncate(MAX_CALLS_ACCEPTED);
                        let (context, _) = execution.config.model.token_limits();
                        response.usage = plausible(response.usage, context);
                        directly |= said_nothing(&response);
                        validate(response, &request)
                    }
                    Err(error) => {
                        match &error {
                            ModelError::Transient { retry_after, .. } => {
                                let reason = self.clean(&error.to_string());
                                self.gate.refuse(&reason, *retry_after);
                                if let Some(asked) = retry_after.filter(|a| !a.is_zero()) {
                                    let server = self.gate.id.clone();
                                    self.store
                                        .call(move |db| db.refused(&server, &reason, asked))
                                        .await?;
                                }
                            }
                            ModelError::Interrupted(_) => {}
                            _ => self.gate.open(),
                        }
                        Err((error, None))
                    }
                }
            };
            self.admission.regain().await;
            let (error, usage) = match result {
                Ok(response) => return Ok(Generated::Response(invocation, response)),
                Err(rejected) => rejected,
            };
            self.hub.save(&self.store).await;
            let uncertain = matches!(error, ModelError::Interrupted(_));
            let reason = self.clean(&error.to_string());
            let why = reason.clone();
            self.read(execution, move |db, e| {
                db.fail_invocation(e, invocation, usage, uncertain, &why)
            })
            .await?;
            if !matches!(error, ModelError::Transient { .. }) {
                refused_since = None;
            }
            self.hub.publish(
                execution.run,
                Update::DraftDiscarded {
                    reason: reason.clone(),
                },
            );
            match error {
                ModelError::Interrupted(_) if silent && patient => {
                    return Ok(Generated::Unavailable(reason));
                }
                ModelError::Interrupted(_) if silent => return failed(reason),
                ModelError::Transient { .. } if patient || retries < BUSY_RETRIES => retries += 1,
                ModelError::Interrupted(_) if broken < MAX_RETRIES => {
                    broken += 1;
                    self.admission.rest(pause(broken, None)).await;
                }
                ModelError::Interrupted(_) if patient => {
                    return Ok(Generated::Unavailable(reason));
                }
                ModelError::Transient { .. } | ModelError::Interrupted(_) => {
                    return failed(format!(
                        "{reason} (gave up after {} retries); try again later, or pick another model with /model",
                        retries + broken
                    ));
                }
                ModelError::ContextOverflow(_) if tight < MAX_TIGHTENING => tight += 1,
                ModelError::CutOff(_) if cuts < MAX_CUTS => {
                    cuts += 1;
                    directly = true;
                }
                ModelError::Terminal(_)
                | ModelError::ContextOverflow(_)
                | ModelError::CutOff(_) => return failed(reason),
            }
        }
    }
}

fn validate(
    response: ModelResponse,
    request: &ModelRequest,
) -> Result<ModelResponse, (ModelError, Option<Usage>)> {
    match problem(&response, request) {
        None => Ok(response),
        Some(error) => Err((error, Some(response.usage))),
    }
}

fn said_nothing(response: &ModelResponse) -> bool {
    response.tool_calls.is_empty() && response.content.trim().is_empty()
}

fn problem(response: &ModelResponse, request: &ModelRequest) -> Option<ModelError> {
    if response.finish_reason == FinishReason::Length {
        return Some(ModelError::CutOff(format!(
            "the model ran out of room before finishing its reply ({} tokens); \
             ask for smaller steps, or load the model with a larger context",
            request.max_output_tokens
        )));
    }
    if response.content.len() > MAX_ANSWER_BYTES {
        return Some(ModelError::Terminal("the answer is too large".to_owned()));
    }
    if said_nothing(response) {
        return Some(ModelError::transient(
            "the model returned an empty response",
        ));
    }
    if response.tool_calls.is_empty() {
        return None;
    }
    if request.tools.is_empty() {
        return Some(ModelError::Terminal(
            "the model kept asking for tools when Ren needed its answer".to_owned(),
        ));
    }
    None
}

fn plausible(usage: Usage, context: u32) -> Usage {
    let total = usage.input_tokens.saturating_add(usage.output_tokens);
    if total > u64::from(context) * 4 {
        return Usage::UNREPORTED;
    }
    usage
}

fn ask_for_less(request: &mut ModelRequest, appends: bool) {
    let limit = request.max_output_tokens;
    let text = format!(
        "Your last reply was cut off at {limit} tokens, so none of it was used. Do less in this \
         reply: a few tool calls or a shorter answer, without repeating yourself. You can go on \
         in the next one."
    );
    match request.messages.last_mut() {
        Some(last) if last.role == Role::User || !appends => {
            last.content.push_str("\n\n");
            last.content.push_str(&text);
        }
        _ => request.messages.push(Message::new(Role::User, text)),
    }
}
