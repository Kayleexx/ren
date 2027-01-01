use super::*;

#[test]
fn recorded_hosted_replies_still_end_the_same_way() -> TestResult {
    for (name, text) in [
        ("rename", include_str!("replay/rename.json")),
        ("old-failure", include_str!("replay/old-failure.json")),
        ("cut-short", include_str!("replay/cut-short.json")),
    ] {
        let case: Value = serde_json::from_str(text)?;
        let ren = Ren::new()?;
        for (path, content) in case["files"].as_object().ok_or("files")? {
            let file = ren.work().join(path);
            fs::create_dir_all(file.parent().ok_or("folder")?)?;
            fs::write(file, content.as_str().ok_or("content")?)?;
        }
        let replies = case["replies"].as_array().ok_or("replies")?;
        let script: Vec<Value> = replies
            .iter()
            .map(|reply| json!({ "times": 1, "reply": { "response": reply } }))
            .collect();
        let path = ren.temp.path().join("script.json");
        fs::write(&path, serde_json::to_string(&script)?)?;
        let path = path.to_str().ok_or("path")?;
        ren.ok(&["settings", "--script", path, "--no-verify"])?;
        let task = case["task"].as_str().ok_or("task")?;
        let output = ren.command(&["--json", "run", "main", task]).output()?;
        let run = serde_json::from_slice::<Value>(&output.stdout)?["run"].take();
        let said = run["check"]["said"].as_str().unwrap_or_default();
        let mut files = run["files"].as_array().cloned().unwrap_or_default();
        files.sort_by_key(Value::to_string);
        let got = json!({
            "status": run["status"],
            "result": run["check"]["result"],
            "said": said.split(" · ").next(),
            "draft": run["draft"],
            "files": files,
        });
        for (key, value) in got.as_object().ok_or("outcome")? {
            assert_eq!(value, &case["expected"][key], "{name} {key}: {run}");
        }
    }
    Ok(())
}
