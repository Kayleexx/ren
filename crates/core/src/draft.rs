use crate::{
    storage::{Draft, DraftStep, Drafted, Permit, StorageError, Store, Why},
    tool::{OPEN, Sandbox, Standing, temporary},
};
use protocol::{DraftFile, DraftState, FileChange, LeftView, RunId, UndoView};
use std::{collections::BTreeSet, path::Path};

const TOGETHER: &str = "it moves together with a file that cannot change";
pub(crate) const QUOTA: u64 = 500 * 1024 * 1024;
const SHOWN_FILE: usize = 1024 * 1024;
const SHOWN_ALL: usize = 64 * 1024 * 1024;
const DIFFED: usize = 16 * 1024 * 1024;

pub(crate) struct Plan {
    pub files: Vec<DraftFile>,
    pub steps: Vec<DraftStep>,
    pub busy: Vec<LeftView>,
    pub blocked: bool,
}

impl Plan {
    pub(crate) fn conflicts(&self) -> Vec<LeftView> {
        self.files
            .iter()
            .filter_map(|file| {
                Some(LeftView {
                    path: file.path.clone(),
                    why: file.conflict.clone()?,
                })
            })
            .collect()
    }
}

pub(crate) fn plan(sandbox: &Sandbox, files: &[Drafted]) -> Plan {
    let mut plan = Plan {
        files: Vec::new(),
        steps: Vec::new(),
        busy: Vec::new(),
        blocked: false,
    };
    for file in files {
        if file.base == file.content && file.left.is_empty() {
            continue;
        }
        let (diff, added, removed) = diff(file.base.as_deref(), file.content.as_deref());
        let mut shown = DraftFile {
            path: file.path.clone(),
            change: match (&file.base, &file.content) {
                (None, _) => FileChange::Added,
                (_, None) => FileChange::Deleted,
                _ => FileChange::Modified,
            },
            added,
            removed,
            diff,
            risk: file.risk.clone(),
            merged: false,
            conflict: None,
        };
        for (by, mine) in &file.left {
            let said = format!("a change by @{by} clashed and was left out");
            shown.risk = Some(match shown.risk.take() {
                Some(risk) => format!("{risk}; {said}"),
                None => said,
            });
            let left = match mine {
                Some(mine) => self::diff(file.content.as_deref(), Some(mine)).0,
                None => "deletes this file".to_owned(),
            };
            shown
                .diff
                .push_str(&format!("\nleft out, by @{by}:\n{left}"));
        }
        if file.base == file.content {
            shown.change = FileChange::Modified;
            plan.files.push(shown);
            continue;
        }
        match sandbox.disk(&file.path) {
            Ok(disk) if disk == file.content => {}
            Ok(disk) => match becomes(file, disk.as_deref()) {
                Ok((put, merged)) => {
                    shown.merged = merged;
                    if disk.is_some() && sandbox.open_elsewhere(&file.path) {
                        plan.busy.push(LeftView {
                            path: file.path.clone(),
                            why: format!("{OPEN}; close it and apply again"),
                        });
                    }
                    if let Some(why) = sandbox.blocked(&file.path) {
                        shown.conflict = Some(why);
                        plan.blocked = true;
                    }
                    let mode = sources(files, &file.path)
                        .into_iter()
                        .find_map(|path| sandbox.mode(path));
                    plan.steps.push(DraftStep {
                        path: file.path.clone(),
                        was: disk,
                        put,
                        mode,
                    });
                }
                Err(why) => shown.conflict = Some(why),
            },
            Err(why) => shown.conflict = Some(why),
        }
        plan.files.push(shown);
    }
    let blocked: Vec<&str> = plan
        .files
        .iter()
        .filter(|shown| shown.conflict.is_some())
        .map(|shown| shown.path.as_str())
        .collect();
    plan.steps
        .retain(|step| !blocked.contains(&step.path.as_str()));
    keep_moves_whole(&mut plan, files);
    let room = SHOWN_FILE.min(SHOWN_ALL / plan.files.len().max(1));
    for shown in &mut plan.files {
        cut(&mut shown.diff, room);
    }
    plan
}

fn cut(diff: &mut String, room: usize) {
    if diff.len() <= room + 200 {
        return;
    }
    let mut at = room;
    while !diff.is_char_boundary(at) {
        at -= 1;
    }
    let total = diff.len();
    diff.truncate(at);
    diff.push_str(&format!(
        "\n[only the first {} KiB of this diff are shown, of {} KiB]\n",
        at / 1024,
        total / 1024
    ));
}

