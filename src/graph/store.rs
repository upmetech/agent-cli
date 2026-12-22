use super::{
    inputs::{Inputs, capture, safe},
    *,
};
use rusqlite::{Connection, OptionalExtension, params};
pub fn execute(root: &Path, a: &GraphArgs, i: &Inputs) -> Result<Option<(Value, u8)>> {
    let file = safe(root, Path::new(".agent/graph/graph.db"))?;
    for ext in ["db-wal", "db-shm", "db-journal"] {
        ensure!(!file.with_extension(ext).is_symlink(), "invalid_path")
    }
    let status = matches!(a.command, Cmd::Status);
    let verify = matches!(a.command, Cmd::Verify);
    ensure!(status || a.snapshot.is_none(), "invalid_snapshot");
    if !file.exists() && (status || verify) {
        ensure!(!verify, "baseline_missing");
        return Ok(Some((
            json!({"schemaVersion":"graph.v1","freshness":"missing"}),
            1,
        )));
    }
    let mut db = if status || verify {
        Connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?
    } else {
        fs::create_dir_all(file.parent().unwrap())?;
        Connection::open(file)?
    };
    db.busy_timeout(std::time::Duration::from_secs(2))?;
    if !status && !verify {
        db.execute_batch(include_str!("schema.sql"))?;
    }
    let tx = db.transaction()?;
    let baseline = tx
        .query_row("SELECT snapshot FROM views WHERE view=?", [&i.view], |r| {
            r.get::<_, String>(0)
        })
        .optional()?;
    if status {
        ensure!(
            a.snapshot
                .as_ref()
                .is_none_or(|s| Some(s) == baseline.as_ref()),
            "invalid_snapshot"
        );
        let fresh = baseline.as_ref() == Some(&i.snapshot);
        return Ok(Some((
            json!({"schemaVersion":"graph.v1","snapshotId":baseline,"inputs":i.meta,"freshness":if fresh{"fresh"}else if baseline.is_none(){"missing"}else{"stale"}}),
            u8::from(!fresh),
        )));
    }
    ensure!(!verify || baseline.is_some(), "baseline_missing");
    let mut packets = vec![];
    let mut graph = Graph::default();
    let mut full = Graph::default();
    for (repo, meta) in &i.meta {
        let key = hash(format!("{repo}{meta}"));
        let cached = tx
            .query_row("SELECT body FROM packets WHERE digest=?", [&key], |r| {
                r.get::<_, String>(0)
            })
            .optional()?;
        let part = if let Some(raw) = cached {
            serde_json::from_str(&raw)?
        } else {
            extract::repo(i, repo)
        };
        if verify {
            full.merge(extract::repo(i, repo))
        }
        packets.push((key, serde_json::to_string(&part)?));
        graph.merge(part);
    }
    tx.commit()?;
    extract::link(i, &mut graph);
    graph.diagnostics.dedup();
    let mut diff = false;
    if verify {
        extract::link(i, &mut full);
        full.diagnostics.dedup();
        diff = graph != full;
    }
    if capture(root, a)?.snapshot != i.snapshot {
        return Ok(None);
    }
    if !verify && baseline.as_ref() != Some(&i.snapshot) {
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|_| anyhow::anyhow!("busy"))?;
        let previous = tx
            .query_row("SELECT snapshot FROM views WHERE view=?", [&i.view], |r| {
                r.get::<_, String>(0)
            })
            .optional()?;
        if previous != baseline {
            return Ok(None);
        }
        tx.execute(
            "INSERT OR REPLACE INTO views VALUES (?,?)",
            params![i.view, i.snapshot],
        )?;
        tx.execute("DELETE FROM links WHERE view=?", [&i.view])?;
        for (key, body) in packets {
            tx.execute(
                "INSERT OR IGNORE INTO packets VALUES (?,?)",
                params![key, body],
            )?;
            tx.execute("INSERT INTO links VALUES (?,?)", params![i.view, key])?;
        }
        tx.execute(
            "DELETE FROM packets WHERE digest NOT IN (SELECT digest FROM links)",
            [],
        )?;
        tx.execute("DELETE FROM edges WHERE view=?", [&i.view])?;
        for e in graph.edges.values() {
            tx.execute(
                "INSERT INTO edges VALUES (?,?,?,?,?)",
                params![
                    i.view,
                    e["from"].as_str(),
                    e["type"].as_str(),
                    e["to"].as_str(),
                    e.to_string()
                ],
            )?;
        }
        tx.commit()?;
    }
    if diff {
        graph.issue("verification_mismatch", "incremental")
    }
    Ok(Some(query::response(a, i, graph)?))
}
