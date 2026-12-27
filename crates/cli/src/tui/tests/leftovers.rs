use super::*;
use crate::client::missing;
use protocol::Erased;
use runtime::storage::backup::{Damage, Missing};

#[test]
fn a_delete_that_left_something_in_the_backups_says_so() -> TestResult {
    let mut app = app()?;
    let run = protocol::RunId::new(uuid::Uuid::from_u128(7));
    let gone = |left: Option<&str>| Erased {
        notes: 1,
        left: left.map(str::to_owned),
    };
    app.update(Msg::Deleted(run, Ok(gone(None))));
    assert_eq!(
        app.notice.as_deref(),
        Some("deleted, with 1 note that came only from it")
    );
    app.update(Msg::Deleted(run, Ok(gone(Some("the disk is almost full")))));
    let said = app.notice.clone().unwrap_or_default();
    assert_eq!(
        said,
        "deleted, but Ren's older backups still have it. Ren will try again (the disk is almost full)"
    );
    Ok(())
}

#[test]
fn a_restore_says_what_would_be_lost() {
    let say = |found: Option<(usize, usize, usize)>| {
        missing(&Damage {
            why: String::new(),
            copy: None,
            missing: found.map(|(tasks, notes, older)| Missing {
                tasks,
                notes,
                older,
            }),
        })
    };
    assert_eq!(
        say(Some((2, 1, 1))),
        "You would lose 2 newer tasks, 1 newer note and the latest progress of 1 task, \
         as far as Ren can still read."
    );
    assert_eq!(
        say(Some((1, 0, 0))),
        "You would lose 1 newer task, as far as Ren can still read."
    );
    assert!(say(Some((0, 0, 0))).contains("no newer tasks or notes"));
    assert!(say(None).contains("too broken to say how much"));
}