fn keep_moves_whole(plan: &mut Plan, files: &[Drafted]) {
    let mut stay: BTreeSet<&str> = files
        .iter()
        .map(|file| file.path.as_str())
        .filter(|path| {
            let shown = plan.files.iter().find(|shown| shown.path == *path);
            shown.is_some_and(|shown| shown.conflict.is_some())
        })
        .collect();
    let mut grew = !stay.is_empty();
    while grew {
        grew = false;
        for file in files {
            if let Some(from) = &file.from
                && stay.contains(file.path.as_str()) != stay.contains(from.as_str())
            {
                stay.extend([file.path.as_str(), from.as_str()]);
                grew = true;
            }
        }
    }
    for shown in &mut plan.files {
        if shown.conflict.is_none() && stay.contains(shown.path.as_str()) {
            shown.conflict = Some(TOGETHER.to_owned());
        }
    }
    plan.steps.retain(|step| !stay.contains(step.path.as_str()));
}

fn sources<'a>(files: &'a [Drafted], path: &'a str) -> Vec<&'a str> {
    let mut found = vec![path];
    let mut at = path;
    while let Some(from) = files
        .iter()
        .find(|file| file.path == at)
        .and_then(|file| file.from.as_deref())
        && !found.contains(&from)
    {
        found.push(from);
        at = from;
    }
    found
}

pub(crate) fn binary(bytes: &[u8]) -> bool {
    bytes.contains(&0)
}

fn becomes(file: &Drafted, disk: Option<&[u8]>) -> Result<(Option<Vec<u8>>, bool), String> {
    if disk == file.base.as_deref() {
        return Ok((file.content.clone(), false));
    }
    match (file.base.as_deref(), disk, file.content.as_deref()) {
        (Some(base), Some(disk), Some(content))
            if [base, disk, content].into_iter().any(binary) =>
        {
            Err("you changed it, and it is not text, so the two cannot be joined".to_owned())
        }
        (Some(base), Some(disk), Some(content)) => diffy::merge_bytes(base, content, disk)
            .map(|merged| (Some(merged), true))
            .map_err(|marked| {
                let line = marked
                    .split(|byte| *byte == b'\n')
                    .position(|line| line.starts_with(b"<<<<<<<"));
                format!(
                    "you and the task both changed line {}",
                    line.unwrap_or(0) + 1
                )
            }),
        (None, ..) => Err("a file with this name exists now".to_owned()),
        (_, None, _) => Err("you deleted it after the task changed it".to_owned()),
        (_, _, None) => Err("you changed it, and the task deletes it".to_owned()),
    }
}

pub(crate) fn only_its_own(wrote: &[u8], before: &[u8], disk: &[u8]) -> Option<Vec<u8>> {
    let text = |bytes: &[u8]| !binary(bytes) && std::str::from_utf8(bytes).is_ok();
    if ![wrote, before, disk].into_iter().all(text) {
        return None;
    }
    diffy::merge_bytes(wrote, before, disk)
        .ok()
        .filter(|kept| kept != disk)
}

pub(crate) fn diff(base: Option<&[u8]>, content: Option<&[u8]>) -> (String, u32, u32) {
    let (base, content) = (base.unwrap_or_default(), content.unwrap_or_default());
    let (Ok(base), Ok(content)) = (std::str::from_utf8(base), std::str::from_utf8(content)) else {
        return ("(not text)\n".to_owned(), 0, 0);
    };
    if base.len() + content.len() > DIFFED {
        let lines = |text: &str| u32::try_from(text.lines().count()).unwrap_or(u32::MAX);
        let why = "(too large to show line by line)\n".to_owned();
        return (why, lines(content), lines(base));
    }
    let patch = diffy::create_patch(base, content);
    let (mut out, mut added, mut removed) = (String::new(), 0, 0);
    for (place, hunk) in patch.hunks().iter().enumerate() {
        if place > 0 {
            out.push_str("\u{2026}\n");
        }
        for line in hunk.lines() {
            let (mark, text) = match line {
                diffy::Line::Context(text) => (' ', text),
                diffy::Line::Delete(text) => {
                    removed += 1;
                    ('-', text)
                }
                diffy::Line::Insert(text) => {
                    added += 1;
                    ('+', text)
                }
            };
            out.push(mark);
            out.push_str(text);
            if !text.ends_with('\n') {
                out.push_str("\n\\ no newline at end of file\n");
            }
        }
    }
    let mut out = crate::tool::hidden(&out);
    cut(&mut out, SHOWN_FILE);
    (out, added, removed)
}

fn spare(draft: &str, place: usize) -> String {
    temporary(&format!("{draft}-{place}"))
}

