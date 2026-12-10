use super::*;

fn report_of(ren: &Ren, run: &str) -> TestResult<Value> {
    Ok(ren.json(&["inspect", run, "--json"])?["report"].take())
}

fn read_step<'a>(report: &'a Value, file: &str) -> Option<&'a Value> {
    report["steps"].as_array()?.iter().find(|step| {
        step["label"]
            .as_str()
            .is_some_and(|label| label.contains(file))
    })
}

#[test]
#[ignore = "needs a local model server with the model named in REN_REAL_MODEL"]
fn a_real_model_repairs_the_step_that_read_a_changed_file() -> TestResult {
    let model = std::env::var("REN_REAL_MODEL")?;
    let ren = Ren::new()?;
    ren.ok(&["settings", "--model", &model])?;
    ren.ok(&["memory", "learning", "off"])?;
    let prompt = "Call read_file on team.txt. After you have its content, call read_file on \
                  release.txt. Then write release notes of about 300 words. The first sentence \
                  must give the team name and the release codename exactly as the files say.";
    for attempt in 1..=4 {
        fs::write(ren.work().join("team.txt"), "The team name is Falcon.\n")?;
        fs::write(
            ren.work().join("release.txt"),
            "The release codename is AMBER.\n",
        )?;
        let agent = format!("tester{attempt}");
        ren.ok(&["new", &agent, "Writes release notes."])?;
        let run = ren
            .ok(&["run", &agent, prompt, "--detach"])?
            .trim()
            .to_owned();
        let deadline = Instant::now() + Duration::from_secs(600);
        let finished = |report: &Value| {
            ["completed", "failed", "cancelled"]
                .iter()
                .any(|s| report["run"]["status"] == *s)
        };
        let mut changed = false;
        let report = loop {
            let report = report_of(&ren, &run)?;
            let was_read =
                read_step(&report, "release.txt").is_some_and(|step| step["status"] == "succeeded");
            if !changed && was_read && !finished(&report) {
                fs::write(
                    ren.work().join("release.txt"),
                    "The release codename is COBALT.\n",
                )?;
                changed = true;
            }
            if finished(&report) {
                break report;
            }
            assert!(Instant::now() < deadline, "no result: {report}");
            thread::sleep(Duration::from_millis(50));
        };
        if !changed {
            println!("attempt {attempt}: the model did not leave a window after reading: {report}");
            continue;
        }
        println!("attempt {attempt}: {report:#}");
        assert_eq!(report["run"]["status"], "completed");
        let answer = report["run"]["result"]
            .as_str()
            .ok_or("no result")?
            .to_uppercase();
        assert!(answer.contains("COBALT"), "{answer}");
        assert!(
            !answer.contains("AMBER"),
            "a stale answer was accepted: {answer}"
        );
        let repair = &report["repairs"][0];
        let acted = |file: &str| {
            repair["steps"].as_array().and_then(|steps| {
                steps
                    .iter()
                    .find(|s| s["label"].as_str().is_some_and(|l| l.contains(file)))
                    .and_then(|s| s["action"].as_str())
            })
        };
        assert_ne!(acted("release.txt"), Some("kept"), "{repair:#}");
        println!(
            "team.txt: {:?}, release.txt: {:?}",
            acted("team.txt"),
            acted("release.txt")
        );
        return Ok(());
    }
    Err("the model never produced the tool call and window the check needs".into())
}
