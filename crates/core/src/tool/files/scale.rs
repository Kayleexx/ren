use super::*;

#[test]
#[ignore = "needs REN_SEARCH_ROOT"]
fn search_a_large_workspace() -> Result<(), String> {
    let Some(root) = std::env::var_os("REN_SEARCH_ROOT") else {
        return Err("set REN_SEARCH_ROOT".to_owned());
    };
    let sandbox = Sandbox::new(PathBuf::from(root), PathBuf::from("/nonexistent"));
    for query in [
        "the_needle_is_here",
        "absent_word_entirely",
        "config server",
    ] {
        let started = Instant::now();
        let found = sandbox.search(query, ".")?;
        let searched = started.elapsed();
        let started = Instant::now();
        let hits = sandbox.find(query, true).len();
        println!(
            "{query:<22} search_files {searched:>9.2?} {:>3} lines | ctrl+k {:>9.2?} {hits} hits | {}",
            found.lines().count(),
            started.elapsed(),
            found
                .lines()
                .last()
                .unwrap_or_default()
                .chars()
                .take(70)
                .collect::<String>()
        );
    }
    Ok(())
}
