use super::*;
use protocol::{ConnectionQuery, ConnectionsView};

impl Client {
    async fn fact(&self, text: &str) -> TestResult {
        self.call(Request::Remember {
            workspace: self.workspace,
            draft: MemoryDraft {
                content: text.to_owned(),
                kind: MemoryKind::Fact,
                urgency: Urgency::Knowledge,
                owner: Some(AgentName::main()),
                topics: Vec::new(),
            },
        })
        .await?;
        Ok(())
    }

    async fn team(&self) -> TestResult<ConnectionsView> {
        let request = Request::Connections {
            workspace: self.workspace,
            agent: AgentName::main(),
            query: ConnectionQuery {
                entity: Some("team".to_owned()),
                ..ConnectionQuery::default()
            },
        };
        match self.call(request).await? {
            Response::Connections(view) => Ok(*view),
            other => Err(format!("{other:?}").into()),
        }
    }

    async fn indexed(&self) -> TestResult {
        timeout(Duration::from_secs(20), async {
            while self.team().await?.lagging {
                sleep(Duration::from_millis(200)).await;
            }
            TestResult::Ok(())
        })
        .await??;
        Ok(())
    }
}

#[tokio::test]
async fn facts_are_indexed_on_a_constrained_machine() -> TestResult {
    let fixture = Fixture::new(Machine::with(4, 3 * GIB / 2), json!([]))?;
    let client = fixture.start().await?;
    client.fact("graph: team | uses | marlin").await?;
    client.indexed().await?;
    assert_eq!(client.team().await?.claims.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_critical_machine_says_the_index_is_behind() -> TestResult {
    let fixture = Fixture::new(Machine::with(4, 600 << 20), json!([]))?;
    let client = fixture.start().await?;
    client.fact("graph: team | uses | marlin").await?;
    sleep(Duration::from_secs(4)).await;
    assert!(client.team().await?.lagging);
    Ok(())
}

#[tokio::test]
async fn steady_writes_do_not_put_indexing_off_for_ever() -> TestResult {
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), json!([]))?;
    let client = fixture.start().await?;
    client.fact("graph: team | uses | marlin").await?;
    timeout(Duration::from_secs(30), async {
        let mut number = 0;
        while client.team().await?.claims.is_empty() {
            number += 1;
            client.fact(&format!("note {number}")).await?;
            sleep(Duration::from_millis(500)).await;
        }
        TestResult::Ok(())
    })
    .await??;
    Ok(())
}
