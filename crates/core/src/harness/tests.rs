use super::*;

#[test]
fn the_delegate_tool_stays_small_however_many_agents_there_are()
-> Result<(), Box<dyn std::error::Error>> {
    let agents = |count: usize| {
        (0..count)
            .map(|n| AgentName::try_from(format!("agent{n}")))
            .collect::<Result<Vec<_>, _>>()
    };
    let few = spec(Tool::Delegate, &agents(3)?, false).parameters;
    assert_eq!(
        few["properties"]["agent"]["enum"],
        serde_json::json!(["agent0", "agent1", "agent2"])
    );
    let many = spec(Tool::Delegate, &agents(1_000)?, false).parameters;
    assert!(
        many["properties"]["agent"]["enum"].is_null(),
        "any agent may still be named"
    );
    let grown = many.to_string().len() - few.to_string().len();
    assert!(grown < 600, "{grown}");
    Ok(())
}
