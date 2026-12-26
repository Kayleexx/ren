use protocol::{MessageView, Role, RunId, state::RunState};
use runtime::id::{IdSource, SystemIds};

const QUESTION: &str = "how long do we wait for the storage server?";

const LOOKED: [&str; 2] = [
    r#"search_files {"query":"timeout"}"#,
    r#"read_file {"path":"storage.toml"}"#,
];

const ANSWER: &str = "\
**This is a prepared example.** No model ran, and nothing was read or saved.

We wait 30 seconds. `storage.toml` says:

```toml
timeout_seconds = 30
```

With a model, main would:

- read the files in this folder, and ask you before changing one
- remember what you tell it, and show you what it remembers
- tell you later if the line it quoted has changed

This was only an example. Choose a model with `/model` to ask your own question.";

pub(super) fn conversation() -> Vec<MessageView> {
    let run = RunId::new(SystemIds.next_uuid());
    let said = |role, content: &str, tools: &[&str]| MessageView {
        run,
        run_status: RunState::Completed,
        role,
        content: content.to_owned(),
        tools: tools.iter().map(|tool| (*tool).to_owned()).collect(),
        failed: Vec::new(),
        unfinished: Vec::new(),
        incomplete: false,
        report: None,
    };
    vec![
        said(Role::User, QUESTION, &[]),
        said(Role::Assistant, "", &LOOKED),
        said(Role::Assistant, ANSWER, &[]),
    ]
}
