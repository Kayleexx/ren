use super::*;
use crate::model;
use protocol::ModelSettings;
use std::sync::{Mutex, PoisonError};

const MAX_TIGHTENING: u32 = 2;
const MAX_CUTS: u32 = 2;
const MOST_OUTPUT: u32 = 16_000;
const MAX_BLANKS: u32 = 3;
const NO_REPLY: &str = "no reply yet";
const WAITING: &str = "waiting for the model";
const MAX_PAUSES: u32 = 6;

pub(super) enum Generated {
    Response(InvocationId, ModelResponse),
    Repaired,
    Ended,
}

impl Harness<'_> {
    async fn enter(
        &self,
        execution: &Execution,
        background: bool,
        since: &mut Option<Instant>,
    ) -> Result<Result<Option<Pass<'_>>, String>, RunError> {
        if let Some(pass) = self.gate.try_pass() {
            return Ok(Ok(Some(pass)));
        }
        self.read(execution, |db, e| db.wait_begins(e)).await?;
        self.admission.release();
        let entered = tokio::select! {
            entered = self.wait_for_place(execution, background, since) => entered.map(Some),
            wanted = self.user_waits(execution), if background => wanted.map(|()| Ok(None))?,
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
        background: bool,
        since: &mut Option<Instant>,
    ) -> Result<Pass<'_>, String> {
        loop {
            let text = match self.gate.refusal() {
                Some(reason) => {
                    let waited = since.map_or(0, |since| since.elapsed().as_secs() / 60);
                    let limit = self.patience.as_secs() / 60;
                    let next = self.gate.next_try().map_or(0, |left| left.as_secs() + 1);
                    format!(
                        "{WAITING}: {reason} (waited {waited} of {limit} min, next try within \
                         {next} s)"
                    )
                }
                None => format!("{WAITING} to be free"),
            };
            self.waiting(execution.run, Some(&text));
            let turn = self.gate.ready(self.patience, since).await?;
            if let Some(pass) = self.gate.pass(turn, background).await? {
                return Ok(pass);
            }
        }
    }

    async fn unless_silent<T>(
        &self,
        execution: &Execution,
        heard: &Mutex<Instant>,
        generating: impl Future<Output = T>,
    ) -> Result<T, ModelError> {
        let started = Instant::now();
        let model = &execution.config.model;
        let limit = match model {
            ModelSettings::OpenaiCompatible {
                streaming: false, ..
            } => self.silence * 5 / 2,
            _ => self.silence,
        };
        let note = self.silence / 12;
        let tick = note.min(self.stuck_after / 4);
        let mut noted = false;
        tokio::pin!(generating);
        loop {
            tokio::select! {
                answered = &mut generating => return Ok(answered),
                () = tokio::time::sleep(tick) => {}
            }
            if started.elapsed() >= self.stuck_after {
                let minutes = self.stuck_after.as_secs() / 60;
                return Err(ModelError::CutOff(format!(
                    "one reply ran for more than {minutes} minutes, so it was cut off; ask for \
                     smaller steps"
                )));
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
                return Err(ModelError::Interrupted(format!(
                    "no reply from the model server at {server} for {} seconds; check that it is \
                     running, or pick another model with /model",
                    quiet.as_secs()
                )));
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
        self.waiting(execution.run, Some("writing edge cases"));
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
            Err(error) => (error.to_string(), true),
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
        clock: &mut super::stuck::Clock,
    ) -> Result<Generated, RunError> {
        self.attach(execution).await?;
        let background = self.read(execution, |db, e| db.background(e)).await?;
        let mut broken = 0;
        let mut directly = false;
        let mut cuts = 0;
        let mut roomy = true;
        let mut blanks = 0;
        let mut refused_since = self.gate.taken_up(execution.run);
        let mut tight = u32::from(self.local_model && self.governor.pressure() > Pressure::Normal);
        loop {
            let tools = tools.clone();
            let invocation;
            let result = {
                let _pass = match self
                    .enter(execution, background, &mut refused_since)
                    .await?
                {
                    Ok(Some(pass)) => pass,
                    Ok(None) => {
                        if self.read(execution, |db, e| db.step_aside(e)).await? {
                            self.gate.set_aside(execution.run, refused_since);
                            return Ok(Generated::Ended);
                        }
                        self.admission.regain().await;
                        continue;
                    }
                    Err(reason) => return failed(reason),
                };
                let _tight = match self.local_model {
                    true => self.governor.local_inference().await,
                    false => None,
                };
                self.waiting(execution.run, self.gate.slow_note().as_deref());
                let reply = (cuts > 0 && roomy).then(|| roomier(&execution.config.model, cuts));
                let shape = Shape {
                    tight,
                    reply,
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
                let first = std::sync::OnceLock::new();
                let draft = |text: &str| {
                    *heard.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
                    if !text.is_empty() {
                        first.get_or_init(Instant::now);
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
                let answered = answered.unwrap_or_else(Err);
                match answered {
                    Ok(mut response) => {
                        self.gate.open();
                        response.tool_calls.truncate(MAX_CALLS_ACCEPTED);
                        let (context, _) = execution.config.model.token_limits();
                        response.usage = plausible(response.usage, context);
                        if let Some(first) = first.get().filter(|_| self.local_model) {
                            self.gate
                                .paced(response.usage.output_tokens, first.elapsed());
                        }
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
                Ok(response) => {
                    self.hub.end_reply(execution.run);
                    return Ok(Generated::Response(invocation, response));
                }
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
            if !matches!(
                error,
                ModelError::Transient { .. } | ModelError::Interrupted(_)
            ) {
                refused_since = None;
            }
            self.hub.publish(
                execution.run,
                Update::DraftDiscarded {
                    reason: reason.clone(),
                },
            );
            match error {
                ModelError::Transient { .. } => clock.restart(),
                ModelError::Interrupted(_)
                    if refused_since.get_or_insert_with(Instant::now).elapsed() < self.patience =>
                {
                    clock.restart();
                    broken = (broken + 1).min(MAX_PAUSES);
                    self.waiting(execution.run, Some(&format!("{WAITING}: {reason}")));
                    self.admission.rest(pause(broken, None)).await;
                }
                ModelError::Empty if blanks < MAX_BLANKS => {
                    blanks += 1;
                    self.admission.rest(pause(blanks, None)).await;
                }
                ModelError::ContextOverflow(_) if tight < MAX_TIGHTENING => tight += 1,
                ModelError::Terminal(_) if cuts > 0 && roomy => roomy = false,
                ModelError::CutOff(_) if cuts < MAX_CUTS => {
                    cuts += 1;
                    directly = true;
                }
                ModelError::Interrupted(_)
                | ModelError::Terminal(_)
                | ModelError::ContextOverflow(_)
                | ModelError::CutOff(_)
                | ModelError::Empty => return failed(reason),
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
             ask for smaller steps",
            request.max_output_tokens
        )));
    }
    if response.content.len() > MAX_ANSWER_BYTES {
        return Some(ModelError::Terminal("the answer is too large".to_owned()));
    }
    if said_nothing(response) {
        return Some(ModelError::Empty);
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

fn roomier(model: &ModelSettings, cuts: u32) -> u32 {
    let (window, reply) = model.token_limits();
    (reply << cuts).min(MOST_OUTPUT).min(window / 2).max(reply)
}

fn ask_for_less(request: &mut ModelRequest, appends: bool) {
    let text =
        "Your last reply was cut off at the reply limit, so none of it was used. Do less in \
                this reply: a few tool calls or a shorter answer, without repeating yourself. You \
                can go on in the next one."
            .to_owned();
    match request.messages.last_mut() {
        Some(last) if last.role == Role::User || !appends => {
            last.content.push_str("\n\n");
            last.content.push_str(&text);
        }
        _ => request.messages.push(Message::new(Role::User, text)),
    }
}