fn step(sandbox: &Sandbox, permit: Permit, file: &Drafted, temporary: &str) -> Result<(), String> {
    let (was, put) = (file.was.as_deref(), file.put.as_deref());
    let mode = file.mode;
    match sandbox.standing_of(permit, &file.path, was, put, temporary)? {
        Standing::After => Ok(()),
        Standing::Before => sandbox.transfer(permit, &file.path, was, put, mode, temporary),
        Standing::Changed | Standing::Unknown => {
            Err("it was changed at the same moment".to_owned())
        }
    }
}

pub(crate) async fn settle(
    store: &Store,
    data_dir: &Path,
    run: RunId,
    bypass: bool,
) -> Result<(), StorageError> {
    let found = store
        .call(move |db| {
            let Some(run) = db.answers_for(run)? else {
                return Ok(None);
            };
            let draft = db.draft_of(run)?;
            let Some(draft) = draft.filter(|draft| draft.state == DraftState::Open) else {
                return Ok(None);
            };
            let files = db.draft_files(&draft.id)?;
            let applies = !draft.held && db.applies_itself(run, bypass)?;
            Ok(Some((run, draft, files, applies)))
        })
        .await?;
    let Some((run, draft, files, applies)) = found else {
        return Ok(());
    };
    if files
        .iter()
        .all(|file| file.base == file.content && file.left.is_empty())
    {
        let id = draft.id.clone();
        return store.call(move |db| db.drop_draft(&id)).await;
    }
    if applies {
        let sandbox = Sandbox::new(draft.root.clone(), data_dir.to_owned());
        let planned = tokio::task::spawn_blocking(move || plan(&sandbox, &files))
            .await
            .map_err(|_| StorageError::Closed)?;
        if planned.busy.is_empty()
            && planned
                .files
                .iter()
                .all(|file| file.conflict.is_none() && !file.merged)
        {
            let (id, steps) = (draft.id.clone(), planned.steps);
            let why = Why::Automatic { run, bypass };
            if let Some(permit) = store.call(move |db| db.journal(&id, &steps, why)).await? {
                carry(store, data_dir, draft, permit, false).await?;
                return Ok(());
            }
        }
    }
    let id = draft.id;
    store.call(move |db| db.hold_draft(&id)).await
}

pub(crate) async fn carry(
    store: &Store,
    data_dir: &Path,
    draft: Draft,
    permit: Permit,
    recovering: bool,
) -> Result<UndoView, StorageError> {
    let id = draft.id.clone();
    let undoing = draft.undoing || draft.state == DraftState::Applied;
    let files = store.call(move |db| db.draft_files(&id)).await?;
    let mut view = UndoView::default();
    let chains = files.clone();
    let held_with = |path: &str| -> Vec<String> {
        sources(&chains, path)
            .into_iter()
            .map(str::to_owned)
            .collect()
    };
    let mut stay: BTreeSet<String> = files
        .iter()
        .filter(|file| file.step.as_deref() == Some("left"))
        .flat_map(|file| held_with(&file.path))
        .collect();
    let mut ordered: Vec<(usize, Drafted)> = files.into_iter().enumerate().collect();
    ordered.sort_by_key(|(_, file)| file.put.is_none());
    for (place, file) in ordered {
        match file.step.as_deref() {
            Some("done") => view.undone.push(file.path),
            Some("left") => view.left.push(LeftView {
                path: file.path,
                why: UNWRITTEN.to_owned(),
            }),
            Some("pending") => {
                let sandbox = Sandbox::new(draft.root.clone(), data_dir.to_owned());
                let temporary = spare(&draft.id, place);
                let (path, from) = (file.path.clone(), file.from.clone());
                let held = file.put.is_none()
                    && (stay.contains(&path) || from.as_ref().is_some_and(|p| stay.contains(p)));
                let done = if held {
                    Err(TOGETHER.to_owned())
                } else {
                    tokio::task::spawn_blocking(move || step(&sandbox, permit, &file, &temporary))
                        .await
                        .map_err(|_| StorageError::Closed)?
                };
                if done.is_err() {
                    stay.extend(held_with(&path));
                }
                let (id, moved) = (draft.id.clone(), path.clone());
                let succeeded = done.is_ok();
                store
                    .call(move |db| db.stepped(&id, &moved, succeeded))
                    .await?;
                match done {
                    Ok(()) => view.undone.push(path),
                    Err(why) if undoing && why != OPEN => view.left.push(LeftView {
                        path,
                        why: crate::tool::CHANGED_SINCE.to_owned(),
                    }),
                    Err(why) => view.left.push(LeftView { path, why }),
                }
            }
            _ => {}
        }
    }
    view.undone.sort();
    view.left.sort_by(|a, b| a.path.cmp(&b.path));
    let id = draft.id;
    let told = recovering.then(|| interrupted(undoing, &view));
    store
        .call(move |db| db.finish_journal(&id, told.as_deref()))
        .await?;
    Ok(view)
}

