use super::*;

impl Database {
    pub fn wanted_checks(
        &mut self,
        execution: &Execution,
    ) -> Result<Vec<(String, String, String)>, StorageError> {
        self.write(|tx| {
            if !super::coordinator(tx, execution.run)? {
                return Ok(Vec::new());
            }
            let mut statement = tx.prepare_cached(
                "SELECT o.arguments_json FROM tool_operations o JOIN tasks t ON t.id = o.task_id
                 WHERE t.run_id = ?1 AND o.tool = 'progress' AND o.status = 'succeeded'
                   AND o.superseded = 0 ORDER BY o.rowid",
            )?;
            let mut wanted = BTreeMap::new();
            for arguments in
                statement.query_map([execution.run.to_string()], |row| row.get::<_, String>(0))?
            {
                let Ok(arguments) = serde_json::from_str(&arguments?) else {
                    continue;
                };
                for update in updates(&arguments).unwrap_or_default() {
                    if let Some(check) = update.check {
                        wanted.insert(update.id.trim().to_owned(), (check.path, check.contains));
                    }
                }
            }
            let kept = requirements(tx, execution.run)?;
            Ok(wanted
                .into_iter()
                .filter(|(id, _)| kept.iter().any(|r| r.id == *id && r.check.is_some()))
                .map(|(id, (path, contains))| (id, path, contains))
                .collect())
        })
    }

    pub fn record_checks(
        &mut self,
        execution: &Execution,
        results: &[(String, bool)],
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let all: BTreeMap<&str, bool> =
                results.iter().map(|(id, ok)| (id.as_str(), *ok)).collect();
            let json = serde_json::to_string(&all)?;
            tx.execute(
                "UPDATE objectives SET checks = ?2 WHERE run_id = ?1",
                params![execution.run.to_string(), json],
            )?;
            Ok(())
        })
    }
}
