use protocol::{AgentName, AgentView};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Intent<'a> {
    Nothing,
    Action(&'a str),
    Send(&'a str),
    Switch(AgentName),
    SendTo(AgentName, &'a str),
    Delegate(AgentName, &'a str),
    Now(&'a str),
    UnknownAgent(&'a str),
}

pub(super) fn read<'a>(
    text: &'a str,
    command: bool,
    helper: Option<&AgentName>,
    agents: &[AgentView],
) -> Intent<'a> {
    if command && let Some(line) = text.strip_prefix('/') {
        return match split(line).0 {
            "continue" => Intent::Send(text),
            _ => action(line, agents),
        };
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Intent::Nothing;
    }
    let (first, rest) = split(trimmed);
    let named = first.strip_prefix('@').filter(|name| !is_file(name));
    if let Some(name) = named
        && rest.is_empty()
        && let Some(agent) = find(agents, name)
    {
        return Intent::Switch(agent);
    }
    if let Some(helper) = helper {
        return Intent::Delegate(helper.clone(), trimmed);
    }
    if let Some(literal) = text
        .strip_prefix('\\')
        .filter(|rest| rest.starts_with(['@', '/', '?']))
    {
        return Intent::Send(literal);
    }
    match named {
        None => Intent::Send(text),
        Some(name) => match find(agents, name) {
            Some(agent) => Intent::SendTo(agent, rest),
            None => Intent::UnknownAgent(name),
        },
    }
}

fn action<'a>(line: &'a str, agents: &[AgentView]) -> Intent<'a> {
    let (word, rest) = split(line);
    if word == "now" && !rest.is_empty() {
        return Intent::Now(rest);
    }
    if word != "ask" || rest.is_empty() {
        return Intent::Action(line);
    }
    let (name, task) = split(rest);
    let name = name.strip_prefix('@').unwrap_or(name);
    match find(agents, name) {
        None => Intent::UnknownAgent(name),
        Some(_) if task.is_empty() => Intent::Action(line),
        Some(helper) => Intent::Delegate(helper, task),
    }
}

pub(super) fn sizable(text: &str) -> bool {
    let steps = text
        .lines()
        .filter(|line| {
            let line = line.trim_start();
            line.starts_with(['-', '*', '•'])
                || line.split_once(['.', ')']).is_some_and(|(n, _)| {
                    !n.is_empty() && n.len() <= 2 && n.bytes().all(|b| b.is_ascii_digit())
                })
        })
        .count();
    !text.starts_with('/') && (steps >= 3 || text.chars().count() >= 600)
}

fn split(text: &str) -> (&str, &str) {
    text.split_once(char::is_whitespace)
        .map_or((text, ""), |(first, rest)| (first, rest.trim()))
}

fn is_file(name: &str) -> bool {
    name.trim_end_matches('.').contains(['.', '/', '#'])
}

pub(super) fn find(agents: &[AgentView], name: &str) -> Option<AgentName> {
    let name = name.trim_end_matches([',', ':', ';', '.', '!', '?']);
    agents
        .iter()
        .find(|agent| agent.name.as_str().eq_ignore_ascii_case(name))
        .map(|agent| agent.name.clone())
}

#[cfg(test)]
mod tests {
    use super::{Intent, read};
    use protocol::{AgentId, AgentName, AgentView, Avatar, state::AgentState};

    #[test]
    fn every_form_of_input_has_one_meaning() -> Result<(), &'static str> {
        let mut agents = Vec::new();
        for name in ["main", "ma", "sora"] {
            agents.push(AgentView {
                edits: protocol::Permission::Ask,
                bypassed: false,
                price: protocol::Price::Unknown,
                model: None,
                id: AgentId::new(Default::default()),
                name: AgentName::try_from(name.to_owned())?,
                purpose: "x".into(),
                status: AgentState::Ready,
                avatar: Avatar::default(),
                version: 1,
            });
        }
        let [main, ma, sora] = [0, 1, 2].map(|n| agents[n].name.clone());
        let plain = |text| read(text, false, None, &agents);
        let command = |text| read(text, true, None, &agents);
        for (text, expected) in [
            ("", Intent::Nothing),
            ("  \n ", Intent::Nothing),
            ("hello", Intent::Send("hello")),
            ("@main", Intent::Switch(main.clone())),
            ("  @MAIN \n", Intent::Switch(main.clone())),
            ("@ma", Intent::Switch(ma.clone())),
            ("@sora.", Intent::Switch(sora.clone())),
            ("@sora go on", Intent::SendTo(sora.clone(), "go on")),
            ("@sora,\ngo on", Intent::SendTo(sora.clone(), "go on")),
            ("@so", Intent::UnknownAgent("so")),
            ("@", Intent::UnknownAgent("")),
            ("@@main", Intent::UnknownAgent("@main")),
            ("@zoë hi", Intent::UnknownAgent("zoë")),
            ("@Cargo.toml why", Intent::Send("@Cargo.toml why")),
            ("@./sora why", Intent::Send("@./sora why")),
            ("@src/main.rs#1-3", Intent::Send("@src/main.rs#1-3")),
            ("ask @sora later", Intent::Send("ask @sora later")),
            ("\\@sora hi", Intent::Send("@sora hi")),
            ("/ask @sora x", Intent::Send("/ask @sora x")),
        ] {
            assert_eq!(plain(text), expected, "{text:?}");
        }
        for (text, expected) in [
            (
                "/ask @sora read Cargo.toml",
                Intent::Delegate(sora.clone(), "read Cargo.toml"),
            ),
            ("/ask sora a\nb", Intent::Delegate(sora.clone(), "a\nb")),
            ("/ask @sora", Intent::Action("ask @sora")),
            ("/ask", Intent::Action("ask")),
            ("/continue", Intent::Send("/continue")),
            ("/ask @nobody x", Intent::UnknownAgent("nobody")),
            ("/new kai notes", Intent::Action("new kai notes")),
        ] {
            assert_eq!(command(text), expected, "{text:?}");
        }
        let helped = |text| read(text, false, Some(&sora), &agents);
        assert_eq!(
            helped("@main is wrong"),
            Intent::Delegate(sora.clone(), "@main is wrong")
        );
        assert_eq!(helped("@main"), Intent::Switch(main));
        assert_eq!(helped(" "), Intent::Nothing);
        Ok(())
    }

    #[test]
    fn only_requests_with_several_steps_or_much_text_suggest_an_objective() {
        use super::sizable;
        assert!(!sizable("what is in Cargo.toml?"));
        assert!(sizable(
            "audit the crate:\n1. list modules\n2. read each\n3. report"
        ));
        assert!(sizable("- a\n- b\n- c"));
        assert!(!sizable("in 2.5 seconds\n3. maybe"));
        assert!(sizable(&"x ".repeat(400)));
        assert!(!sizable("/goal - a\n- b\n- c"));
    }
}