const UNWRITTEN: &str = "it could not be written";
const NAMED: usize = 3;

fn interrupted(undoing: bool, view: &UndoView) -> String {
    let (doing, done) = if undoing {
        ("undoing", "back as before")
    } else {
        ("applying", "written")
    };
    let mut told = format!(
        "Ren stopped while {doing} and finished when it started again. Files {done}: {}.",
        view.undone.len()
    );
    if !view.left.is_empty() {
        let mut named: Vec<String> = view
            .left
            .iter()
            .take(NAMED)
            .map(|left| format!("{} ({})", left.path, left.why))
            .collect();
        if view.left.len() > NAMED {
            named.push(format!("{} more", view.left.len() - NAMED));
        }
        told.push_str(&format!(" Left as they are: {}.", named.join(", ")));
    }
    told
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drafted(base: Option<&str>, content: Option<&str>) -> Drafted {
        let bytes = |text: Option<&str>| text.map(|text| text.as_bytes().to_vec());
        Drafted {
            left: Vec::new(),
            path: "a.txt".to_owned(),
            base: bytes(base),
            content: bytes(content),
            risk: None,
            was: None,
            put: None,
            step: None,
            from: None,
            mode: None,
        }
    }

    #[test]
    fn a_missing_last_newline_is_shown() {
        let (diff, ..) = diff(Some(b"main()"), Some(b"main()\n"));
        assert_eq!(diff, "-main()\n\\ no newline at end of file\n+main()\n");
    }

    #[test]
    fn changes_in_different_places_merge_and_the_same_line_does_not() {
        let base = "one\ntwo\nthree\nfour\nfive\n";
        let mine = "ONE\ntwo\nthree\nfour\nfive\n";
        let file = drafted(Some(base), Some(mine));
        let theirs = "one\ntwo\nthree\nfour\nFIVE\n";
        let (put, merged) = becomes(&file, Some(theirs.as_bytes())).unwrap_or_default();
        assert!(merged);
        assert_eq!(put.as_deref(), Some(&b"ONE\ntwo\nthree\nfour\nFIVE\n"[..]));
        let clash = becomes(&file, Some(b"uno\ntwo\nthree\nfour\nfive\n"));
        assert_eq!(
            clash.err().as_deref(),
            Some("you and the task both changed line 1")
        );
        assert!(becomes(&file, None).is_err());
        assert!(becomes(&drafted(Some(base), None), Some(theirs.as_bytes())).is_err());
    }

    #[test]
    fn a_file_that_is_not_text_is_never_merged() {
        let file = drafted(Some("a\0\nb\nc\nd\n"), Some("A\0\nb\nc\nd\n"));
        assert!(becomes(&file, Some(b"a\0\nb\nc\nD\n")).is_err());
    }

    #[test]
    fn text_in_an_older_encoding_is_still_merged() {
        let file = drafted(Some("a\nb\nc\nd\n"), Some("A\nb\nc\nd\n"));
        let theirs = b"a\nb\nc\ncaf\xe9\n";
        let (put, merged) = becomes(&file, Some(theirs)).unwrap_or_default();
        assert!(merged);
        assert_eq!(put.as_deref(), Some(&b"A\nb\nc\ncaf\xe9\n"[..]));
    }

    #[test]
    fn a_review_of_two_thousand_files_opens_within_a_second()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let project = temp.path().join("project");
        std::fs::create_dir(&project)?;
        let text: String = (0..100)
            .map(|n| format!("line {n} of the file\n"))
            .collect();
        let mut files = Vec::new();
        for n in 0..2000 {
            std::fs::write(project.join(format!("f{n}.txt")), &text)?;
            let mut file = drafted(Some(&text), Some(&text.replace("line 50 ", "row 50 ")));
            file.path = format!("f{n}.txt");
            files.push(file);
        }
        let sandbox = Sandbox::new(project, temp.path().join("data"));
        let started = std::time::Instant::now();
        let planned = plan(&sandbox, &files);
        let took = started.elapsed();
        assert_eq!(planned.steps.len(), 2000);
        assert!(took < std::time::Duration::from_secs(1), "{took:?}");
        Ok(())
    }
}
